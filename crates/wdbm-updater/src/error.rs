//! Ошибки обновления. Текст для пользователя строится в приложении по
//! виду ошибки (локализация), поля содержат только технические детали без
//! путей пользователя.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// Сеть недоступна, таймаут, обрыв соединения.
    Network(String),
    /// Сервер ответил неожиданным кодом HTTP.
    Http(u16),
    /// Манифест повреждён или не соответствует формату.
    BadManifest(String),
    /// Подпись манифеста не прошла проверку.
    BadSignature,
    /// Размер загруженного файла не совпал с манифестом.
    SizeMismatch { expected: u64, actual: u64 },
    /// SHA-256 загруженного файла не совпал с манифестом.
    HashMismatch,
    /// Загрузка отменена пользователем (загруженная часть сохранена).
    Cancelled,
    /// Нет прав на запись в папку программы.
    NoPermission,
    /// Ошибка файловой системы.
    Io(String),
}

impl UpdateError {
    pub fn io(e: &std::io::Error) -> UpdateError {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            UpdateError::NoPermission
        } else {
            UpdateError::Io(e.to_string())
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::Network(e) => write!(f, "сеть: {e}"),
            UpdateError::Http(code) => write!(f, "HTTP {code}"),
            UpdateError::BadManifest(e) => write!(f, "манифест: {e}"),
            UpdateError::BadSignature => write!(f, "подпись манифеста не прошла проверку"),
            UpdateError::SizeMismatch { expected, actual } => {
                write!(f, "размер файла {actual} вместо {expected}")
            }
            UpdateError::HashMismatch => write!(f, "SHA-256 не совпадает"),
            UpdateError::Cancelled => write!(f, "отменено"),
            UpdateError::NoPermission => write!(f, "нет прав на запись"),
            UpdateError::Io(e) => write!(f, "файловая система: {e}"),
        }
    }
}

impl std::error::Error for UpdateError {}
