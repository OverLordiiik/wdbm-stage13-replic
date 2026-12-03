//! Источник Bluetooth (классический и LE) на свойствах диспетчера устройств.
//!
//! Программа не подключается к устройствам и не открывает GATT-сессий:
//! она читает значения, которые Windows уже получила сама (то же, что
//! показывают «Параметры → Bluetooth и устройства»). Поэтому источник не
//! мешает работе устройства, драйверов и программ производителей и не
//! требует прав администратора.
//!
//! Перечисление: узлы перечислителей `BTHENUM`, `BTHLE`, `BTHLEDEVICE`,
//! `BTHHFENUM` (SetupAPI), свойства узлов — `CM_Get_DevNode_PropertyW`.
//! Узлы группируются по адресу Bluetooth в [`wdbm_protocols::bluetooth`].

use std::collections::HashMap;

use wdbm_core::battery::PollOutcome;
use wdbm_core::device::{DeviceCategory, DeviceId, DeviceInfo};
use wdbm_core::log_debug;
use wdbm_core::source::{DeviceSource, DiscoveredDevice, SourceError};
use wdbm_protocols::bluetooth::{
    group, is_main_node, origin, parse_address, parse_service, summarize, BtDevice, BtNode,
    ENUMERATORS,
};

use windows_sys::Win32::Devices::Properties::DEVPROPKEY;

use super::cm;

const SOURCE_NAME: &str = "bluetooth";

/// Уровень заряда, проценты (байт). Заполняется Windows.
const KEY_BATTERY: DEVPROPKEY = cm::prop_key(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5, 2);
/// Устройство подключено (логическое).
const KEY_CONNECTED: DEVPROPKEY = cm::prop_key(0x83da6326_97a6_4088_9453_a1923f573b29, 15);
/// DEVPKEY_Device_FriendlyName.
const KEY_FRIENDLY_NAME: DEVPROPKEY = cm::prop_key(0xa45c254e_df1c_4efd_8020_67d146a850e0, 14);
/// DEVPKEY_Device_DeviceDesc.
const KEY_DEVICE_DESC: DEVPROPKEY = cm::prop_key(0xa45c254e_df1c_4efd_8020_67d146a850e0, 2);

/// Адрес узла: из его ID или из ID ближайшего родителя (у узла Hands-Free
/// адреса в ID нет, он есть у родительского узла службы).
fn node_address(devinst: u32, instance_id: &str) -> Option<String> {
    if let Some(a) = parse_address(instance_id) {
        return Some(a);
    }
    let mut node = devinst;
    for _ in 0..3 {
        node = cm::parent(node)?;
        let id = cm::device_id(node)?;
        origin(&id)?; // ушли выше Bluetooth-узлов — адреса нет
        if let Some(a) = parse_address(&id) {
            return Some(a);
        }
    }
    None
}

/// Читает сведения об узле. `None` — узел не относится к Bluetooth-устройству.
fn read_node(devinst: u32, instance_id: &str) -> Option<BtNode> {
    let node_origin = origin(instance_id)?;
    let address = node_address(devinst, instance_id)?;
    Some(BtNode {
        address,
        origin: node_origin,
        is_main: is_main_node(instance_id),
        service: parse_service(instance_id),
        name: cm::property_string(devinst, &KEY_FRIENDLY_NAME)
            .or_else(|| cm::property_string(devinst, &KEY_DEVICE_DESC)),
        battery_raw: cm::property_u8(devinst, &KEY_BATTERY),
        connected: cm::property_bool(devinst, &KEY_CONNECTED),
    })
}

/// Перечисляет узлы всех Bluetooth-перечислителей вместе с ID экземпляров.
///
/// Перечислитель, которого нет в системе, — не сбой. Ошибка возвращается,
/// только если не удалось прочитать ни один перечислитель: тогда состояние
/// уже известных устройств не меняется (сбой перечисления — не повод
/// объявлять устройства отключёнными).
fn enumerate() -> Result<Vec<(String, BtNode)>, String> {
    let mut out = Vec::new();
    let mut failures = Vec::new();
    for enumerator in ENUMERATORS {
        match cm::devnodes_of_enumerator(enumerator) {
            Ok(nodes) => {
                for devinst in nodes {
                    let Some(id) = cm::device_id(devinst) else {
                        continue;
                    };
                    if let Some(node) = read_node(devinst, &id) {
                        out.push((id, node));
                    }
                }
            }
            Err(code) => failures.push(format!("{enumerator}: код ошибки {code}")),
        }
    }
    if failures.len() == ENUMERATORS.len() {
        return Err(failures.join("; "));
    }
    if !failures.is_empty() {
        log_debug!(
            "bluetooth: часть перечислителей недоступна: {}",
            failures.join("; ")
        );
    }
    Ok(out)
}

/// Источник Bluetooth.
#[derive(Default)]
pub struct BluetoothSource {
    /// ID экземпляров узлов каждого устройства (для опроса без полного
    /// перечисления).
    nodes: HashMap<DeviceId, Vec<String>>,
}

impl BluetoothSource {
    pub fn new() -> Self {
        Self::default()
    }
}

fn discovered(dev: &BtDevice) -> DiscoveredDevice {
    let transport = dev.transport();
    DiscoveredDevice {
        info: DeviceInfo {
            id: DeviceId::from_system_key(transport, &dev.address),
            transport,
            kind: dev.guess_kind(),
            system_name: dev.name.clone().unwrap_or_else(|| "Bluetooth".to_string()),
            manufacturer: None,
            vendor_id: None,
            product_id: None,
        },
        connection: dev.connection(),
        capability: dev.capability(),
    }
}

impl DeviceSource for BluetoothSource {
    fn name(&self) -> &'static str {
        SOURCE_NAME
    }

    fn category(&self) -> DeviceCategory {
        DeviceCategory::Bluetooth
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredDevice>, SourceError> {
        let nodes = enumerate().map_err(|message| SourceError {
            source_name: SOURCE_NAME,
            message,
        })?;

        let mut ids_by_address: HashMap<String, Vec<String>> = HashMap::new();
        for (id, node) in &nodes {
            ids_by_address
                .entry(node.address.clone())
                .or_default()
                .push(id.clone());
        }

        let mut map = HashMap::new();
        let mut found = Vec::new();
        for dev in group(nodes.into_iter().map(|(_, n)| n).collect()) {
            if !dev.is_relevant() {
                continue;
            }
            let d = discovered(&dev);
            if let Some(ids) = ids_by_address.remove(&dev.address) {
                map.insert(d.info.id.clone(), ids);
            }
            found.push(d);
        }
        self.nodes = map;
        Ok(found)
    }

    fn poll(&mut self, id: &DeviceId) -> PollOutcome {
        let Some(ids) = self.nodes.get(id) else {
            return PollOutcome::NotPresent;
        };
        let nodes: Vec<BtNode> = ids
            .iter()
            .filter_map(|instance_id| {
                let devinst = cm::locate(instance_id)?;
                read_node(devinst, instance_id)
            })
            .collect();
        let Some(first) = nodes.first() else {
            // Устройство удалено (сопряжение отменено).
            return PollOutcome::NotPresent;
        };
        summarize(&first.address, &nodes).outcome()
    }
}
