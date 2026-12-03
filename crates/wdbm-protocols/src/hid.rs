//! Общая (не зависящая от производителя) логика HID.
//!
//! Чистые функции над данными, полученными платформенным слоем из Windows
//! HID API:
//! - разбор пути интерфейса (`MI_xx`, `COLxx`, признак Bluetooth);
//! - группировка интерфейсов составного устройства в одно физическое;
//! - определение типа устройства по Usage Page / Usage;
//! - стандартный уровень заряда HID: Usage Page 0x06 (Generic Device
//!   Controls), Usage 0x20 (Battery Strength) — по спецификации
//!   «HID Usage Tables» USB-IF;
//! - решение, показывать ли устройство в списке.
//!
//! Серийные номера и пути экземпляров используются только как ключ
//! идентификатора (хешируются в `DeviceId`) и не сохраняются.

use std::collections::BTreeMap;

use wdbm_core::device::{DeviceKind, Percent};

use crate::{identify, HidInterfaceInfo, Identification};

/// Generic Desktop Page.
pub const PAGE_GENERIC_DESKTOP: u16 = 0x01;
/// Telephony Device Page (гарнитуры).
pub const PAGE_TELEPHONY: u16 = 0x0b;
/// Consumer Page.
pub const PAGE_CONSUMER: u16 = 0x0c;
/// Generic Device Controls Page.
pub const PAGE_GENERIC_DEVICE: u16 = 0x06;
/// Battery Strength (Generic Device Controls).
pub const USAGE_BATTERY_STRENGTH: u16 = 0x20;

const USAGE_MOUSE: u16 = 0x02;
const USAGE_JOYSTICK: u16 = 0x04;
const USAGE_GAMEPAD: u16 = 0x05;
const USAGE_KEYBOARD: u16 = 0x06;
const USAGE_HEADSET: u16 = 0x05; // Telephony: Headset

/// Сведения из пути интерфейса HID.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathInfo {
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    /// Номер интерфейса составного USB-устройства (`&MI_02`).
    pub interface_number: Option<u8>,
    /// Номер коллекции верхнего уровня (`&COL01`).
    pub collection: Option<u8>,
    /// Интерфейс Bluetooth HID (классический — UUID 0x1124, LE — 0x1812).
    /// Такие устройства обрабатывает источник Bluetooth.
    pub bluetooth: bool,
}

fn hex_after(lower: &str, marker: &str, digits: usize) -> Option<u32> {
    let start = lower.find(marker)? + marker.len();
    let s = lower.get(start..start + digits)?;
    u32::from_str_radix(s, 16).ok()
}

fn dec_or_hex_after(lower: &str, marker: &str) -> Option<u8> {
    hex_after(lower, marker, 2).and_then(|v| u8::try_from(v).ok())
}

/// Разбирает путь интерфейса, например
/// `\\?\hid#vid_046d&pid_c52b&mi_02&col01#8&2a5b&0&0000#{4d1e55b2-…}`.
pub fn parse_path(path: &str) -> PathInfo {
    let lower = path.to_ascii_lowercase();
    let bluetooth = lower.contains("{00001124-0000-1000-8000-00805f9b34fb}")
        || lower.contains("{00001812-0000-1000-8000-00805f9b34fb}");

    let (vendor_id, product_id) = if let Some(v) = hex_after(&lower, "vid_", 4) {
        (
            Some(v as u16),
            hex_after(&lower, "pid_", 4).map(|p| p as u16),
        )
    } else if bluetooth {
        // Bluetooth: `vid&0002046d` (классический) или `vid&02046d` (LE) —
        // младшие 4 цифры — идентификатор производителя.
        let tail4 = |marker: &str| {
            let start = lower.find(marker)? + marker.len();
            let digits: String = lower[start..]
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            if digits.len() < 4 {
                return None;
            }
            u16::from_str_radix(&digits[digits.len() - 4..], 16).ok()
        };
        (tail4("vid&"), tail4("pid&"))
    } else {
        (None, None)
    };

    PathInfo {
        vendor_id,
        product_id,
        interface_number: dec_or_hex_after(&lower, "&mi_"),
        collection: dec_or_hex_after(&lower, "&col"),
        bluetooth,
    }
}

/// Описание стандартного значения Battery Strength в feature-отчёте.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryValueCap {
    pub report_id: u8,
    pub logical_min: i32,
    pub logical_max: i32,
}

