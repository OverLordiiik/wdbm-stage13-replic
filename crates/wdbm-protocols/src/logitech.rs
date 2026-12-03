//! Logitech: Unifying, Bolt, LIGHTSPEED.
//!
//! Все три семейства используют протокол HID++ (устройства — HID++ 2.0).
//! Источники: опубликованные Logitech черновики спецификации HID++ 2.0
//! (функции 0x1000 Battery Status, 0x1001 Battery Voltage, 0x1004 Unified
//! Battery) и открытые реализации Solaar и libratbag.
//!
//! Статус — `Experimental`: обмен HID++ реализован ([`crate::hidpp`]) и
//! проверен на имитации приёмника, но не на реальном оборудовании, поэтому
//! не `Verified`. Таблица PID — по спискам устройств Solaar; неизвестные PID
//! Logitech попадают в `LogitechOther` (только диагностика).

use wdbm_core::device::{BatterySample, DeviceKind};

use crate::hidpp::{self, BatteryAccess, SlotState};
use crate::{
    HidInterfaceInfo, HidTransport, Identification, ProtocolError, ProtocolFamily, SupportLevel,
    VendorAccess, VendorAdapter, VendorDevice, VendorStatus,
};

pub const VID_LOGITECH: u16 = 0x046d;

/// HID++ использует vendor-defined Usage Page 0xFF00 на отдельном интерфейсе
/// приёмника; именно его будет открывать адаптер (не интерфейсы мыши и
/// клавиатуры, которые Windows держит эксклюзивно).
pub const HIDPP_USAGE_PAGE: u16 = 0xff00;

const UNIFYING_PIDS: &[u16] = &[0xc52b, 0xc532];
const BOLT_PIDS: &[u16] = &[0xc548];
const LIGHTSPEED_PIDS: &[u16] = &[0xc539, 0xc53a, 0xc53f, 0xc545, 0xc547, 0xc54d];

/// Официальное ПО Logitech, работающее с теми же интерфейсами HID++.
/// HID++ допускает совместный доступ, но опрос нужно делать реже и
/// корректно обрабатывать «чужие» ответы.
const VENDOR_SOFTWARE: &[&str] = &["lghub.exe", "lghub_agent.exe", "logioptionsplus_agent.exe"];

pub fn identify(info: &HidInterfaceInfo) -> Option<Identification> {
    if info.vendor_id != VID_LOGITECH {
        return None;
    }
    let pid = info.product_id;
    let (family, support, note) = if UNIFYING_PIDS.contains(&pid) {
        (
            ProtocolFamily::LogitechUnifying,
            SupportLevel::Experimental,
            "HID++ receiver; battery via HID++ 2.0 (experimental, not hardware-verified)",
        )
    } else if BOLT_PIDS.contains(&pid) {
        (
            ProtocolFamily::LogitechBolt,
            SupportLevel::Experimental,
            "HID++ receiver; battery via HID++ 2.0 (experimental, not hardware-verified)",
        )
    } else if LIGHTSPEED_PIDS.contains(&pid) {
        (
            ProtocolFamily::LogitechLightspeed,
            SupportLevel::Experimental,
            "HID++ receiver; battery via HID++ 2.0 (experimental, not hardware-verified)",
        )
    } else {
        (
            ProtocolFamily::LogitechOther,
            SupportLevel::DiagnosticOnly,
            "Logitech device not in known receiver list",
        )
    };
    Some(Identification {
        family,
        support,
        note,
        vendor_software: VENDOR_SOFTWARE,
    })
}

/// Адаптер HID++ 2.0 для приёмников Unifying, Bolt и LIGHTSPEED.
pub struct HidppAdapter;

