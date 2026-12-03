//! Общая модель устройств.
//!
//! Ключевые правила из ТЗ, которые закреплены типами:
//! - неизвестный заряд — это `None`, а не 0% ([`Percent`] нельзя создать вне 0..=100);
//! - у каждого устройства собственный стабильный [`DeviceId`], поэтому данные
//!   двух одинаковых мышей не смешиваются;
//! - запись о сопряжении не означает подключения — состояние подключения
//!   хранится отдельно ([`ConnectionState`]).

use std::fmt;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::time::Timestamp;

// ---------------------------------------------------------------------------
// Процент заряда
// ---------------------------------------------------------------------------

/// Уровень заряда в процентах, гарантированно в диапазоне 0..=100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Percent(u8);

/// Ошибка: значение процента вне диапазона 0..=100.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PercentOutOfRange(pub i64);

impl fmt::Display for PercentOutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "уровень заряда {} вне диапазона 0..=100", self.0)
    }
}

impl std::error::Error for PercentOutOfRange {}

impl Percent {
    pub const ZERO: Percent = Percent(0);
    pub const FULL: Percent = Percent(100);

    /// Создаёт процент, отклоняя значения вне диапазона (без «подрезки»:
    /// значение 150 от устройства — это ошибка протокола, а не 100%).
    pub fn new(value: i64) -> Result<Self, PercentOutOfRange> {
        if (0..=100).contains(&value) {
            Ok(Percent(value as u8))
        } else {
            Err(PercentOutOfRange(value))
        }
    }

    pub fn get(self) -> u8 {
        self.0
    }

    /// Модуль разницы двух показаний в процентных пунктах.
    pub fn abs_diff(self, other: Percent) -> u8 {
        self.0.abs_diff(other.0)
    }
}

impl TryFrom<u8> for Percent {
    type Error = PercentOutOfRange;
    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Percent::new(value as i64)
    }
}

impl fmt::Display for Percent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", self.0)
    }
}

// ---------------------------------------------------------------------------
// Классификация
// ---------------------------------------------------------------------------

/// Тип устройства.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum DeviceKind {
    Mouse,
    Keyboard,
    Headset,
    Headphones,
    Gamepad,
    #[default]
    Other,
}

impl DeviceKind {
    /// Ключ локализации названия типа.
    pub fn i18n_key(self) -> &'static str {
        match self {
            DeviceKind::Mouse => "kind.mouse",
            DeviceKind::Keyboard => "kind.keyboard",
            DeviceKind::Headset => "kind.headset",
            DeviceKind::Headphones => "kind.headphones",
            DeviceKind::Gamepad => "kind.gamepad",
            DeviceKind::Other => "kind.other",
        }
    }

    /// Наушники и гарнитуры считаются одной категорией для приоритета трея.
    pub fn is_audio(self) -> bool {
        matches!(self, DeviceKind::Headset | DeviceKind::Headphones)
    }
}

/// Способ подключения / источник данных.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Transport {
    /// Классический Bluetooth (заряд — из свойств устройства Windows).
    BluetoothClassic,
    /// Bluetooth Low Energy (заряд — GATT Battery Service).
    BluetoothLe,
    /// Проводное или беспроводное USB HID-устройство без протокола производителя.
    UsbHid,
    /// Устройство за USB-приёмником 2.4 ГГц с протоколом производителя.
    Receiver24,
}

impl Transport {
    /// Короткий префикс для идентификатора устройства.
    pub fn id_prefix(self) -> &'static str {
        match self {
            Transport::BluetoothClassic => "btc",
            Transport::BluetoothLe => "ble",
            Transport::UsbHid => "hid",
            Transport::Receiver24 => "rx",
        }
    }

    pub fn i18n_key(self) -> &'static str {
        match self {
            Transport::BluetoothClassic => "transport.bt_classic",
            Transport::BluetoothLe => "transport.ble",
            Transport::UsbHid => "transport.usb_hid",
            Transport::Receiver24 => "transport.receiver",
        }
    }

    /// Категория устройств, которую пользователь может отключить в настройках.
    pub fn category(self) -> DeviceCategory {
        match self {
            Transport::BluetoothClassic | Transport::BluetoothLe => DeviceCategory::Bluetooth,
            Transport::UsbHid => DeviceCategory::UsbHid,
            Transport::Receiver24 => DeviceCategory::Receiver24,
        }
    }
}

/// Категория для включения/отключения мониторинга.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceCategory {
    Bluetooth,
    UsbHid,
    Receiver24,
}

// ---------------------------------------------------------------------------
// Идентификатор
// ---------------------------------------------------------------------------

/// Стабильный идентификатор устройства.
///
/// Строится из способа подключения и системного ключа устройства (адрес
/// Bluetooth, путь экземпляра HID + серийный номер, номер слота приёмника).
/// Сам ключ не хранится: используется 64-битный хеш FNV-1a, детерминированный
/// между версиями и запусками. Это позволяет повторно находить устройство после
/// перезагрузки, не сохраняя в настройках MAC-адрес или серийный номер.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct DeviceId(String);

impl DeviceId {
    /// Создаёт идентификатор из системного ключа.
    pub fn from_system_key(transport: Transport, stable_key: &str) -> Self {
        // Регистр и пробелы в путях Windows не значимы — нормализуем.
        let normalized: String = stable_key
            .trim()
            .chars()
            .flat_map(|c| c.to_lowercase())
            .collect();
        DeviceId(format!(
            "{}:{:016x}",
            transport.id_prefix(),
            fnv1a64(normalized.as_bytes())
        ))
    }