/// Переводит сырое значение Battery Strength в проценты по логическому
/// диапазону из дескриптора. Значение вне диапазона — ошибка устройства,
/// а не 0% или 100%.
pub fn battery_percent(raw: u32, cap: BatteryValueCap) -> Option<Percent> {
    let (min, max) = (i64::from(cap.logical_min), i64::from(cap.logical_max));
    if max <= min {
        return None;
    }
    let raw = i64::from(raw);
    if raw < min || raw > max {
        return None;
    }
    let pct = ((raw - min) * 100 + (max - min) / 2) / (max - min);
    Percent::new(pct).ok()
}

/// Один HID-интерфейс (коллекция верхнего уровня), найденный при перечислении.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidInterfaceRecord {
    /// Путь интерфейса для открытия (не сохраняется).
    pub path: String,
    pub info: HidInterfaceInfo,
    pub path_info: PathInfo,
    /// Ключ физического устройства: ID экземпляра родительского
    /// USB-устройства (или путь интерфейса, если родителя нет).
    pub physical_key: String,
    /// Стандартный уровень заряда в feature-отчёте, если объявлен.
    pub battery: Option<BatteryValueCap>,
}

/// Физическое устройство — все интерфейсы с одним `physical_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalDevice {
    pub key: String,
    pub interfaces: Vec<HidInterfaceRecord>,
}

impl PhysicalDevice {
    pub fn vendor_id(&self) -> u16 {
        self.interfaces
            .first()
            .map(|i| i.info.vendor_id)
            .unwrap_or(0)
    }

    pub fn product_id(&self) -> u16 {
        self.interfaces
            .first()
            .map(|i| i.info.product_id)
            .unwrap_or(0)
    }

    /// Первое непустое имя продукта среди интерфейсов.
    pub fn product(&self) -> Option<&str> {
        self.interfaces
            .iter()
            .filter_map(|i| i.info.product.as_deref())
            .find(|s| !s.trim().is_empty())
    }

    pub fn manufacturer(&self) -> Option<&str> {
        self.interfaces
            .iter()
            .filter_map(|i| i.info.manufacturer.as_deref())
            .find(|s| !s.trim().is_empty())
    }

    /// Интерфейс со стандартным уровнем заряда.
    pub fn battery_interface(&self) -> Option<&HidInterfaceRecord> {
        self.interfaces.iter().find(|i| i.battery.is_some())
    }

    /// Тип устройства по коллекциям верхнего уровня.
    pub fn guess_kind(&self) -> DeviceKind {
        let has = |page: u16, usage: u16| {
            self.interfaces
                .iter()
                .any(|i| i.info.usage_page == Some(page) && i.info.usage == Some(usage))
        };
        if has(PAGE_TELEPHONY, USAGE_HEADSET) {
            DeviceKind::Headset
        } else if has(PAGE_GENERIC_DESKTOP, USAGE_GAMEPAD)
            || has(PAGE_GENERIC_DESKTOP, USAGE_JOYSTICK)
        {
            DeviceKind::Gamepad
        } else if has(PAGE_GENERIC_DESKTOP, USAGE_KEYBOARD)
            && !has(PAGE_GENERIC_DESKTOP, USAGE_MOUSE)
        {
            DeviceKind::Keyboard
        } else if has(PAGE_GENERIC_DESKTOP, USAGE_MOUSE)
            && !has(PAGE_GENERIC_DESKTOP, USAGE_KEYBOARD)
        {
            DeviceKind::Mouse
        } else {
            // Комбинированные устройства и приёмники (мышь + клавиатура)
            // определить однозначно нельзя.
            DeviceKind::Other
        }
    }
}

/// Группирует интерфейсы в физические устройства. Интерфейсы Bluetooth
/// исключаются — их обрабатывает источник Bluetooth. Порядок результата
/// детерминирован (по ключу).
pub fn group(records: Vec<HidInterfaceRecord>) -> Vec<PhysicalDevice> {
    let mut map: BTreeMap<String, Vec<HidInterfaceRecord>> = BTreeMap::new();
    for r in records.into_iter().filter(|r| !r.path_info.bluetooth) {
        map.entry(r.physical_key.clone()).or_default().push(r);
    }
    map.into_iter()
        .map(|(key, mut interfaces)| {
            interfaces.sort_by(|a, b| a.path.cmp(&b.path));
            PhysicalDevice { key, interfaces }
        })
        .collect()
}

