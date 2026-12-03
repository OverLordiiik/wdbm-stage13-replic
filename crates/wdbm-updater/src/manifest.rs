//! Манифест обновления (`wdbm-update.txt`) — текст «ключ = значение»,
//! последняя строка — подпись Ed25519 всех предыдущих байтов:
//!
//! ```text
//! wdbm-update 1
//! version = 0.10.0
//! arch = x64
//! published = 2026-12-01
//! url = https://github.com/…/WirelessDeviceBatteryMonitor-0.10.0-x64-portable.exe
//! size = 12345678
//! sha256 = <64 hex>
//! notes = Первая строка\nВторая строка
//! signature = <128 hex>
//! ```
//!
//! Подпись проверяется до разбора: неподписанный текст программа не
//! разбирает. SHA-256 файла находится внутри подписанной части, поэтому
//! совпадение суммы подтверждает подлинность загруженного EXE.

use crate::error::UpdateError;
use crate::hex;
use crate::signature::Verifier;
use crate::url::HttpsUrl;
use crate::version::Version;
use crate::MAX_EXE_BYTES;

/// Первая строка манифеста (формат и его версия).
pub const HEADER: &str = "wdbm-update 1";
/// Архитектура программы.
pub const ARCH: &str = "x64";
const SIGNATURE_PREFIX: &[u8] = b"\nsignature = ";
const MAX_NOTES: usize = 4000;

/// Сведения о релизе из проверенного манифеста.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub url: String,
    pub size: u64,
    pub sha256: [u8; 32],
    /// Дата публикации (как в манифесте, например `2026-12-01`).
    pub published: Option<String>,
    /// Описание изменений.
    pub notes: String,
}

impl Release {
    /// Подписываемая часть манифеста.
    pub fn to_payload(&self) -> String {
        let mut s = format!("{HEADER}\nversion = {}\narch = {ARCH}\n", self.version);
        if let Some(p) = &self.published {
            s.push_str(&format!("published = {p}\n"));
        }
        s.push_str(&format!(
            "url = {}\nsize = {}\nsha256 = {}\n",
            self.url,
            self.size,
            hex::encode(&self.sha256)
        ));
        if !self.notes.is_empty() {
            s.push_str(&format!("notes = {}\n", escape(&self.notes)));
        }
        s
    }

    /// Короткий идентификатор файла (версия и начало суммы) для имени
    /// загружаемого файла.
    pub fn file_tag(&self) -> String {
        format!("{}-{}", self.version, &hex::encode(&self.sha256)[..16])
    }
}

/// Строка подписи, которая дописывается к подписанной части.
pub fn signature_line(signature: &[u8; 64]) -> String {
    format!("signature = {}\n", hex::encode(signature))
}

/// Делит манифест на подписанную часть и подпись.
pub fn split_signed(bytes: &[u8]) -> Result<(&[u8], [u8; 64]), UpdateError> {
    let bad = |m: &str| UpdateError::BadManifest(m.to_string());
    let pos = bytes
        .windows(SIGNATURE_PREFIX.len())
        .rposition(|w| w == SIGNATURE_PREFIX)
        .ok_or_else(|| bad("нет подписи"))?;
    let payload = &bytes[..=pos]; // включая перевод строки
    let value = &bytes[pos + SIGNATURE_PREFIX.len()..];
    let value = std::str::from_utf8(value).map_err(|_| bad("подпись не в UTF-8"))?;
    let value = value
        .strip_suffix('\n')
        .map(|v| v.strip_suffix('\r').unwrap_or(v))
        .unwrap_or(value);
    let signature = hex::decode_array::<64>(value).ok_or_else(|| bad("неверная подпись"))?;
    if value.trim() != value {
        return Err(bad("лишние символы после подписи"));
    }
    Ok((payload, signature))
}

/// Проверяет подпись и разбирает манифест.
pub fn verify_and_parse(bytes: &[u8], verifier: &dyn Verifier) -> Result<Release, UpdateError> {
    let (payload, signature) = split_signed(bytes)?;
    if !verifier.verify(payload, &signature) {
        return Err(UpdateError::BadSignature);
    }
    parse_payload(payload)
}

