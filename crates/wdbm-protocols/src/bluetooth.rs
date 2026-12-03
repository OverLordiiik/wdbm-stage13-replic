//! Независимая от платформы логика Bluetooth.
//!
//! Windows хранит сведения о сопряжённых Bluetooth-устройствах в свойствах
//! узлов диспетчера устройств:
//! - уровень заряда — свойство `{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2`
//!   (байт, проценты). Windows заполняет его сама: для Bluetooth LE — из
//!   стандартной службы Battery Service, для классического Bluetooth — из
//!   индикаторов профиля Hands-Free. Это то же значение, что показывают
//!   «Параметры → Bluetooth и устройства»;
//! - состояние подключения — свойство
//!   `{83DA6326-97A6-4088-9453-A1923F573B29} 15` (логическое).
//!
//! Одно физическое устройство представлено несколькими узлами (основной
//! узел, узлы служб, узел Hands-Free). Здесь узлы группируются по адресу
//! Bluetooth, и из них собирается одно устройство.
//!
//! Адрес используется только как вход хеш-функции идентификатора и нигде
//! не сохраняется и не выводится в открытом виде.

use std::collections::BTreeMap;

use wdbm_core::battery::PollOutcome;
use wdbm_core::device::{
    BatterySample, ChargeState, ConnectionState, DeviceKind, Percent, Transport,
};
use wdbm_core::source::BatteryCapability;

/// Короткие UUID служб Bluetooth SIG, которые важны для программы.
pub const SVC_HEADSET: u16 = 0x1108;
pub const SVC_AUDIO_SINK: u16 = 0x110B;
pub const SVC_HANDSFREE: u16 = 0x111E;
pub const SVC_HID: u16 = 0x1124;
pub const SVC_BATTERY: u16 = 0x180F;
pub const SVC_HOGP: u16 = 0x1812;

/// Перечислители диспетчера устройств, которые обходит источник Bluetooth.
pub const ENUMERATORS: [&str; 4] = ["BTHENUM", "BTHLE", "BTHLEDEVICE", "BTHHFENUM"];

/// Откуда узел: по перечислителю в начале ID экземпляра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeOrigin {
    /// `BTHENUM\…` — классический Bluetooth (основной узел или служба).
    Classic,
    /// `BTHHFENUM\…` — аудиоузел Hands-Free (классический Bluetooth).
    HandsFree,
    /// `BTHLE\…`, `BTHLEDEVICE\…` — Bluetooth LE.
    Le,
}

/// Определяет происхождение узла по ID экземпляра.
pub fn origin(instance_id: &str) -> Option<NodeOrigin> {
    let enumerator = instance_id.split('\\').next()?.to_ascii_uppercase();
    match enumerator.as_str() {
        "BTHENUM" => Some(NodeOrigin::Classic),
        "BTHHFENUM" => Some(NodeOrigin::HandsFree),
        "BTHLE" | "BTHLEDEVICE" => Some(NodeOrigin::Le),
        _ => None,
    }
}

/// Основной узел устройства (`BTHENUM\DEV_…`, `BTHLE\DEV_…`).
pub fn is_main_node(instance_id: &str) -> bool {
    let upper = instance_id.to_ascii_uppercase();
    upper.starts_with("BTHENUM\\DEV_") || upper.starts_with("BTHLE\\DEV_")
}

fn is_sep(c: Option<char>) -> bool {
    matches!(c, None | Some('_' | '&' | '\\'))
}

