//! Хранение настроек в `settings.json`.
//!
//! Загрузка:
//! 1. основной файл → разбор → миграция схемы → десериализация → санитизация;
//! 2. если основной файл повреждён — он переименовывается в
//!    `settings.json.corrupt-<время>` (для диагностики) и загружается
//!    резервная копия `settings.json.bak`;
//! 3. если повреждена и копия — применяются настройки по умолчанию;
//! 4. если файл создан более новой версией программы — он не трогается,
//!    а хранилище переходит в режим «только чтение» (сохранение запрещено),
//!    чтобы откат версии не уничтожил настройки.
//!
//! Сохранение: санитизация → сериализация → контрольный разбор результата →
//! атомарная запись с резервной копией прежнего файла.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;
use wdbm_core::fsx;
use wdbm_core::settings::{AppSettings, SCHEMA_VERSION};
use wdbm_core::time::Timestamp;

/// Имя файла настроек.
pub const SETTINGS_FILE: &str = "settings.json";

#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    /// Файл не является корректным JSON или не соответствует схеме.
    Parse(String),
    /// Файл создан более новой версией программы.
    NewerVersion {
        found: u64,
    },
    /// Хранилище в режиме «только чтение» (см. документацию модуля).
    ReadOnly,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "ошибка ввода-вывода: {e}"),
            ConfigError::Parse(m) => write!(f, "некорректный файл настроек: {m}"),
            ConfigError::NewerVersion { found } => write!(
                f,
                "версия схемы настроек {found} новее поддерживаемой {SCHEMA_VERSION}"
            ),
            ConfigError::ReadOnly => {
                write!(f, "сохранение отключено: файл настроек не был прочитан")
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ConfigError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for ConfigError {
    fn from(e: io::Error) -> Self {
        ConfigError::Io(e)
    }
}

impl From<serde_json::Error> for ConfigError {
    fn from(e: serde_json::Error) -> Self {
        ConfigError::Parse(e.to_string())
    }
}

/// Откуда загружены настройки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadSource {
    /// Файла ещё нет — первый запуск.
    FirstRun,
    Primary,
    /// Основной файл повреждён, загружена резервная копия.
    Backup,
    /// Основной файл и копия непригодны — значения по умолчанию.
    Defaults,
}

/// Результат загрузки.
#[derive(Debug)]
pub struct LoadReport {
    pub settings: AppSettings,
    pub source: LoadSource,
    /// Исправления, миграции и проблемы — для журнала и уведомления.
    pub warnings: Vec<String>,
    /// Сохранение запрещено (файл новее или не читается).
    pub read_only: bool,
}

/// Хранилище настроек.
#[derive(Debug)]
pub struct ConfigStore {
    path: PathBuf,
    read_only: bool,
}