/// Разбор подписанной части (вызывается только после проверки подписи).
pub fn parse_payload(payload: &[u8]) -> Result<Release, UpdateError> {
    let bad = |m: String| UpdateError::BadManifest(m);
    let text = std::str::from_utf8(payload).map_err(|_| bad("текст не в UTF-8".into()))?;
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some(HEADER) {
        return Err(bad("неизвестный формат".into()));
    }
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for line in lines {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let (k, v) = line
            .split_once(" = ")
            .ok_or_else(|| bad(format!("строка без «=»: {}", short(line))))?;
        if fields.iter().any(|(x, _)| *x == k) {
            return Err(bad(format!("повтор поля {k}")));
        }
        fields.push((k, v));
    }
    let get = |k: &str| fields.iter().find(|(x, _)| *x == k).map(|(_, v)| *v);
    let need = |k: &str| get(k).ok_or_else(|| bad(format!("нет поля {k}")));

    if need("arch")? != ARCH {
        return Err(bad("другая архитектура".into()));
    }
    let version = Version::parse(need("version")?).ok_or_else(|| bad("неверная версия".into()))?;
    let url = need("url")?.to_string();
    HttpsUrl::parse(&url).map_err(|e| bad(format!("адрес: {e}")))?;
    let size: u64 = need("size")?
        .parse()
        .map_err(|_| bad("неверный размер".into()))?;
    if size == 0 || size > MAX_EXE_BYTES {
        return Err(bad("недопустимый размер файла".into()));
    }
    let sha256 =
        hex::decode_array::<32>(need("sha256")?).ok_or_else(|| bad("неверный SHA-256".into()))?;
    let published = match get("published") {
        Some(p) if p.chars().count() <= 32 => Some(p.to_string()),
        Some(_) => return Err(bad("слишком длинная дата".into())),
        None => None,
    };
    let notes = get("notes").map(unescape).unwrap_or_default();
    if notes.len() > MAX_NOTES {
        return Err(bad("слишком длинное описание".into()));
    }
    Ok(Release {
        version,
        url,
        size,
        sha256,
        published,
        notes,
    })
}