/// Как показать физическое устройство.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Classification {
    /// Устройство сообщает уровень заряда по стандарту HID.
    StandardBattery,
    /// Приёмник/устройство известного производителя с собственным протоколом.
    Vendor(Identification),
    /// Обычное HID-устройство без сведений о заряде (проводная клавиатура,
    /// тачпад…). В список не попадает — только в диагностику.
    NotRelevant,
}

pub fn classify(device: &PhysicalDevice) -> Classification {
    if device.battery_interface().is_some() {
        return Classification::StandardBattery;
    }
    let ids = device.interfaces.iter().filter_map(|i| identify(&i.info));
    // Предпочитаем самое «сильное» распознавание (например, известный
    // приёмник, а не просто производителя).
    match ids.max_by_key(|id| id.support) {
        Some(id)
            if id.support > crate::SupportLevel::DiagnosticOnly || is_wireless_hint(device) =>
        {
            Classification::Vendor(id)
        }
        _ => Classification::NotRelevant,
    }
}

/// Признак беспроводного устройства по имени продукта (для производителей,
/// чьи устройства без документации показываются только если похожи на
/// беспроводные — чтобы не засорять список проводной периферией).
fn is_wireless_hint(device: &PhysicalDevice) -> bool {
    device.product().is_some_and(|p| {
        let p = p.to_ascii_lowercase();
        [
            "wireless",
            "receiver",
            "dongle",
            "hyperspeed",
            "lightspeed",
            "omni",
            "2.4",
        ]
        .iter()
        .any(|w| p.contains(w))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProtocolFamily, SupportLevel};

    fn rec(path: &str, key: &str, vid: u16, pid: u16, page: u16, usage: u16) -> HidInterfaceRecord {
        HidInterfaceRecord {
            path: path.into(),
            info: HidInterfaceInfo {
                vendor_id: vid,
                product_id: pid,
                usage_page: Some(page),
                usage: Some(usage),
                interface_number: parse_path(path).interface_number,
                product: None,
                manufacturer: None,
            },
            path_info: parse_path(path),
            physical_key: key.into(),
            battery: None,
        }
    }

    #[test]
    fn parses_usb_path() {
        let p = parse_path(
            r"\\?\hid#vid_046d&pid_c52b&mi_02&col01#8&2a5b&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
        );
        assert_eq!(p.vendor_id, Some(0x046d));
        assert_eq!(p.product_id, Some(0xc52b));
        assert_eq!(p.interface_number, Some(2));
        assert_eq!(p.collection, Some(1));
        assert!(!p.bluetooth);
    }

    #[test]
    fn parses_upper_case_and_missing_parts() {
        let p = parse_path(r"\\?\HID#VID_1532&PID_0084#7&1&0&0000#{GUID}");
        assert_eq!(p.vendor_id, Some(0x1532));
        assert_eq!(p.interface_number, None);
        assert_eq!(p.collection, None);
    }

    #[test]
    fn detects_bluetooth_paths() {
        let le = parse_path(
            r"\\?\hid#{00001812-0000-1000-8000-00805f9b34fb}_dev_vid&02046d_pid&b023_rev&0007_d1a2b3c4d5e6&col01#9&1#{4d1e55b2-f16f-11cf-88cb-001111000030}",
        );
        assert!(le.bluetooth);
        assert_eq!(le.vendor_id, Some(0x046d));
        assert_eq!(le.product_id, Some(0xb023));
        let classic = parse_path(
            r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002046d_pid&b01a&col02#8&1#{4d1e55b2}",
        );
        assert!(classic.bluetooth);
        assert_eq!(classic.vendor_id, Some(0x046d));
        assert_eq!(classic.product_id, Some(0xb01a));
        assert_eq!(classic.collection, Some(2));
    }

    #[test]
    fn battery_scaling() {
        let cap100 = BatteryValueCap {
            report_id: 1,
            logical_min: 0,
            logical_max: 100,
        };
        assert_eq!(battery_percent(0, cap100), Percent::new(0).ok());
        assert_eq!(battery_percent(57, cap100), Percent::new(57).ok());
        assert_eq!(battery_percent(100, cap100), Percent::new(100).ok());
        assert_eq!(battery_percent(101, cap100), None, "вне диапазона — ошибка");

        let cap255 = BatteryValueCap {
            logical_max: 255,
            ..cap100
        };
        assert_eq!(battery_percent(255, cap255), Percent::new(100).ok());
        assert_eq!(battery_percent(128, cap255), Percent::new(50).ok());

        let broken = BatteryValueCap {
            logical_min: 10,
            logical_max: 10,
            ..cap100
        };
        assert_eq!(battery_percent(10, broken), None);
    }

    #[test]
    fn groups_composite_interfaces_and_skips_bluetooth() {
        let records = vec![
            rec(
                r"\\?\hid#vid_046d&pid_c52b&mi_00#a",
                "USB\\VID_046D&PID_C52B\\1",
                0x046d,
                0xc52b,
                1,
                6,
            ),
            rec(
                r"\\?\hid#vid_046d&pid_c52b&mi_01&col01#b",
                "USB\\VID_046D&PID_C52B\\1",
                0x046d,
                0xc52b,
                1,
                2,
            ),
            rec(
                r"\\?\hid#vid_046d&pid_c52b&mi_02&col01#c",
                "USB\\VID_046D&PID_C52B\\1",
                0x046d,
                0xc52b,
                0xff00,
                1,
            ),
            rec(
                r"\\?\hid#vid_046d&pid_c52b&mi_00#d",
                "USB\\VID_046D&PID_C52B\\2",
                0x046d,
                0xc52b,
                1,
                6,
            ),
            rec(
                r"\\?\hid#{00001812-0000-1000-8000-00805f9b34fb}_dev_vid&02046d_pid&b023#e",
                "BTH",
                0x046d,
                0xb023,
                1,
                2,
            ),
        ];
        let groups = group(records);
        assert_eq!(
            groups.len(),
            2,
            "два одинаковых приёмника — два устройства, BT исключён"
        );
        assert_eq!(groups[0].interfaces.len(), 3);
        assert_eq!(groups[1].interfaces.len(), 1);
    }

    #[test]
    fn kind_guessing() {
        let dev = |recs: Vec<HidInterfaceRecord>| PhysicalDevice {
            key: "k".into(),
            interfaces: recs,
        };
        assert_eq!(
            dev(vec![rec("a", "k", 1, 1, 1, 2)]).guess_kind(),
            DeviceKind::Mouse
        );
        assert_eq!(
            dev(vec![
                rec("a", "k", 1, 1, 1, 6),
                rec("b", "k", 1, 1, 0x0c, 1)
            ])
            .guess_kind(),
            DeviceKind::Keyboard
        );
        assert_eq!(
            dev(vec![rec("a", "k", 1, 1, 0x0b, 5)]).guess_kind(),
            DeviceKind::Headset
        );
        assert_eq!(
            dev(vec![rec("a", "k", 1, 1, 1, 5)]).guess_kind(),
            DeviceKind::Gamepad
        );
        assert_eq!(
            dev(vec![rec("a", "k", 1, 1, 1, 6), rec("b", "k", 1, 1, 1, 2)]).guess_kind(),
            DeviceKind::Other
        );
    }

    #[test]
    fn classification() {
        // Известный приёмник Logitech — показывается (поддержка запланирована).
        let unifying = PhysicalDevice {
            key: "k".into(),
            interfaces: vec![rec("a", "k", 0x046d, 0xc52b, 0xff00, 1)],
        };
        match classify(&unifying) {
            Classification::Vendor(id) => {
                assert_eq!(id.family, ProtocolFamily::LogitechUnifying);
                assert_eq!(id.support, SupportLevel::Experimental);
            }
            other => panic!("{other:?}"),
        }

        // Проводная мышь Razer без признаков беспроводности — не засоряет список.
        let wired = PhysicalDevice {
            key: "k".into(),
            interfaces: vec![rec("a", "k", 0x1532, 0x0084, 1, 2)],
        };
        assert_eq!(classify(&wired), Classification::NotRelevant);

        // Беспроводная Razer — показывается как «только диагностика».
        let mut wireless = wired.clone();
        wireless.interfaces[0].info.product = Some("Razer Viper Ultimate (Wireless)".into());
        assert!(matches!(classify(&wireless), Classification::Vendor(_)));

        // Устройство со стандартным уровнем заряда — всегда в списке.
        let mut std_batt = PhysicalDevice {
            key: "k".into(),
            interfaces: vec![rec("a", "k", 0x1234, 0x5678, 1, 2)],
        };
        std_batt.interfaces[0].battery = Some(BatteryValueCap {
            report_id: 3,
            logical_min: 0,
            logical_max: 100,
        });
        assert_eq!(classify(&std_batt), Classification::StandardBattery);

        // Неизвестное проводное устройство — не показывается.
        let generic = PhysicalDevice {
            key: "k".into(),
            interfaces: vec![rec("a", "k", 0x1234, 0x5678, 1, 6)],
        };
        assert_eq!(classify(&generic), Classification::NotRelevant);
    }
}