    /// Восстанавливает идентификатор из сохранённой строки, проверяя формат.
    pub fn parse(s: &str) -> Option<Self> {
        let (prefix, hash) = s.split_once(':')?;
        let prefix_ok = ["btc", "ble", "hid", "rx"].contains(&prefix);
        let hash_ok = hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        (prefix_ok && hash_ok).then(|| DeviceId(s.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 64-битный FNV-1a. Не криптографический: нужен только детерминизм.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    bytes
        .iter()
        .fold(OFFSET, |hash, &b| (hash ^ u64::from(b)).wrapping_mul(PRIME))
}

// ---------------------------------------------------------------------------
// Состояния
// ---------------------------------------------------------------------------

/// Состояние подключения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionState {
    Connected,
    #[default]
    Disconnected,
    /// Устройство известно системе, но не отвечает (сон, вне зоны действия).
    Asleep,
}

/// Состояние зарядки, сообщённое устройством.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ChargeState {
    Discharging,
    Charging,
    Full,
    /// Устройство не сообщает, заряжается ли оно.
    #[default]
    Unknown,
}

impl ChargeState {
    /// Устройство явно сообщает, что подключено к питанию.
    pub fn on_power(self) -> bool {
        matches!(self, ChargeState::Charging | ChargeState::Full)
    }
}

/// Одно показание, полученное от источника данных.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatterySample {
    /// `None` — устройство на связи, но уровень заряда не сообщает.
    pub level: Option<Percent>,
    pub charge: ChargeState,
}

impl BatterySample {
    pub fn known(level: Percent, charge: ChargeState) -> Self {
        BatterySample {
            level: Some(level),
            charge,
        }
    }

    pub fn unknown_level(charge: ChargeState) -> Self {
        BatterySample {
            level: None,
            charge,
        }
    }
}

/// Достоверное показание, принятое монитором.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidReading {
    pub level: Percent,
    pub charge: ChargeState,
    pub at: Timestamp,
}

/// Итоговое состояние для отображения на карточке (ТЗ, раздел 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayState {
    Connected,
    Disconnected,
    Asleep,
    Charging,
    Full,
    UnknownLevel,
    ReadError,
}

impl DisplayState {
    pub fn i18n_key(self) -> &'static str {
        match self {
            DisplayState::Connected => "state.connected",
            DisplayState::Disconnected => "state.disconnected",
            DisplayState::Asleep => "state.asleep",
            DisplayState::Charging => "state.charging",
            DisplayState::Full => "state.full",
            DisplayState::UnknownLevel => "state.unknown_level",
            DisplayState::ReadError => "state.read_error",
        }
    }
}

/// Статическая информация об устройстве, полученная при обнаружении.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub transport: Transport,
    pub kind: DeviceKind,
    /// Имя, которое сообщает система или устройство.
    pub system_name: String,
    pub manufacturer: Option<String>,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_accepts_full_range() {
        for v in 0..=100 {
            assert_eq!(Percent::new(v).unwrap().get() as i64, v);
        }
    }

    #[test]
    fn percent_rejects_out_of_range_without_clamping() {
        assert_eq!(Percent::new(-1), Err(PercentOutOfRange(-1)));
        assert_eq!(Percent::new(101), Err(PercentOutOfRange(101)));
        assert!(Percent::try_from(255u8).is_err());
    }

    #[test]
    fn unknown_level_is_not_zero() {
        let unknown = BatterySample::unknown_level(ChargeState::Unknown);
        let zero = BatterySample::known(Percent::ZERO, ChargeState::Unknown);
        assert_ne!(unknown, zero);
        assert_eq!(unknown.level, None);
    }

    #[test]
    fn device_id_is_stable_and_normalized() {
        let a = DeviceId::from_system_key(Transport::BluetoothLe, "AA:BB:CC:DD:EE:FF");
        let b = DeviceId::from_system_key(Transport::BluetoothLe, " aa:bb:cc:dd:ee:ff ");
        assert_eq!(a, b);
        // Известное значение защищает от случайного изменения алгоритма,
        // которое сломало бы сохранённые привязки.
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn device_id_differs_for_identical_models() {
        let first = DeviceId::from_system_key(Transport::UsbHid, r"HID\VID_046D&PID_C52B\7&1");
        let second = DeviceId::from_system_key(Transport::UsbHid, r"HID\VID_046D&PID_C52B\7&2");
        assert_ne!(first, second);
    }

    #[test]
    fn device_id_does_not_contain_raw_key() {
        let id = DeviceId::from_system_key(Transport::BluetoothClassic, "AA:BB:CC:DD:EE:FF");
        assert!(!id.as_str().to_lowercase().contains("aa:bb"));
        assert!(id.as_str().starts_with("btc:"));
    }

    #[test]
    fn device_id_parse_roundtrip_and_validation() {
        let id = DeviceId::from_system_key(Transport::Receiver24, "slot-1");
        assert_eq!(DeviceId::parse(id.as_str()), Some(id));
        assert_eq!(DeviceId::parse("xyz:0011223344556677"), None);
        assert_eq!(DeviceId::parse("hid:short"), None);
        assert_eq!(DeviceId::parse("garbage"), None);
    }
}
