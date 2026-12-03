//! Протоколы производителей для приёмников 2.4 ГГц.
//!
//! Архитектура:
//! - [`HidInterfaceInfo`] — описание HID-интерфейса, полученное при перечислении;
//! - [`HidTransport`] — абстракция ввода-вывода HID (реализуется платформенным
//!   слоем на Windows HID API и поддельным транспортом в тестах);
//! - [`VendorAdapter`] — адаптер протокола: распознаёт свои интерфейсы и
//!   читает заряд через `HidTransport`;
//! - [`identify`] — определяет семейство приёмника по VID/PID и сообщает
//!   честный уровень поддержки.
//!
//! Каждый производитель — в отдельном модуле. Правила (ТЗ, раздел 5):
//! - команды протоколов не придумываются: адаптер реализуется только по
//!   опубликованной документации или открытым проверенным реализациям, и
//!   до проверки на реальном устройстве не помечается как поддерживаемый;
//! - без документации устройство помечается «только диагностика»;
//! - адаптеры только читают состояние и не меняют настройки периферии.

use std::fmt;
use std::time::Duration;

use wdbm_core::device::BatterySample;

pub mod asus;
pub mod bluetooth;
pub mod hid;
pub mod hidpp;
pub mod hyperx;
pub mod logitech;
pub mod razer;

/// Описание HID-интерфейса (из Windows HID API).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HidInterfaceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    /// Top-level collection: Usage Page.
    pub usage_page: Option<u16>,
    /// Top-level collection: Usage.
    pub usage: Option<u16>,
    /// Номер интерфейса составного USB-устройства (`MI_xx`), если есть.
    pub interface_number: Option<u8>,
    pub product: Option<String>,
    pub manufacturer: Option<String>,
}

/// Семейство протокола.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolFamily {
    LogitechUnifying,
    LogitechBolt,
    LogitechLightspeed,
    /// Устройство Logitech вне списка известных приёмников.
    LogitechOther,
    RazerHyperSpeed,
    AsusRogOmni,
    HyperX,
}

impl ProtocolFamily {
    pub fn display_name(self) -> &'static str {
        match self {
            ProtocolFamily::LogitechUnifying => "Logitech Unifying",
            ProtocolFamily::LogitechBolt => "Logitech Bolt",
            ProtocolFamily::LogitechLightspeed => "Logitech LIGHTSPEED",
            ProtocolFamily::LogitechOther => "Logitech",
            ProtocolFamily::RazerHyperSpeed => "Razer HyperSpeed",
            ProtocolFamily::AsusRogOmni => "ASUS ROG Omni",
            ProtocolFamily::HyperX => "HyperX",
        }
    }
}

/// Уровень поддержки — показывается пользователю как есть.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SupportLevel {
    /// Нет публичной документации: только диагностическая информация.
    DiagnosticOnly,
    /// Протокол задокументирован, адаптер запланирован, но ещё не реализован.
    Planned,
    /// Адаптер реализован, но не подтверждён на реальном устройстве;
    /// по умолчанию выключен.
    Experimental,
    /// Подтверждено ручным тестированием на реальном устройстве.
    Verified,
}

impl SupportLevel {
    pub fn can_read_battery(self) -> bool {
        matches!(self, SupportLevel::Experimental | SupportLevel::Verified)
    }
}

/// Результат распознавания интерфейса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identification {
    pub family: ProtocolFamily,
    pub support: SupportLevel,
    /// Пояснение для диагностики (на английском — уходит в отчёты).
    pub note: &'static str,
    /// Процессы официального ПО, при работе которых адаптер не должен
    /// конкурировать за интерфейс (используется политикой конфликтов).
    pub vendor_software: &'static [&'static str],
}

/// Определяет семейство приёмника. `None` — производитель неизвестен.
pub fn identify(info: &HidInterfaceInfo) -> Option<Identification> {
    logitech::identify(info)
        .or_else(|| razer::identify(info))
        .or_else(|| asus::identify(info))
        .or_else(|| hyperx::identify(info))
}

// ---------------------------------------------------------------------------
// Транспорт и адаптер
// ---------------------------------------------------------------------------

