//! Журнал ошибок.
//!
//! - Файл `wdbm.log` в каталоге данных приложения с ротацией
//!   (`wdbm.log.1`, `wdbm.log.2`, …) — журнал не растёт бесконечно.
//! - Перед записью сообщение проходит [`redact`]: маскируются MAC-адреса,
//!   адреса в идентификаторах Bluetooth и имя пользователя в путях.
//! - Журнал никуда не отправляется: он только на диске пользователя.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::time::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN ",
            Level::Info => "INFO ",
            Level::Debug => "DEBUG",
        }
    }
}

/// Файловый журнал с ротацией.
pub struct Logger {
    path: PathBuf,
    max_bytes: u64,
    keep: u32,
    min_level: Level,
    state: Mutex<LogState>,
}

struct LogState {
    file: Option<File>,
    written: u64,
}

impl Logger {
    /// Открывает (создаёт) журнал `dir/wdbm.log`.
    pub fn open(dir: &Path, min_level: Level, max_bytes: u64, keep: u32) -> io::Result<Logger> {
        fs::create_dir_all(dir)?;
        let path = dir.join("wdbm.log");
        let file = crate::fsx::touch(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Logger {
            path,
            max_bytes: max_bytes.max(4096),
            keep: keep.max(1),
            min_level,
            state: Mutex::new(LogState {
                file: Some(file),
                written,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Записывает сообщение. Ошибки записи журнала не должны ронять
    /// приложение, поэтому они игнорируются.
    pub fn write(&self, level: Level, module: &str, message: &str) {
        if level > self.min_level {
            return;
        }
        let line = format!(
            "{} {} [{}] {}\n",
            format_iso_utc(Timestamp::now()),
            level.tag(),
            module,
            redact(message)
        );
        let Ok(mut st) = self.state.lock() else {
            return;
        };
        if st.written + line.len() as u64 > self.max_bytes {
            st.file = None;
            self.rotate();
            st.file = crate::fsx::touch(&self.path).ok();
            st.written = 0;
        }
        if let Some(f) = st.file.as_mut() {
            if f.write_all(line.as_bytes()).is_ok() {
                st.written += line.len() as u64;
            }
        }
    }

    fn rotate(&self) {
        let numbered = |n: u32| crate::fsx::with_suffix(&self.path, &format!(".{n}"));
        let _ = fs::remove_file(numbered(self.keep));
        for n in (1..self.keep).rev() {
            let _ = fs::rename(numbered(n), numbered(n + 1));
        }
        let _ = fs::rename(&self.path, numbered(1));
    }
}

static GLOBAL: OnceLock<Logger> = OnceLock::new();

/// Инициализирует глобальный журнал (повторный вызов игнорируется).
pub fn init(dir: &Path, min_level: Level) -> io::Result<&'static Logger> {
    if let Some(l) = GLOBAL.get() {
        return Ok(l);
    }
    let logger = Logger::open(dir, min_level, 1024 * 1024, 3)?;
    Ok(GLOBAL.get_or_init(|| logger))
}

/// Запись в глобальный журнал; до инициализации — в stderr.
pub fn log(level: Level, module: &str, message: &str) {
    match GLOBAL.get() {
        Some(l) => l.write(level, module, message),
        None => eprintln!("{} [{}] {}", level.tag(), module, redact(message)),
    }
}

/// Записывает паники в журнал (с `panic = "abort"` это последний шанс
/// узнать причину аварийного завершения).
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "неизвестная причина".into());
        log(Level::Error, "panic", &format!("{payload} ({location})"));
        previous(info);
    }));
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => { $crate::logging::log($crate::logging::Level::Error, module_path!(), &format!($($arg)*)) };
}
#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => { $crate::logging::log($crate::logging::Level::Warn, module_path!(), &format!($($arg)*)) };
}
#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => { $crate::logging::log($crate::logging::Level::Info, module_path!(), &format!($($arg)*)) };
}
#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => { $crate::logging::log($crate::logging::Level::Debug, module_path!(), &format!($($arg)*)) };
}

// ---------------------------------------------------------------------------
// Маскирование персональных данных
// ---------------------------------------------------------------------------

/// Маскирует в тексте:
/// - MAC-адреса `AA:BB:CC:DD:EE:FF` / `AA-BB-…` → `XX:XX:XX:XX:EE:FF`
///   (последние два октета оставлены, чтобы различать устройства в журнале);
/// - 12-значные адреса после `DEV_` в идентификаторах Bluetooth;
/// - имя пользователя в путях `…\Users\<имя>\…` → `…\Users\<user>\…`.
pub fn redact(input: &str) -> String {
    let b = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if let Some(len) = mac_at(b, i) {
            let sep = b[i + 2];
            for _ in 0..4 {
                out.extend_from_slice(b"XX");
                out.push(sep);
            }
            out.extend_from_slice(&b[i + 12..i + len]);
            i += len;
            continue;
        }
        if starts_with_ci(&b[i..], b"dev_") && is_hex_run(b, i + 4, 12) && !is_hex(b.get(i + 16)) {
            out.extend_from_slice(&b[i..i + 4]);
            out.extend_from_slice(b"XXXXXXXX");
            out.extend_from_slice(&b[i + 12..i + 16]);
            i += 16;
            continue;
        }
        if (b[i] == b'\\' || b[i] == b'/') && starts_with_ci(&b[i + 1..], b"users") {
            let after = i + 6;
            if after < b.len() && (b[after] == b'\\' || b[after] == b'/') {
                let mut end = after + 1;
                // Имя пользователя может содержать пробелы — маскируем до
                // следующего разделителя пути (лучше скрыть лишнее).
                while end < b.len()
                    && !matches!(b[end], b'\\' | b'/' | b'"' | b'\'' | b'\n' | b'\r')
                {
                    end += 1;
                }
                if end > after + 1 {
                    out.extend_from_slice(&b[i..=after]);
                    out.extend_from_slice(b"<user>");
                    i = end;
                    continue;
                }
            }
        }
        out.push(b[i]);
        i += 1;
    }
    // Заменялись только целые ASCII-фрагменты, поэтому UTF-8 корректен.
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn is_hex(b: Option<&u8>) -> bool {
    b.is_some_and(|c| c.is_ascii_hexdigit())
}