impl ConfigStore {
    /// Хранилище `dir/settings.json`.
    pub fn new(dir: &Path) -> Self {
        ConfigStore {
            path: dir.join(SETTINGS_FILE),
            read_only: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Загружает настройки. Никогда не завершается ошибкой: в худшем случае
    /// возвращаются значения по умолчанию с описанием проблемы.
    pub fn load(&mut self) -> LoadReport {
        let mut warnings = Vec::new();

        let primary = match fsx::read_if_exists(&self.path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                // Основного файла нет. Если есть копия (например, файл удалён
                // вручную), восстановим из неё.
                if let Some(report) = self.try_backup(&mut warnings) {
                    return report;
                }
                return LoadReport {
                    settings: AppSettings::default(),
                    source: LoadSource::FirstRun,
                    warnings,
                    read_only: false,
                };
            }
            Err(e) => {
                // Файл есть, но не читается (блокировка, права). Перезаписывать
                // его нельзя — включаем режим «только чтение».
                self.read_only = true;
                warnings.push(format!("не удалось прочитать {}: {e}", self.path.display()));
                return LoadReport {
                    settings: AppSettings::default(),
                    source: LoadSource::Defaults,
                    warnings,
                    read_only: true,
                };
            }
        };

        match parse(&primary) {
            Ok((settings, notes)) => {
                warnings.extend(notes);
                LoadReport {
                    settings,
                    source: LoadSource::Primary,
                    warnings,
                    read_only: false,
                }
            }
            Err(ConfigError::NewerVersion { found }) => {
                self.read_only = true;
                warnings.push(ConfigError::NewerVersion { found }.to_string());
                LoadReport {
                    settings: AppSettings::default(),
                    source: LoadSource::Defaults,
                    warnings,
                    read_only: true,
                }
            }
            Err(e) => {
                warnings.push(format!("основной файл настроек повреждён: {e}"));
                match fsx::quarantine(&self.path, Timestamp::now().0) {
                    Ok(q) => {
                        warnings.push(format!("повреждённый файл сохранён как {}", q.display()))
                    }
                    Err(qe) => {
                        warnings.push(format!("не удалось переименовать повреждённый файл: {qe}"))
                    }
                }
                if let Some(report) = self.try_backup(&mut warnings) {
                    return report;
                }
                LoadReport {
                    settings: AppSettings::default(),
                    source: LoadSource::Defaults,
                    warnings,
                    read_only: false,
                }
            }
        }
    }

    fn try_backup(&mut self, warnings: &mut Vec<String>) -> Option<LoadReport> {
        let bak = fsx::backup_path(&self.path);
        let bytes = match fsx::read_if_exists(&bak) {
            Ok(Some(b)) => b,
            Ok(None) => return None,
            Err(e) => {
                warnings.push(format!("резервная копия не читается: {e}"));
                return None;
            }
        };
        match parse(&bytes) {
            Ok((settings, notes)) => {
                warnings.extend(notes);
                warnings.push("настройки восстановлены из резервной копии".into());
                Some(LoadReport {
                    settings,
                    source: LoadSource::Backup,
                    warnings: std::mem::take(warnings),
                    read_only: false,
                })
            }
            Err(ConfigError::NewerVersion { found }) => {
                self.read_only = true;
                warnings.push(ConfigError::NewerVersion { found }.to_string());
                Some(LoadReport {
                    settings: AppSettings::default(),
                    source: LoadSource::Defaults,
                    warnings: std::mem::take(warnings),
                    read_only: true,
                })
            }
            Err(e) => {
                warnings.push(format!("резервная копия тоже повреждена: {e}"));
                None
            }
        }
    }

    /// Сохраняет настройки атомарно, с резервной копией прежнего файла.
    pub fn save(&self, settings: &AppSettings) -> Result<(), ConfigError> {
        if self.read_only {
            return Err(ConfigError::ReadOnly);
        }
        let json = serialize(settings)?;
        // Контроль целостности: записываем только то, что сами можем прочитать.
        parse(&json)?;
        fsx::atomic_write(&self.path, &json)?;
        Ok(())
    }
}

/// Сериализует настройки (после санитизации) в форматированный JSON.
pub fn serialize(settings: &AppSettings) -> Result<Vec<u8>, ConfigError> {
    let mut clean = settings.clone();
    clean.sanitize();
    let mut json = serde_json::to_vec_pretty(&clean)?;
    json.push(b'\n');
    Ok(json)
}

/// Разбирает содержимое файла настроек: JSON → миграция → модель →
/// санитизация. Возвращает настройки и список заметок (миграции, исправления).
pub fn parse(bytes: &[u8]) -> Result<(AppSettings, Vec<String>), ConfigError> {
    let text =
        std::str::from_utf8(bytes).map_err(|e| ConfigError::Parse(format!("не UTF-8: {e}")))?;
    let text = text.trim_start_matches('\u{feff}');
    let mut value: Value = serde_json::from_str(text)?;
    if !value.is_object() {
        return Err(ConfigError::Parse(
            "корневой элемент не является объектом".into(),
        ));
    }
    let mut notes = migrate(&mut value)?;
    let mut settings: AppSettings = serde_json::from_value(value)?;
    notes.extend(settings.sanitize().fixes);
    Ok((settings, notes))
}

/// Приводит JSON к текущей версии схемы.
///
/// История схем:
/// - 0 — файлы без поля `schema_version` (предварительные сборки); структура
///   совпадает с версией 1;
/// - 1 — текущая.
///
/// Новая миграция добавляется отдельной функцией `vN_to_vN1` и строкой в
/// цепочке ниже; старые миграции не изменяются.
pub fn migrate(value: &mut Value) -> Result<Vec<String>, ConfigError> {
    let found = match value.get("schema_version") {
        None | Some(Value::Null) => 0,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| ConfigError::Parse("schema_version не является числом".into()))?,
    };
    if found > u64::from(SCHEMA_VERSION) {
        return Err(ConfigError::NewerVersion { found });
    }
    let mut notes = Vec::new();
    let mut version = found;
    if version == 0 {
        v0_to_v1(value);
        version = 1;
        notes.push("миграция настроек: схема 0 → 1".to_string());
    }
    debug_assert_eq!(version, u64::from(SCHEMA_VERSION));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("schema_version".into(), Value::from(SCHEMA_VERSION));
    }
    Ok(notes)
}