/// Ошибка обмена с устройством.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    Timeout,
    /// Интерфейс занят (например, официальным ПО).
    Busy,
    /// Устройство вернуло ответ, не соответствующий протоколу.
    Malformed(String),
    /// Устройство сообщило об ошибке протокола.
    DeviceError(u8),
    /// Устройство не поддерживает нужную функцию.
    FeatureNotSupported,
    /// Устройство сопряжено, но сейчас недоступно (выключено, спит).
    DeviceOffline,
    Io(String),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtocolError::Timeout => write!(f, "timeout"),
            ProtocolError::Busy => write!(f, "interface busy"),
            ProtocolError::Malformed(m) => write!(f, "malformed response: {m}"),
            ProtocolError::DeviceError(c) => write!(f, "device error 0x{c:02x}"),
            ProtocolError::FeatureNotSupported => write!(f, "feature not supported"),
            ProtocolError::DeviceOffline => write!(f, "device offline"),
            ProtocolError::Io(m) => write!(f, "I/O error: {m}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Ввод-вывод HID-интерфейса.
pub trait HidTransport {
    /// Отправляет output report (первый байт — Report ID).
    fn write_report(&mut self, report: &[u8]) -> Result<(), ProtocolError>;
    /// Читает input report с таймаутом. Возвращает число прочитанных байт.
    fn read_report(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, ProtocolError>;
    /// Получает feature report (первый байт `buf` — Report ID).
    fn get_feature(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError>;
}

/// Способ чтения заряда, который адаптер определил при перечислении.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VendorAccess {
    Hidpp(hidpp::BatteryAccess),
}

/// Состояние устройства за приёмником.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VendorStatus {
    /// На связи, заряд читается.
    Readable(VendorAccess),
    /// На связи, но заряд по протоколу не читается; `reason_key` — ключ
    /// локализованной причины.
    NotReadable { reason_key: &'static str },
    /// Сопряжено, но сейчас недоступно.
    Offline,
}

/// Устройство за приёмником.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorDevice {
    /// Номер на приёмнике.
    pub slot: u8,
    pub name: Option<String>,
    pub kind: wdbm_core::device::DeviceKind,
    pub status: VendorStatus,
}

/// Адаптер протокола производителя.
pub trait VendorAdapter: Send + Sync {
    /// Подходит ли адаптер для семейства, распознанного [`identify`].
    fn handles(&self, family: ProtocolFamily) -> bool;
    /// HID-коллекции (Usage Page, Usage), через которые идёт обмен.
    fn collections(&self) -> &'static [(u16, u16)];
    /// Перечисляет устройства за приёмником.
    fn list_devices(
        &self,
        transport: &mut dyn HidTransport,
    ) -> Result<Vec<VendorDevice>, ProtocolError>;
    /// Читает заряд устройства.
    fn read_battery(
        &self,
        transport: &mut dyn HidTransport,
        device: &VendorDevice,
    ) -> Result<BatterySample, ProtocolError>;
}

/// Реестр реализованных адаптеров. Устройства семейств без адаптера
/// честно показываются как «не поддерживаются».
pub fn adapters() -> Vec<Box<dyn VendorAdapter>> {
    vec![Box::new(logitech::HidppAdapter)]
}

/// Индекс адаптера для семейства, если он есть.
pub fn adapter_for(adapters: &[Box<dyn VendorAdapter>], family: ProtocolFamily) -> Option<usize> {
    adapters.iter().position(|a| a.handles(family))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hid(vid: u16, pid: u16) -> HidInterfaceInfo {
        HidInterfaceInfo {
            vendor_id: vid,
            product_id: pid,
            ..Default::default()
        }
    }

    #[test]
    fn known_logitech_receivers() {
        assert_eq!(
            identify(&hid(0x046d, 0xc52b)).unwrap().family,
            ProtocolFamily::LogitechUnifying
        );
        assert_eq!(
            identify(&hid(0x046d, 0xc548)).unwrap().family,
            ProtocolFamily::LogitechBolt
        );
        assert_eq!(
            identify(&hid(0x046d, 0xc539)).unwrap().family,
            ProtocolFamily::LogitechLightspeed
        );
        assert_eq!(
            identify(&hid(0x046d, 0x0001)).unwrap().family,
            ProtocolFamily::LogitechOther
        );
    }

    #[test]
    fn other_vendors_are_diagnostic_only() {
        for vid in [0x1532, 0x0b05, 0x0951] {
            let id = identify(&hid(vid, 0x1234)).unwrap();
            assert_eq!(id.support, SupportLevel::DiagnosticOnly, "{vid:04x}");
            assert!(!id.support.can_read_battery());
        }
    }

    #[test]
    fn unknown_vendor_is_none() {
        assert!(identify(&hid(0xdead, 0xbeef)).is_none());
    }

    #[test]
    fn logitech_receivers_are_experimental_not_verified() {
        let list = adapters();
        for pid in [
            0xc52b, 0xc532, 0xc548, 0xc539, 0xc53a, 0xc53f, 0xc545, 0xc547, 0xc54d,
        ] {
            let id = identify(&hid(0x046d, pid)).unwrap();
            // Без проверки на реальном оборудовании — не «Verified».
            assert_eq!(id.support, SupportLevel::Experimental, "{pid:04x}");
            assert!(id.support.can_read_battery());
            assert!(adapter_for(&list, id.family).is_some());
        }
        // Неизвестные устройства Logitech и другие производители — без адаптера.
        let other = identify(&hid(0x046d, 0x0001)).unwrap();
        assert!(adapter_for(&list, other.family).is_none());
        let razer = identify(&hid(0x1532, 0x1234)).unwrap();
        assert!(adapter_for(&list, razer.family).is_none());
    }
}
