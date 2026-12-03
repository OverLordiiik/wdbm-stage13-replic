//! Модель настроек приложения и её санитизация.
//!
//! Сериализация в JSON, резервные копии и миграции — в крейте `wdbm-config`;
//! здесь только структура данных и проверка значений, чтобы любой (даже
//! вручную испорченный) файл приводился к допустимому состоянию.
//!
//! В настройках не хранятся MAC-адреса и серийные номера: устройство
//! привязывается по [`DeviceId`] (хеш системного ключа).

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::battery::PollInterval;
use crate::device::{ChargeState, DeviceId, DeviceKind, Percent, Transport, ValidReading};
use crate::i18n::LanguageSetting;
use crate::notify::LowBatteryThreshold;
use crate::priority::TrayPriority;
use crate::time::Timestamp;

/// Текущая версия схемы файла настроек. Увеличивается при несовместимых
/// изменениях; миграции — в `wdbm-config`.
pub const SCHEMA_VERSION: u32 = 1;

/// Максимальная длина пользовательского имени устройства (в символах).
pub const MAX_CUSTOM_NAME_CHARS: usize = 64;

/// Максимальное число сохранённых устройств (защита от раздувания файла).
pub const MAX_SAVED_DEVICES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct AppSettings {
    pub schema_version: u32,
    pub general: GeneralSettings,
    pub appearance: AppearanceSettings,
    pub monitoring: MonitoringSettings,
    pub language: LanguageSetting,
    pub updates: UpdateSettings,
    pub legal: LegalSettings,
    pub devices: Vec<SavedDevice>,
}