fn to_vendor(d: hidpp::SlotDevice) -> VendorDevice {
    let (name, kind, status) = match d.state {
        SlotState::Online { name, kind, access } => {
            let status = match access {
                BatteryAccess::Unified(_) | BatteryAccess::Status(_) => {
                    VendorStatus::Readable(VendorAccess::Hidpp(access))
                }
                BatteryAccess::VoltageOnly => VendorStatus::NotReadable {
                    reason_key: "reason.voltage_only",
                },
                BatteryAccess::None => VendorStatus::NotReadable {
                    reason_key: "reason.no_battery_feature",
                },
            };
            (name, kind, status)
        }
        SlotState::Offline => (None, DeviceKind::Other, VendorStatus::Offline),
        SlotState::Hidpp10 => (
            None,
            DeviceKind::Other,
            VendorStatus::NotReadable {
                reason_key: "reason.hidpp10",
            },
        ),
    };
    VendorDevice {
        slot: d.slot,
        name,
        kind,
        status,
    }
}

impl VendorAdapter for HidppAdapter {
    fn handles(&self, family: ProtocolFamily) -> bool {
        matches!(
            family,
            ProtocolFamily::LogitechUnifying
                | ProtocolFamily::LogitechBolt
                | ProtocolFamily::LogitechLightspeed
        )
    }

    fn collections(&self) -> &'static [(u16, u16)] {
        &[
            (HIDPP_USAGE_PAGE, hidpp::USAGE_SHORT),
            (HIDPP_USAGE_PAGE, hidpp::USAGE_LONG),
        ]
    }

    fn list_devices(
        &self,
        transport: &mut dyn HidTransport,
    ) -> Result<Vec<VendorDevice>, ProtocolError> {
        Ok(hidpp::list_slots(transport)?
            .into_iter()
            .map(to_vendor)
            .collect())
    }

    fn read_battery(
        &self,
        transport: &mut dyn HidTransport,
        device: &VendorDevice,
    ) -> Result<BatterySample, ProtocolError> {
        match device.status {
            VendorStatus::Readable(VendorAccess::Hidpp(access)) => {
                hidpp::read_battery(transport, device.slot, access)
            }
            // Устройство было недоступно при перечислении. Если оно снова на
            // связи, способ чтения заряда нужно узнать заново — это сделает
            // следующий поиск (источник запрашивает его по этой ошибке).
            VendorStatus::Offline => match hidpp::ping(transport, device.slot)? {
                hidpp::Ping::Online { .. } => Err(ProtocolError::FeatureNotSupported),
                _ => Err(ProtocolError::DeviceOffline),
            },
            VendorStatus::NotReadable { .. } => Err(ProtocolError::FeatureNotSupported),
        }
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    use crate::hidpp::sim::*;

    fn empty() -> SimSlot {
        SimSlot::Empty
    }

    #[test]
    fn adapter_maps_slots_to_vendor_devices() {
        let mut r = SimReceiver::new([
            mx_master(),
            SimSlot::Offline,
            SimSlot::Hidpp10,
            empty(),
            empty(),
            empty(),
        ]);
        let a = HidppAdapter;
        let list = a.list_devices(&mut r).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].name.as_deref(), Some("MX Master 3S Wireless Mouse"));
        assert_eq!(list[0].kind, DeviceKind::Mouse);
        assert!(matches!(list[0].status, VendorStatus::Readable(_)));
        assert_eq!(list[1].status, VendorStatus::Offline);
        assert_eq!(
            list[2].status,
            VendorStatus::NotReadable {
                reason_key: "reason.hidpp10"
            }
        );
        let s = a.read_battery(&mut r, &list[0]).unwrap();
        assert_eq!(s.level.map(|p| p.get()), Some(85));
        assert_eq!(
            a.read_battery(&mut r, &list[1]),
            Err(ProtocolError::DeviceOffline)
        );
    }

    #[test]
    fn offline_device_coming_online_asks_for_rediscovery() {
        let mut r = SimReceiver::new([mx_master(), empty(), empty(), empty(), empty(), empty()]);
        let dev = VendorDevice {
            slot: 1,
            name: None,
            kind: DeviceKind::Other,
            status: VendorStatus::Offline,
        };
        assert_eq!(
            HidppAdapter.read_battery(&mut r, &dev),
            Err(ProtocolError::FeatureNotSupported)
        );
    }
}