fn short(s: &str) -> String {
    s.chars().take(40).collect()
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace("\r\n", "\n")
        .replace('\n', "\\n")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Тестовый ключ (не используется для релизов).
    pub const FIXTURE_PK: &str = "87bbf4e768d276f1357de09a4c4c2e2f351a8ceb77b211730045a30484c7bba5";
    pub const FIXTURE: &str = "wdbm-update 1\nversion = 1.2.3\narch = x64\npublished = 2026-12-01\nurl = https://example.com/app.exe\nsize = 3\nsha256 = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\nnotes = Test\\nrelease\nsignature = d680a2736532716d9b0ec49d1f00a4e6cb775e8fb5e594070ced1287e43a4cdefd4e2905f0b7dfe4b6628ab1156463ad3ebd54485108ca07f30ee89dd9842d0c\n";

    /// Заглушка: подпись верна, если равна первым 64 байтам SHA-256(текст)
    /// дважды. Настоящая проверка Ed25519 — в `signature`.
    pub struct FakeVerifier;

    pub fn fake_sign(payload: &[u8]) -> [u8; 64] {
        let h = crate::hash::sha256(payload);
        let mut s = [0u8; 64];
        s[..32].copy_from_slice(&h);
        s[32..].copy_from_slice(&h);
        s
    }

    impl Verifier for FakeVerifier {
        fn verify(&self, message: &[u8], signature: &[u8; 64]) -> bool {
            &fake_sign(message) == signature
        }
    }

    pub fn release(version: &str, data: &[u8]) -> Release {
        Release {
            version: Version::parse(version).unwrap(),
            url: "https://example.com/app.exe".into(),
            size: data.len() as u64,
            sha256: crate::hash::sha256(data),
            published: Some("2026-12-01".into()),
            notes: "Исправления\nи улучшения \\ тест".into(),
        }
    }

    pub fn signed(r: &Release) -> Vec<u8> {
        let p = r.to_payload();
        let mut s = p.clone().into_bytes();
        s.extend_from_slice(signature_line(&fake_sign(p.as_bytes())).as_bytes());
        s
    }

    #[test]
    fn fixture_parses() {
        let (payload, _) = split_signed(FIXTURE.as_bytes()).unwrap();
        let r = parse_payload(payload).unwrap();
        assert_eq!(r.version.to_string(), "1.2.3");
        assert_eq!(r.size, 3);
        assert_eq!(r.sha256, crate::hash::sha256(b"abc"));
        assert_eq!(r.notes, "Test\nrelease");
        assert_eq!(r.to_payload().as_bytes(), payload, "формат стабилен");
    }

    #[test]
    fn round_trip_through_signature() {
        let r = release("0.10.0", b"new exe");
        let bytes = signed(&r);
        assert_eq!(verify_and_parse(&bytes, &FakeVerifier).unwrap(), r);
        // CRLF в конце строки подписи допускается.
        let mut crlf = bytes.clone();
        crlf.pop();
        crlf.extend_from_slice(b"\r\n");
        assert_eq!(verify_and_parse(&crlf, &FakeVerifier).unwrap(), r);
    }

    #[test]
    fn any_change_breaks_signature() {
        let r = release("0.10.0", b"new exe");
        let bytes = signed(&r);
        let text = String::from_utf8(bytes).unwrap();
        for (from, to) in [
            ("version = 0.10.0", "version = 9.10.0"),
            ("https://example.com", "https://evil.example"),
            ("size = 7", "size = 8"),
        ] {
            let t = text.replace(from, to);
            assert_eq!(
                verify_and_parse(t.as_bytes(), &FakeVerifier),
                Err(UpdateError::BadSignature),
                "{from}"
            );
        }
    }

    #[test]
    fn missing_or_garbage_signature() {
        let r = release("0.10.0", b"x");
        let p = r.to_payload();
        assert!(matches!(
            verify_and_parse(p.as_bytes(), &FakeVerifier),
            Err(UpdateError::BadManifest(_))
        ));
        let with_junk = format!("{p}signature = {}\nextra\n", "00".repeat(64));
        assert!(matches!(
            verify_and_parse(with_junk.as_bytes(), &FakeVerifier),
            Err(UpdateError::BadManifest(_))
        ));
        let short = format!("{p}signature = abcd\n");
        assert!(matches!(
            verify_and_parse(short.as_bytes(), &FakeVerifier),
            Err(UpdateError::BadManifest(_))
        ));
    }

    fn parse_text(t: &str) -> Result<Release, UpdateError> {
        parse_payload(t.as_bytes())
    }

    #[test]
    fn rejects_invalid_fields() {
        let good = release("0.10.0", b"x").to_payload();
        let cases = [
            good.replace(HEADER, "wdbm-update 2"),
            good.replace("arch = x64", "arch = arm64"),
            good.replace("version = 0.10.0", "version = latest"),
            good.replace("https://example.com/app.exe", "http://example.com/app.exe"),
            good.replace("size = 1", "size = 0"),
            good.replace("size = 1", &format!("size = {}", MAX_EXE_BYTES + 1)),
            good.replace("size = 1", "size = -1"),
            good.replace("sha256 = ", "sha256 = 00"),
            format!("{good}version = 1.0.0\n"),
            format!("{good}garbage line\n"),
            good.replace("url = https://example.com/app.exe\n", ""),
            format!("{good}notes2 = {}\n", "x").replace("notes2", "notes"),
        ];
        for (i, c) in cases.iter().enumerate() {
            assert!(parse_text(c).is_err(), "случай {i}: {c}");
        }
        let long_notes = Release {
            notes: "я".repeat(MAX_NOTES),
            ..release("0.10.0", b"x")
        };
        assert!(parse_text(&long_notes.to_payload()).is_err());
    }

    #[test]
    fn unknown_fields_are_ignored_and_notes_unescaped() {
        let t = format!("{}future = value\n", release("0.10.0", b"x").to_payload());
        let r = parse_text(&t).unwrap();
        assert_eq!(r.notes, "Исправления\nи улучшения \\ тест");
        assert_eq!(unescape("a\\qb\\"), "a\\qb\\");
    }

    #[test]
    fn file_tag_contains_version_and_hash_prefix() {
        let r = release("0.10.0", b"abc");
        assert_eq!(r.file_tag(), "0.10.0-ba7816bf8f01cfea");
    }
}