fn is_hex_run(b: &[u8], start: usize, len: usize) -> bool {
    start + len <= b.len() && b[start..start + len].iter().all(u8::is_ascii_hexdigit)
}

fn starts_with_ci(b: &[u8], prefix: &[u8]) -> bool {
    b.len() >= prefix.len() && b[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Длина MAC-адреса, начинающегося в позиции `i` (17), если он там есть.
fn mac_at(b: &[u8], i: usize) -> Option<usize> {
    if i > 0 && (b[i - 1].is_ascii_hexdigit() || b[i - 1] == b':') {
        return None;
    }
    if i + 17 > b.len() {
        return None;
    }
    let sep = b[i + 2];
    if sep != b':' && sep != b'-' {
        return None;
    }
    for group in 0..6 {
        let p = i + group * 3;
        if !is_hex_run(b, p, 2) {
            return None;
        }
        if group < 5 && b[p + 2] != sep {
            return None;
        }
    }
    if is_hex(b.get(i + 17)) || b.get(i + 17) == Some(&sep) {
        return None;
    }
    Some(17)
}

/// Время в формате ISO 8601 (UTC).
pub fn format_iso_utc(ts: Timestamp) -> String {
    let secs = ts.0 as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

/// Дни от 1970-01-01 → (год, месяц, день). Алгоритм Говарда Хиннанта.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsx::testdir::TempDir;

    #[test]
    fn redacts_mac_addresses() {
        assert_eq!(
            redact("device AA:BB:CC:DD:EE:FF connected"),
            "device XX:XX:XX:XX:EE:FF connected"
        );
        assert_eq!(redact("aa-bb-cc-dd-ee-ff"), "XX-XX-XX-XX-ee-ff");
        // Не MAC: время, IPv6-фрагменты, длинные цепочки.
        assert_eq!(redact("12:30:45"), "12:30:45");
        assert_eq!(
            redact("AA:BB:CC:DD:EE:FF:00"),
            "AA:BB:CC:DD:EE:FF:00",
            "7 групп — не MAC"
        );
    }

    #[test]
    fn redacts_bluetooth_instance_ids() {
        let s = r"BTHENUM\{0000110b}_LOCALMFG&0002\7&1&DEV_A1B2C3D4E5F6_C00000000";
        let r = redact(s);
        assert!(r.contains("DEV_XXXXXXXXE5F6"), "{r}");
        assert!(!r.contains("A1B2C3D4"));
    }

    #[test]
    fn redacts_user_profile_path() {
        assert_eq!(
            redact(r"C:\Users\Ivan Petrov\AppData\Local\x"),
            r"C:\Users\<user>\AppData\Local\x",
            "имя с пробелом маскируется целиком"
        );
        assert_eq!(redact(r"C:\Users\ivan\AppData"), r"C:\Users\<user>\AppData");
        assert_eq!(redact("c:/users/ivan/x"), "c:/users/<user>/x");
    }

    #[test]
    fn keeps_non_ascii_text_intact() {
        let s = "Ошибка чтения: устройство «Мышь» 你好";
        assert_eq!(redact(s), s);
    }

    #[test]
    fn iso_time_format() {
        assert_eq!(format_iso_utc(Timestamp(0)), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_iso_utc(Timestamp(951_782_400)),
            "2000-02-29T00:00:00Z"
        );
        assert_eq!(
            format_iso_utc(Timestamp(1_795_779_000)),
            "2026-11-27T11:30:00Z"
        );
    }

    #[test]
    fn logger_writes_filters_and_rotates() {
        let dir = TempDir::new("log");
        let logger = Logger::open(dir.path(), Level::Info, 4096, 2).unwrap();
        logger.write(Level::Debug, "t", "скрыто");
        logger.write(Level::Error, "t", "MAC 01:23:45:67:89:AB");
        let text = fs::read_to_string(logger.path()).unwrap();
        assert!(!text.contains("скрыто"));
        assert!(text.contains("XX:XX:XX:XX:89:AB"));

        for i in 0..200 {
            logger.write(Level::Info, "t", &format!("строка {i} {}", "x".repeat(40)));
        }
        assert!(crate::fsx::with_suffix(logger.path(), ".1").exists());
        assert!(!crate::fsx::with_suffix(logger.path(), ".3").exists());
        assert!(fs::metadata(logger.path()).unwrap().len() <= 4096);
    }
}