impl Default for AppSettings {
    fn default() -> Self {
        AppSettings {
            schema_version: SCHEMA_VERSION,
            general: GeneralSettings::default(),
            appearance: AppearanceSettings::default(),
            monitoring: MonitoringSettings::default(),
            language: LanguageSetting::default(),
            updates: UpdateSettings::default(),
            legal: LegalSettings::default(),
            devices: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct GeneralSettings {
    /// Желаемое состояние автозапуска (фактическое проверяется в реестре).
    pub autostart: bool,
    pub start_minimized: bool,
    pub minimize_to_tray_on_close: bool,
    pub auto_discovery: bool,
    pub auto_save: bool,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        GeneralSettings {
            autostart: false,
            start_minimized: false,
            minimize_to_tray_on_close: true,
            auto_discovery: true,
            auto_save: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Theme {
    Light,
    Dark,
    #[default]
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CardSize {
    Compact,
    #[default]
    Normal,
    Large,
}

/// Вариант отображения в трее.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum TrayStyle {
    #[default]
    Capsule,
    VerticalBar,
    Percent,
    Ring,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct AppearanceSettings {
    pub theme: Theme,
    /// Непрозрачность окна, 60..=100 %.
    pub opacity_percent: u8,
    pub card_size: CardSize,
    pub tray_style: TrayStyle,
}

pub const MIN_OPACITY: u8 = 60;

impl Default for AppearanceSettings {
    fn default() -> Self {
        AppearanceSettings {
            theme: Theme::System,
            opacity_percent: 100,
            card_size: CardSize::Normal,
            tray_style: TrayStyle::Capsule,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct CategorySettings {
    pub bluetooth: bool,
    pub usb_hid: bool,
    pub receivers: bool,
}

impl Default for CategorySettings {
    fn default() -> Self {
        CategorySettings {
            bluetooth: true,
            usb_hid: true,
            receivers: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct MonitoringSettings {
    /// Интервал опроса в секундах (в JSON — число).
    pub interval_secs: PollInterval,
    /// Порог уведомлений (в JSON — 0/10/20/30).
    pub low_battery_threshold: LowBatteryThreshold,
    pub categories: CategorySettings,
    pub tray_priority: TrayPriority,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct UpdateSettings {
    /// Проверять обновления. По умолчанию выключено (`false`): программа не
    /// выходит в сеть, пока пользователь явно не включит эту функцию.
    pub check_enabled: bool,
    /// Время последней проверки (секунды Unix).
    pub last_check_unix: Option<u64>,
    /// Версия, которую пользователь решил пропустить.
    pub skipped_version: Option<String>,
}

/// Принятие пользовательского соглашения.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct LegalSettings {
    /// Версия принятого текста (`legal::AGREEMENT_VERSION`); `None` — не
    /// принималось.
    pub accepted_version: Option<u32>,
    /// Когда принято (секунды Unix).
    pub accepted_at_unix: Option<u64>,
}

/// Последнее достоверное показание в файле настроек.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct StoredReading {
    /// Хранится «сырым» числом и проверяется при загрузке: значение вне
    /// 0..=100 отбрасывается, а не подрезается.
    pub percent: u8,
    pub charge: ChargeState,
    pub at_unix: u64,
}

impl StoredReading {
    pub fn from_valid(r: ValidReading) -> Self {
        StoredReading {
            percent: r.level.get(),
            charge: r.charge,
            at_unix: r.at.0,
        }
    }

    pub fn to_valid(self) -> Option<ValidReading> {
        Some(ValidReading {
            level: Percent::try_from(self.percent).ok()?,
            charge: self.charge,
            at: Timestamp(self.at_unix),
        })
    }
}

/// Устройство, добавленное пользователем или обнаруженное автоматически.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct SavedDevice {
    pub id: DeviceId,
    pub transport: Transport,
    #[cfg_attr(feature = "serde", serde(default))]
    pub kind: DeviceKind,
    /// Имя от системы (для повторного показа до первого обнаружения).
    #[cfg_attr(feature = "serde", serde(default))]
    pub system_name: String,
    #[cfg_attr(feature = "serde", serde(default))]
    pub custom_name: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub manufacturer: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub vendor_id: Option<u16>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub product_id: Option<u16>,
    /// Добавлено вручную (не удаляется при автоочистке).
    #[cfg_attr(feature = "serde", serde(default))]
    pub manual: bool,
    #[cfg_attr(feature = "serde", serde(default = "default_true"))]
    pub notifications_enabled: bool,
    /// Пользовательский приоритет для трея (меньше — важнее).
    #[cfg_attr(feature = "serde", serde(default))]
    pub priority_rank: Option<u32>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub last_reading: Option<StoredReading>,
    /// Уровень, о котором последний раз уведомляли (защита от повтора
    /// после перезапуска). `None` — уведомлений не было или устройство с тех
    /// пор заряжалось.
    #[cfg_attr(feature = "serde", serde(default))]
    pub last_alert_percent: Option<u8>,
}

#[cfg(feature = "serde")]
fn default_true() -> bool {
    true
}

impl SavedDevice {
    /// Имя для отображения: пользовательское, иначе системное.
    pub fn display_name(&self) -> &str {
        self.custom_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.system_name)
    }
}

/// Нормализует пользовательское имя: убирает управляющие символы и лишние
/// пробелы, ограничивает длину. Пустое имя — `None` (вернуть системное).
pub fn sanitize_custom_name(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let truncated: String = cleaned.chars().take(MAX_CUSTOM_NAME_CHARS).collect();
    let trimmed = truncated.trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Результат санитизации: исправленные настройки и список исправлений.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizeReport {
    pub fixes: Vec<String>,
}

impl AppSettings {
    /// Приводит настройки к допустимому состоянию. Возвращает перечень
    /// исправлений (для журнала).
    pub fn sanitize(&mut self) -> SanitizeReport {
        let mut fixes = Vec::new();

        if self.schema_version != SCHEMA_VERSION {
            fixes.push(format!(
                "schema_version {} → {}",
                self.schema_version, SCHEMA_VERSION
            ));
            self.schema_version = SCHEMA_VERSION;
        }

        let opacity = self.appearance.opacity_percent.clamp(MIN_OPACITY, 100);
        if opacity != self.appearance.opacity_percent {
            fixes.push(format!(
                "opacity_percent {} → {}",
                self.appearance.opacity_percent, opacity
            ));
            self.appearance.opacity_percent = opacity;
        }

        // Дубликаты устройств: оставляем первое вхождение.
        let mut seen = std::collections::HashSet::new();
        let before = self.devices.len();
        self.devices.retain(|d| seen.insert(d.id.clone()));
        if self.devices.len() != before {
            fixes.push(format!(
                "удалено дубликатов устройств: {}",
                before - self.devices.len()
            ));
        }

        if self.devices.len() > MAX_SAVED_DEVICES {
            fixes.push(format!("список устройств сокращён до {MAX_SAVED_DEVICES}"));
            self.devices.truncate(MAX_SAVED_DEVICES);
        }

        for d in &mut self.devices {
            // Идентификатор должен иметь известный формат и префикс,
            // совпадающий со способом подключения.
            if DeviceId::parse(d.id.as_str()).is_none() {
                fixes.push(format!("некорректный идентификатор устройства «{}»", d.id));
            }
            if let Some(name) = d.custom_name.take() {
                let clean = sanitize_custom_name(&name);
                if clean.as_deref() != Some(name.as_str()) {
                    fixes.push(format!("имя устройства {} нормализовано", d.id));
                }
                d.custom_name = clean;
            }
            if d.system_name.chars().count() > 256 {
                d.system_name = d.system_name.chars().take(256).collect();
                fixes.push(format!("системное имя устройства {} сокращено", d.id));
            }
            if let Some(r) = d.last_reading {
                if r.to_valid().is_none() {
                    fixes.push(format!(
                        "отброшено недостоверное показание {}% для {}",
                        r.percent, d.id
                    ));
                    d.last_reading = None;
                }
            }
            if let Some(v) = d.last_alert_percent.filter(|v| *v > 100) {
                fixes.push(format!(
                    "отброшен недопустимый уровень уведомления {v}% для {}",
                    d.id
                ));
                d.last_alert_percent = None;
            }
        }
        self.devices
            .retain(|d| DeviceId::parse(d.id.as_str()).is_some());

        SanitizeReport { fixes }
    }

    pub fn find_device(&self, id: &DeviceId) -> Option<&SavedDevice> {
        self.devices.iter().find(|d| &d.id == id)
    }

    pub fn find_device_mut(&mut self, id: &DeviceId) -> Option<&mut SavedDevice> {
        self.devices.iter_mut().find(|d| &d.id == id)
    }

    /// Удаляет устройство. Возвращает `true`, если оно было в списке.
    pub fn remove_device(&mut self, id: &DeviceId) -> bool {
        let before = self.devices.len();
        self.devices.retain(|d| &d.id != id);
        before != self.devices.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(key: &str) -> SavedDevice {
        SavedDevice {
            id: DeviceId::from_system_key(Transport::UsbHid, key),
            transport: Transport::UsbHid,
            kind: DeviceKind::Keyboard,
            system_name: "Keyboard".into(),
            custom_name: None,
            manufacturer: None,
            vendor_id: Some(0x046d),
            product_id: Some(0xc52b),
            manual: true,
            notifications_enabled: true,
            priority_rank: None,
            last_reading: None,
            last_alert_percent: None,
        }
    }

    #[test]
    fn defaults_match_spec() {
        let s = AppSettings::default();
        assert_eq!(s.monitoring.interval_secs.secs(), 30);
        assert_eq!(s.monitoring.low_battery_threshold, LowBatteryThreshold::P20);
        assert!(!s.updates.check_enabled, "сеть выключена по умолчанию");
        assert!(
            !s.general.autostart,
            "системные изменения — только с согласия"
        );
        assert_eq!(s.schema_version, SCHEMA_VERSION);
    }

    #[test]
    fn default_settings_need_no_fixes() {
        let mut s = AppSettings::default();
        assert!(s.sanitize().fixes.is_empty());
    }

    #[test]
    fn sanitize_fixes_bad_values() {
        let mut s = AppSettings {
            schema_version: 0,
            ..Default::default()
        };
        s.appearance.opacity_percent = 5;
        let mut d = device("a");
        d.custom_name = Some("  Моя\u{0007}  мышь\n ".into());
        d.last_reading = Some(StoredReading {
            percent: 150,
            charge: ChargeState::Discharging,
            at_unix: 1,
        });
        d.last_alert_percent = Some(200);
        s.devices = vec![d.clone(), d];

        let report = s.sanitize();
        assert!(!report.fixes.is_empty());
        assert_eq!(s.appearance.opacity_percent, MIN_OPACITY);
        assert_eq!(s.devices.len(), 1);
        assert_eq!(s.devices[0].custom_name.as_deref(), Some("Моя мышь"));
        assert_eq!(s.devices[0].last_alert_percent, None);
        assert_eq!(
            s.devices[0].last_reading, None,
            "150% не подрезается до 100%"
        );
        assert_eq!(s.schema_version, SCHEMA_VERSION);
    }

    #[test]
    fn custom_name_rules() {
        assert_eq!(sanitize_custom_name("   "), None);
        let long = "я".repeat(200);
        assert_eq!(
            sanitize_custom_name(&long).unwrap().chars().count(),
            MAX_CUSTOM_NAME_CHARS
        );
        let mut d = device("x");
        assert_eq!(d.display_name(), "Keyboard");
        d.custom_name = Some("Рабочая".into());
        assert_eq!(d.display_name(), "Рабочая");
    }

    #[test]
    fn stored_reading_roundtrip() {
        let v = ValidReading {
            level: Percent::try_from(42).unwrap(),
            charge: ChargeState::Charging,
            at: Timestamp(1_700_000_000),
        };
        assert_eq!(StoredReading::from_valid(v).to_valid(), Some(v));
    }

    #[test]
    fn device_list_operations() {
        let mut s = AppSettings::default();
        let d = device("k");
        let id = d.id.clone();
        s.devices.push(d);
        assert!(s.find_device(&id).is_some());
        s.find_device_mut(&id).unwrap().priority_rank = Some(1);
        assert_eq!(s.find_device(&id).unwrap().priority_rank, Some(1));
        assert!(s.remove_device(&id));
        assert!(!s.remove_device(&id));
    }

    #[test]
    fn device_count_is_limited() {
        let mut s = AppSettings {
            devices: (0..100).map(|i| device(&format!("d{i}"))).collect(),
            ..Default::default()
        };
        s.sanitize();
        assert_eq!(s.devices.len(), MAX_SAVED_DEVICES);
    }
}