/// Извлекает адрес Bluetooth (12 шестнадцатеричных цифр) из ID экземпляра.
///
/// Адрес стоит после `DEV_`, после `_` или `&` и ограничен такими же
/// разделителями. Последняя группа GUID (`…-00805F9B34FB}`) не подходит,
/// потому что перед ней дефис. Нулевой адрес отбрасывается.
/// Результат — в верхнем регистре.
pub fn parse_address(instance_id: &str) -> Option<String> {
    let chars: Vec<char> = instance_id.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_hexdigit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_ascii_hexdigit() {
            i += 1;
        }
        let before = if start == 0 {
            None
        } else {
            Some(chars[start - 1])
        };
        let after = chars.get(i).copied();
        if i - start == 12 && is_sep(before) && is_sep(after) {
            let addr: String = chars[start..i]
                .iter()
                .collect::<String>()
                .to_ascii_uppercase();
            if addr != "000000000000" {
                return Some(addr);
            }
        }
    }
    None
}

/// Извлекает короткий UUID службы из ID экземпляра
/// (`{0000110B-0000-1000-8000-00805F9B34FB}` → `0x110B`).
/// Учитываются только UUID на базе Bluetooth SIG.
pub fn parse_service(instance_id: &str) -> Option<u16> {
    let upper = instance_id.to_ascii_uppercase();
    let open = upper.find('{')?;
    let close = upper[open..].find('}')? + open;
    let guid = &upper[open + 1..close];
    if guid.len() != 36 || !guid.ends_with("-0000-1000-8000-00805F9B34FB") {
        return None;
    }
    let head = &guid[..8];
    if !head.starts_with("0000") {
        return None;
    }
    u16::from_str_radix(&head[4..], 16).ok()
}

/// Сведения об одном узле диспетчера устройств.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtNode {
    /// Адрес (из ID экземпляра самого узла или его родителя).
    pub address: String,
    pub origin: NodeOrigin,
    pub is_main: bool,
    pub service: Option<u16>,
    pub name: Option<String>,
    /// Значение свойства уровня заряда «как есть».
    pub battery_raw: Option<u8>,
    pub connected: Option<bool>,
}

/// Физическое Bluetooth-устройство, собранное из узлов.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtDevice {
    pub address: String,
    pub le: bool,
    pub name: Option<String>,
    /// Заряд из свойства Windows; `None`, если свойства нет или значение
    /// вне 0–100.
    pub battery: Option<Percent>,
    pub connected: Option<bool>,
    pub services: Vec<u16>,
    pub hands_free: bool,
}

/// Собирает устройство из его узлов (все узлы — с одним адресом).
pub fn summarize(address: &str, nodes: &[BtNode]) -> BtDevice {
    let main = nodes.iter().find(|n| n.is_main);
    let valid = |n: &BtNode| n.battery_raw.and_then(|b| Percent::new(i64::from(b)).ok());

    // Заряд: сначала основной узел, затем любой другой (для классических
    // гарнитур значение лежит на узле Hands-Free).
    let battery = main
        .and_then(valid)
        .or_else(|| nodes.iter().find_map(valid));

    // Подключение: значение основного узла; если его нет — «подключено»,
    // если хоть один узел подключён; иначе «отключено», если хоть один узел
    // сообщил это; иначе неизвестно.
    let connected = main.and_then(|n| n.connected).or_else(|| {
        if nodes.iter().any(|n| n.connected == Some(true)) {
            Some(true)
        } else if nodes.iter().any(|n| n.connected == Some(false)) {
            Some(false)
        } else {
            None
        }
    });

    let name = main
        .and_then(|n| n.name.clone())
        .or_else(|| nodes.iter().find_map(|n| n.name.clone()));

    let mut services: Vec<u16> = nodes.iter().filter_map(|n| n.service).collect();
    services.sort_unstable();
    services.dedup();

    BtDevice {
        address: address.to_string(),
        le: main
            .map(|n| n.origin == NodeOrigin::Le)
            .unwrap_or_else(|| nodes.iter().any(|n| n.origin == NodeOrigin::Le)),
        name,
        battery,
        connected,
        services,
        hands_free: nodes.iter().any(|n| n.origin == NodeOrigin::HandsFree),
    }
}