fn v0_to_v1(_value: &mut Value) {
    // Структура версии 0 совпадает с версией 1; меняется только номер схемы,
    // который выставляет `migrate`.
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};
    use wdbm_core::battery::PollInterval;
    use wdbm_core::device::{ChargeState, DeviceId, DeviceKind, Transport};
    use wdbm_core::i18n::LanguageSetting;
    use wdbm_core::notify::LowBatteryThreshold;
    use wdbm_core::priority::TrayPriority;
    use wdbm_core::settings::{SavedDevice, StoredReading, Theme, TrayStyle};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "wdbm-config-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_settings() -> AppSettings {
        let mut s = AppSettings::default();
        s.appearance.theme = Theme::Dark;
        s.appearance.tray_style = TrayStyle::Ring;
        s.monitoring.interval_secs = PollInterval::S60;
        s.monitoring.low_battery_threshold = LowBatteryThreshold::P10;
        s.monitoring.tray_priority = TrayPriority::Keyboard;
        s.language = LanguageSetting::Ru;
        s.devices.push(SavedDevice {
            id: DeviceId::from_system_key(Transport::BluetoothLe, "AA:BB:CC:DD:EE:FF"),
            transport: Transport::BluetoothLe,
            kind: DeviceKind::Mouse,
            system_name: "MX Anywhere".into(),
            custom_name: Some("Офисная мышь".into()),
            manufacturer: Some("Logitech".into()),
            vendor_id: Some(0x046d),
            product_id: None,
            manual: false,
            notifications_enabled: true,
            priority_rank: Some(1),
            last_reading: Some(StoredReading {
                percent: 77,
                charge: ChargeState::Discharging,
                at_unix: 1_700_000_000,
            }),
            last_alert_percent: Some(15),
        });
        s
    }

    #[test]
    fn first_run_gives_defaults() {
        let dir = TempDir::new("first");
        let mut store = ConfigStore::new(&dir.0);
        let r = store.load();
        assert_eq!(r.source, LoadSource::FirstRun);
        assert_eq!(r.settings, AppSettings::default());
        assert!(!r.read_only);
    }

    #[test]
    fn save_and_restore_roundtrip() {
        let dir = TempDir::new("roundtrip");
        let s = sample_settings();
        ConfigStore::new(&dir.0).save(&s).unwrap();
        let r = ConfigStore::new(&dir.0).load();
        assert_eq!(r.source, LoadSource::Primary);
        assert_eq!(r.settings, s);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    }

    #[test]
    fn json_uses_readable_values_and_no_raw_addresses() {
        let text = String::from_utf8(serialize(&sample_settings()).unwrap()).unwrap();
        assert!(text.contains("\"interval_secs\": 60"));
        assert!(text.contains("\"low_battery_threshold\": 10"));
        assert!(text.contains("\"theme\": \"dark\""));
        assert!(!text.to_lowercase().contains("aa:bb:cc"), "MAC не хранится");
    }

    #[test]
    fn missing_fields_take_defaults() {
        let (s, _) = parse(br#"{"schema_version":1,"language":"en"}"#).unwrap();
        assert_eq!(s.language, LanguageSetting::En);
        assert_eq!(s.monitoring.interval_secs.secs(), 30);
    }

    #[test]
    fn odd_interval_snaps_to_allowed_value() {
        let (s, _) = parse(br#"{"schema_version":1,"monitoring":{"interval_secs":7}}"#).unwrap();
        assert_eq!(s.monitoring.interval_secs, PollInterval::S5);
    }

    #[test]
    fn v0_file_is_migrated() {
        let (s, notes) = parse(br#"{"language":"zh"}"#).unwrap();
        assert_eq!(s.schema_version, SCHEMA_VERSION);
        assert_eq!(s.language, LanguageSetting::Zh);
        assert!(notes.iter().any(|n| n.contains("0 → 1")));
    }

    #[test]
    fn newer_schema_is_rejected() {
        let e = parse(br#"{"schema_version":999}"#).unwrap_err();
        assert!(matches!(e, ConfigError::NewerVersion { found: 999 }));
    }

    #[test]
    fn newer_file_is_never_overwritten() {
        let dir = TempDir::new("newer");
        let path = dir.0.join(SETTINGS_FILE);
        fs::write(&path, br#"{"schema_version":999,"x":1}"#).unwrap();
        let mut store = ConfigStore::new(&dir.0);
        let r = store.load();
        assert!(r.read_only);
        assert!(matches!(
            store.save(&AppSettings::default()),
            Err(ConfigError::ReadOnly)
        ));
        assert_eq!(fs::read(&path).unwrap(), br#"{"schema_version":999,"x":1}"#);
    }

    #[test]
    fn corrupt_primary_restores_from_backup() {
        let dir = TempDir::new("corrupt");
        let store = ConfigStore::new(&dir.0);
        let s = sample_settings();
        store.save(&s).unwrap();
        store.save(&s).unwrap(); // теперь есть .bak с теми же данными
        fs::write(store.path(), b"{ broken json").unwrap();

        let mut store = ConfigStore::new(&dir.0);
        let r = store.load();
        assert_eq!(r.source, LoadSource::Backup);
        assert_eq!(r.settings, s);
        let quarantined = fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".corrupt-"));
        assert!(quarantined, "повреждённый файл сохранён для диагностики");
    }

    #[test]
    fn corrupt_primary_and_backup_give_defaults() {
        let dir = TempDir::new("corrupt2");
        let store = ConfigStore::new(&dir.0);
        fs::write(store.path(), b"\x00\xff garbage").unwrap();
        fs::write(fsx::backup_path(store.path()), b"[1,2,3]").unwrap();
        let mut store = ConfigStore::new(&dir.0);
        let r = store.load();
        assert_eq!(r.source, LoadSource::Defaults);
        assert_eq!(r.settings, AppSettings::default());
        assert!(!r.read_only);
        assert!(r.warnings.len() >= 2);
        // После сбоя сохранение снова работает.
        store.save(&r.settings).unwrap();
    }

    #[test]
    fn wrong_types_are_treated_as_corruption() {
        assert!(parse(br#"{"schema_version":1,"general":{"autostart":"yes"}}"#).is_err());
        assert!(parse(br#"{"schema_version":"1"}"#).is_err());
        assert!(parse(b"null").is_err());
    }

    #[test]
    fn invalid_reading_is_dropped_not_clamped() {
        let id = DeviceId::from_system_key(Transport::UsbHid, "k");
        let json = format!(
            r#"{{"schema_version":1,"devices":[{{"id":"{id}","transport":"usb_hid",
                "last_reading":{{"percent":180,"charge":"discharging","at_unix":5}}}}]}}"#
        );
        let (s, notes) = parse(json.as_bytes()).unwrap();
        assert_eq!(s.devices.len(), 1);
        assert_eq!(s.devices[0].last_reading, None);
        assert!(
            s.devices[0].notifications_enabled,
            "по умолчанию уведомления включены"
        );
        assert!(!notes.is_empty());
    }

    #[test]
    fn bad_device_ids_are_removed() {
        let (s, notes) =
            parse(br#"{"schema_version":1,"devices":[{"id":"../../etc","transport":"usb_hid"}]}"#)
                .unwrap();
        assert!(s.devices.is_empty());
        assert!(!notes.is_empty());
    }

    #[test]
    fn utf8_bom_is_accepted() {
        let mut bytes = "\u{feff}".as_bytes().to_vec();
        bytes.extend_from_slice(br#"{"schema_version":1}"#);
        assert!(parse(&bytes).is_ok());
    }

    #[test]
    fn missing_primary_with_backup_restores() {
        let dir = TempDir::new("nobase");
        let s = sample_settings();
        fs::write(
            fsx::backup_path(&dir.0.join(SETTINGS_FILE)),
            serialize(&s).unwrap(),
        )
        .unwrap();
        let r = ConfigStore::new(&dir.0).load();
        assert_eq!(r.source, LoadSource::Backup);
        assert_eq!(r.settings, s);
    }
}
