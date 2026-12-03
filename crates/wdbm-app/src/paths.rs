//! Каталоги приложения.
//!
//! Данные хранятся в профиле пользователя:
//! `%LOCALAPPDATA%\WirelessDeviceBatteryMonitor\` — настройки,
//! `…\logs\` — журнал. Права администратора не требуются.

use std::io;
use std::path::PathBuf;

use wdbm_core::APP_ID;

#[derive(Debug, Clone)]
pub struct AppPaths {
    /// Каталог данных (настройки).
    pub data: PathBuf,
    /// Каталог журнала.
    pub logs: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> io::Result<AppPaths> {
        let base = base_dir().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "не найден каталог данных пользователя",
            )
        })?;
        let data = base.join(APP_ID);
        let logs = data.join("logs");
        std::fs::create_dir_all(&logs)?;
        Ok(AppPaths { data, logs })
    }
}

#[cfg(windows)]
fn base_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Вне Windows (только для разработки ядра) — XDG-каталог данных.
#[cfg(not(windows))]
fn base_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}