/// Группирует узлы по адресу. Порядок результата детерминирован.
pub fn group(nodes: Vec<BtNode>) -> Vec<BtDevice> {
    let mut map: BTreeMap<String, Vec<BtNode>> = BTreeMap::new();
    for n in nodes {
        map.entry(n.address.clone()).or_default().push(n);
    }
    map.iter().map(|(addr, ns)| summarize(addr, ns)).collect()
}

const MOUSE_HINTS: [&str; 5] = ["mouse", "мыш", "mx master", "mx anywhere", "trackball"];
const KEYBOARD_HINTS: [&str; 4] = ["keyboard", "клавиат", "keys", "mx mechanical"];
const GAMEPAD_HINTS: [&str; 6] = [
    "controller",
    "gamepad",
    "геймпад",
    "xbox",
    "dualsense",
    "joy-con",
];
const HEADPHONE_HINTS: [&str; 8] = [
    "headphone",
    "наушник",
    "buds",
    "airpods",
    "earbuds",
    "wh-",
    "wf-",
    "freebuds",
];
const HEADSET_HINTS: [&str; 2] = ["headset", "гарнитур"];

impl BtDevice {
    fn has(&self, svc: u16) -> bool {
        self.services.contains(&svc)
    }

    fn name_has(&self, hints: &[&str]) -> bool {
        let Some(name) = &self.name else { return false };
        let lower = name.to_lowercase();
        hints.iter().any(|h| lower.contains(h))
    }

    fn is_audio(&self) -> bool {
        self.hands_free
            || self.has(SVC_AUDIO_SINK)
            || self.has(SVC_HANDSFREE)
            || self.has(SVC_HEADSET)
    }

    fn is_hid(&self) -> bool {
        self.has(SVC_HID) || self.has(SVC_HOGP)
    }

    /// Показывать ли устройство: периферия ввода, аудио или устройство,
    /// для которого Windows сообщает заряд. Телефоны, компьютеры и прочие
    /// сопряжённые устройства без этих признаков не показываются.
    pub fn is_relevant(&self) -> bool {
        self.battery.is_some() || self.is_audio() || self.is_hid() || self.has(SVC_BATTERY)
    }

    pub fn transport(&self) -> Transport {
        if self.le {
            Transport::BluetoothLe
        } else {
            Transport::BluetoothClassic
        }
    }

    /// Тип устройства по службам и имени.
    pub fn guess_kind(&self) -> DeviceKind {
        if self.name_has(&GAMEPAD_HINTS) {
            DeviceKind::Gamepad
        } else if self.name_has(&MOUSE_HINTS) {
            DeviceKind::Mouse
        } else if self.name_has(&KEYBOARD_HINTS) {
            DeviceKind::Keyboard
        } else if self.name_has(&HEADSET_HINTS) {
            DeviceKind::Headset
        } else if self.name_has(&HEADPHONE_HINTS) {
            DeviceKind::Headphones
        } else if self.is_audio() {
            // Есть микрофонный профиль — гарнитура, иначе наушники.
            if self.hands_free || self.has(SVC_HANDSFREE) || self.has(SVC_HEADSET) {
                DeviceKind::Headset
            } else {
                DeviceKind::Headphones
            }
        } else {
            DeviceKind::Other
        }
    }

    /// Состояние подключения. Свойство «Подключено» Microsoft не
    /// документирует; если на какой-то сборке Windows его нет (`None`),
    /// устройство считается подключённым, пока присутствуют его узлы.
    pub fn connection(&self) -> ConnectionState {
        if self.connected == Some(false) {
            ConnectionState::Disconnected
        } else {
            ConnectionState::Connected
        }
    }

    /// Возможность чтения заряда.
    pub fn capability(&self) -> BatteryCapability {
        match (self.connection(), self.battery) {
            (ConnectionState::Connected, Some(_)) => BatteryCapability::Readable,
            (ConnectionState::Connected, None) => BatteryCapability::NotExposed,
            _ => BatteryCapability::NotChecked,
        }
    }

