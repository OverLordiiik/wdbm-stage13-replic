//! Инструмент разработчика для подписи обновлений.
//!
//! ```text
//! wdbm-sign keygen
//!     Создаёт пару ключей Ed25519. Приватный ключ сохраните в секрете
//!     GitHub WDBM_UPDATE_SIGNING_KEY, публичный — в переменной
//!     WDBM_UPDATE_PUBLIC_KEY. Приватный ключ никому не передавайте.
//!
//! wdbm-sign sign --exe <файл> --version <версия> --url <адрес> [--notes <текст>]
//!                [--published <дата>] --out <wdbm-update.txt>
//!     Подписывает манифест. Приватный ключ берётся из переменной окружения
//!     WDBM_UPDATE_SIGNING_KEY. Если задана WDBM_UPDATE_PUBLIC_KEY,
//!     проверяется, что ключи составляют пару.
//!
//! wdbm-sign verify --manifest <файл> --public-key <hex> [--exe <файл>]
//!     Проверяет подпись манифеста и (если указан) файл обновления.
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use ed25519_dalek::{Signer, SigningKey};
use wdbm_updater::hash;
use wdbm_updater::hex;
use wdbm_updater::manifest::{self, Release};
use wdbm_updater::signature::{Ed25519Verifier, Verifier};
use wdbm_updater::version::Version;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("keygen") => keygen(),
        Some("sign") => sign(&args[1..]),
        Some("verify") => verify(&args[1..]),
        _ => Err("использование: wdbm-sign keygen | sign … | verify … (см. README)".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ошибка: {e}");
            ExitCode::FAILURE
        }
    }
}

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn need(args: &[String], name: &str) -> Result<String, String> {
    opt(args, name).ok_or_else(|| format!("не указан {name}"))
}

fn keygen() -> Result<(), String> {
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).map_err(|e| format!("генератор случайных чисел: {e}"))?;
    let key = SigningKey::from_bytes(&seed);
    println!("Приватный ключ (секрет WDBM_UPDATE_SIGNING_KEY, никому не передавать):");
    println!("{}", hex::encode(&seed));
    println!();
    println!("Публичный ключ (переменная WDBM_UPDATE_PUBLIC_KEY):");
    println!("{}", hex::encode(key.verifying_key().as_bytes()));
    Ok(())
}

fn signing_key() -> Result<SigningKey, String> {
    let raw = std::env::var("WDBM_UPDATE_SIGNING_KEY")
        .map_err(|_| "не задана переменная WDBM_UPDATE_SIGNING_KEY".to_string())?;
    let seed = hex::decode_array::<32>(&raw)
        .ok_or_else(|| "WDBM_UPDATE_SIGNING_KEY: нужно 64 hex-цифры".to_string())?;
    Ok(SigningKey::from_bytes(&seed))
}

fn sign(args: &[String]) -> Result<(), String> {
    let exe = PathBuf::from(need(args, "--exe")?);
    let version = Version::parse(&need(args, "--version")?).ok_or("неверная версия")?;
    let url = need(args, "--url")?;
    let out = PathBuf::from(need(args, "--out")?);
    let key = signing_key()?;

    if let Ok(expected) = std::env::var("WDBM_UPDATE_PUBLIC_KEY") {
        if !expected.trim().is_empty()
            && !expected
                .trim()
                .eq_ignore_ascii_case(&hex::encode(key.verifying_key().as_bytes()))
        {
            return Err(
                "приватный ключ не соответствует WDBM_UPDATE_PUBLIC_KEY: программы с этим \
                 публичным ключом отклонят такое обновление"
                    .into(),
            );
        }
    }

    let (sha256, size) = hash::sha256_file(&exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let release = Release {
        version,
        url,
        size,
        sha256,
        published: opt(args, "--published"),
        notes: opt(args, "--notes").unwrap_or_default(),
    };
    let payload = release.to_payload();
    // Проверяем, что программа разберёт манифест, до подписи.
    manifest::parse_payload(payload.as_bytes()).map_err(|e| e.to_string())?;
    let signature = key.sign(payload.as_bytes()).to_bytes();
    let text = format!("{payload}{}", manifest::signature_line(&signature));

    let verifier = Ed25519Verifier::from_bytes(key.verifying_key().as_bytes())?;
    manifest::verify_and_parse(text.as_bytes(), &verifier).map_err(|e| e.to_string())?;
    std::fs::write(&out, text).map_err(|e| format!("{}: {e}", out.display()))?;
    println!(
        "манифест {} подписан: версия {}, {} байт, SHA-256 {}",
        out.display(),
        release.version,
        release.size,
        hex::encode(&release.sha256)
    );
    Ok(())
}

fn verify(args: &[String]) -> Result<(), String> {
    let path = PathBuf::from(need(args, "--manifest")?);
    let verifier = Ed25519Verifier::from_hex(&need(args, "--public-key")?)?;
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let release = manifest::verify_and_parse(&bytes, &verifier).map_err(|e| e.to_string())?;
    println!("подпись верна: версия {}, {}", release.version, release.url);
    if let Some(exe) = opt(args, "--exe") {
        let (sum, size) = hash::sha256_file(exe.as_ref()).map_err(|e| format!("{exe}: {e}"))?;
        if sum != release.sha256 || size != release.size {
            return Err("файл не совпадает с манифестом".into());
        }
        println!("файл совпадает с манифестом (SHA-256 и размер)");
    }
    // Используем трейт, чтобы проверка была той же, что в программе.
    let _ = verifier.verify(&[], &[0; 64]);
    Ok(())
}