    /// Результат опроса. Значение заряда отключённого устройства не
    /// используется: Windows может хранить старое значение.
    pub fn outcome(&self) -> PollOutcome {
        match self.connection() {
            ConnectionState::Connected => PollOutcome::Sample(match self.battery {
                Some(p) => BatterySample::known(p, ChargeState::Unknown),
                None => BatterySample::unknown_level(ChargeState::Unknown),
            }),
            _ => PollOutcome::NotPresent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HFP_SVC: &str =
        "BTHENUM\\{0000111E-0000-1000-8000-00805F9B34FB}_LOCALMFG&0002\\7&2C3F1A8&0&A0B1C2D3E4F5_C00000000";

    #[test]
    fn address_from_classic_main_node() {
        assert_eq!(
            parse_address("BTHENUM\\DEV_a0b1c2d3e4f5\\7&1F2E3D&0&BLUETOOTHDEVICE_A0B1C2D3E4F5")
                .as_deref(),
            Some("A0B1C2D3E4F5")
        );
    }

    #[test]
    fn address_from_service_node_skips_guid_tail() {
        assert_eq!(parse_address(HFP_SVC).as_deref(), Some("A0B1C2D3E4F5"));
    }

    #[test]
    fn address_from_le_nodes() {
        assert_eq!(
            parse_address("BTHLE\\DEV_D1E2F3A4B5C6\\8&3A2B1C&0&D1E2F3A4B5C6").as_deref(),
            Some("D1E2F3A4B5C6")
        );
        assert_eq!(
            parse_address(
                "BTHLEDEVICE\\{00001812-0000-1000-8000-00805F9B34FB}_DEV_VID&02046D_PID&B023_REV&0011_D1E2F3A4B5C6\\9&1&0&0012"
            )
            .as_deref(),
            Some("D1E2F3A4B5C6")
        );
    }

    #[test]
    fn no_address_in_handsfree_node_or_zero() {
        assert_eq!(
            parse_address("BTHHFENUM\\BthHFPAudio\\8&2B3C4D5E&0&97"),
            None
        );
        assert_eq!(parse_address("BTHENUM\\DEV_000000000000\\x"), None);
    }

    #[test]
    fn service_uuid() {
        assert_eq!(parse_service(HFP_SVC), Some(SVC_HANDSFREE));
        assert_eq!(parse_service("BTHENUM\\DEV_A0B1C2D3E4F5\\x"), None);
        // Не SIG-база — не учитывается.
        assert_eq!(
            parse_service("BTHENUM\\{12345678-1234-1234-1234-123456789ABC}_X\\y"),
            None
        );
    }

    #[test]
    fn origins() {
        assert_eq!(origin(HFP_SVC), Some(NodeOrigin::Classic));
        assert_eq!(
            origin("BTHHFENUM\\BthHFPAudio\\1"),
            Some(NodeOrigin::HandsFree)
        );
        assert_eq!(origin("BTHLEDevice\\{x}\\1"), Some(NodeOrigin::Le));
        assert_eq!(origin("USB\\VID_1"), None);
        assert!(is_main_node("BTHLE\\Dev_D1E2F3A4B5C6\\1"));
        assert!(!is_main_node(HFP_SVC));
    }

    fn node(origin: NodeOrigin, main: bool) -> BtNode {
        BtNode {
            address: "A0B1C2D3E4F5".into(),
            origin,
            is_main: main,
            service: None,
            name: None,
            battery_raw: None,
            connected: None,
        }
    }

    #[test]
    fn classic_headset_battery_from_handsfree_node() {
        let mut main = node(NodeOrigin::Classic, true);
        main.name = Some("WH-1000XM4".into());
        main.connected = Some(true);
        let mut svc = node(NodeOrigin::Classic, false);
        svc.service = Some(SVC_HANDSFREE);
        let mut hf = node(NodeOrigin::HandsFree, false);
        hf.name = Some("WH-1000XM4 Hands-Free AG".into());
        hf.battery_raw = Some(70);
        let d = summarize("A0B1C2D3E4F5", &[main, svc, hf]);
        assert_eq!(d.name.as_deref(), Some("WH-1000XM4"));
        assert_eq!(d.battery.map(|p| p.get()), Some(70));
        assert_eq!(d.transport(), Transport::BluetoothClassic);
        assert!(d.is_relevant());
        assert_eq!(d.guess_kind(), DeviceKind::Headphones); // по имени «WH-»
        assert_eq!(d.capability(), BatteryCapability::Readable);
        assert!(
            matches!(d.outcome(), PollOutcome::Sample(s) if s.level.map(|p| p.get()) == Some(70))
        );
    }

    #[test]
    fn disconnected_device_ignores_cached_battery() {
        let mut main = node(NodeOrigin::Le, true);
        main.connected = Some(false);
        main.battery_raw = Some(55);
        let d = summarize("A0B1C2D3E4F5", &[main]);
        assert_eq!(d.connection(), ConnectionState::Disconnected);
        assert_eq!(d.outcome(), PollOutcome::NotPresent);
        assert_eq!(d.capability(), BatteryCapability::NotChecked);
    }

    #[test]
    fn connected_without_battery_is_not_exposed_and_unknown() {
        let mut main = node(NodeOrigin::Le, true);
        main.connected = Some(true);
        main.name = Some("MX Master 3".into());
        let mut svc = node(NodeOrigin::Le, false);
        svc.service = Some(SVC_HOGP);
        let d = summarize("A0B1C2D3E4F5", &[main, svc]);
        assert_eq!(d.capability(), BatteryCapability::NotExposed);
        assert_eq!(d.guess_kind(), DeviceKind::Mouse);
        assert_eq!(d.transport(), Transport::BluetoothLe);
        match d.outcome() {
            PollOutcome::Sample(s) => assert_eq!(s.level, None),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn out_of_range_battery_is_rejected() {
        let mut main = node(NodeOrigin::Le, true);
        main.connected = Some(true);
        main.battery_raw = Some(250);
        let d = summarize("A0B1C2D3E4F5", &[main]);
        assert_eq!(d.battery, None);
    }

    #[test]
    fn phone_is_not_relevant() {
        let mut main = node(NodeOrigin::Classic, true);
        main.name = Some("Galaxy S24".into());
        let mut svc = node(NodeOrigin::Classic, false);
        svc.service = Some(0x1105); // OBEX Object Push
        let d = summarize("A0B1C2D3E4F5", &[main, svc]);
        assert!(!d.is_relevant());
    }

    #[test]
    fn audio_kind_from_services() {
        let mut sink = node(NodeOrigin::Classic, false);
        sink.service = Some(SVC_AUDIO_SINK);
        let d = summarize("A", &[node(NodeOrigin::Classic, true), sink.clone()]);
        assert_eq!(d.guess_kind(), DeviceKind::Headphones);
        let hf = node(NodeOrigin::HandsFree, false);
        let d = summarize("A", &[node(NodeOrigin::Classic, true), sink, hf]);
        assert_eq!(d.guess_kind(), DeviceKind::Headset);
    }

    #[test]
    fn group_by_address() {
        let mut a = node(NodeOrigin::Classic, true);
        a.address = "AAAAAAAAAAAA".into();
        let mut b = node(NodeOrigin::Le, true);
        b.address = "BBBBBBBBBBBB".into();
        let mut b2 = node(NodeOrigin::Le, false);
        b2.address = "BBBBBBBBBBBB".into();
        b2.service = Some(SVC_BATTERY);
        let g = group(vec![b, a, b2]);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].address, "AAAAAAAAAAAA");
        assert_eq!(g[1].services, vec![SVC_BATTERY]);
    }
}
