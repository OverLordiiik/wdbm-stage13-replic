//! Применение результатов поиска устройств к состоянию программы.
//!
//! Чистая логика без Windows API и Slint — проверяется обычными тестами.
//!
//! Правила:
//! - устройства отключённых в настройках категорий не показываются и не
//!   опрашиваются;
//! - при выключенном автоматическом обнаружении принимаются только
//!   устройства, уже сохранённые в списке;
//! - устройство с читаемым зарядом сохраняется в настройках (вместе с
//!   последним достоверным показанием), чтобы пережить перезапуск;
//! - неподдерживаемые устройства (например, приёмник с закрытым протоколом)
//!   и устройства, для которых Windows не сообщает заряд, показываются,
//!   пока подключены, но в настройки не записываются;
//! - сопряжённое, но отключённое Bluetooth-устройство показывается, только
//!   если оно уже есть в списке (иначе список заполнили бы все когда-либо
//!   сопряжённые телефоны и наушники);
//! - если источник отработал успешно, а сохранённого устройства в его
//!   выдаче нет — устройство «отключено» (последнее показание остаётся,
//!   помеченное как устаревшее); несохранённое — убирается из списка.
//! - если источник завершился ошибкой, состояние его устройств не меняется
//!   (сбой перечисления — не повод объявлять устройства отключёнными).

use std::collections::{HashMap, HashSet};

use wdbm_core::battery::{BatteryMonitor, Change, PollOutcome};
use wdbm_core::device::{ConnectionState, DeviceCategory, DeviceId, DeviceInfo, Transport};
use wdbm_core::settings::{AppSettings, SavedDevice, StoredReading};
use wdbm_core::source::{BatteryCapability, DiscoveredDevice, SourceError};
use wdbm_core::time::Timestamp;

/// Результат одного прохода по всем источникам (передаётся из фонового
/// потока в поток интерфейса).
#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    pub devices: Vec<DiscoveredDevice>,
    pub outcomes: Vec<(DeviceId, PollOutcome)>,
    /// В этом проходе выполнялся поиск устройств (а не только опрос).
    pub discovered: bool,
    /// Способы подключения, источники которых отработали без ошибки.
    /// Пусто, если поиска не было.
    pub covered: Vec<Transport>,
    pub errors: Vec<SourceError>,
    pub at: Timestamp,
}

/// Способы подключения, которые видит источник данной категории.
///
/// Источник USB HID перечисляет все HID-интерфейсы, поэтому видит и
/// обычные USB-устройства, и приёмники 2.4 ГГц.
pub fn covered_transports(category: DeviceCategory) -> &'static [Transport] {
    match category {
        DeviceCategory::Bluetooth => &[Transport::BluetoothClassic, Transport::BluetoothLe],
        DeviceCategory::UsbHid => &[Transport::UsbHid, Transport::Receiver24],
        DeviceCategory::Receiver24 => &[Transport::Receiver24],
    }
}

/// Итог применения результата.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanSummary {
    /// Настройки изменились и их нужно сохранить.
    pub settings_changed: bool,
    /// Сколько найденных устройств принято (с учётом фильтров).
    pub accepted: usize,
}

fn category_enabled(settings: &AppSettings, transport: Transport) -> bool {
    let c = &settings.monitoring.categories;
    match transport.category() {
        DeviceCategory::Bluetooth => c.bluetooth,
        DeviceCategory::UsbHid => c.usb_hid,
        DeviceCategory::Receiver24 => c.receivers,
    }
}

/// Применяет результат поиска к монитору, настройкам и таблице возможностей.
pub fn apply_scan(
    monitor: &mut BatteryMonitor,
    settings: &mut AppSettings,
    capabilities: &mut HashMap<DeviceId, BatteryCapability>,
    result: ScanResult,
) -> ScanSummary {
    let mut summary = ScanSummary::default();
    let auto = settings.general.auto_discovery;

    // 1. Найденные устройства.
    let mut accepted: HashSet<DeviceId> = HashSet::new();
    for dev in result.devices {
        let id = dev.info.id.clone();
        if !category_enabled(settings, dev.info.transport) {
            continue;
        }
        let saved = settings.find_device(&id).is_some();
        if !auto && !saved {
            continue;
        }
        if !saved && dev.connection != ConnectionState::Connected {
            continue;
        }

        if dev.capability == BatteryCapability::Readable {
            if let Some(s) = settings.find_device_mut(&id) {
                // Обновляем системные сведения (имя могло измениться после
                // обновления драйвера); пользовательское имя не трогаем.
                if s.system_name != dev.info.system_name
                    || s.manufacturer != dev.info.manufacturer
                    || s.vendor_id != dev.info.vendor_id
                    || s.product_id != dev.info.product_id
                {
                    s.system_name = dev.info.system_name.clone();
                    s.manufacturer = dev.info.manufacturer.clone();
                    s.vendor_id = dev.info.vendor_id;
                    s.product_id = dev.info.product_id;
                    summary.settings_changed = true;
                }
            } else {
                settings.devices.push(SavedDevice {
                    id: id.clone(),
                    transport: dev.info.transport,
                    kind: dev.info.kind,
                    system_name: dev.info.system_name.clone(),
                    custom_name: None,
                    manufacturer: dev.info.manufacturer.clone(),
                    vendor_id: dev.info.vendor_id,
                    product_id: dev.info.product_id,
                    manual: false,
                    notifications_enabled: true,
                    priority_rank: None,
                    last_reading: None,
                    last_alert_percent: None,
                });
                summary.settings_changed = true;
            }
        }

        monitor.upsert_device(dev.info);
        capabilities.insert(id.clone(), dev.capability);
        accepted.insert(id);
    }
    summary.accepted = accepted.len();

    // 2. Результаты опроса: устройства, принятые в этом проходе, и уже
    //    известные монитору (проход без поиска опрашивает их по расписанию).
    for (id, outcome) in result.outcomes {
        let known = monitor
            .get(&id)
            .is_some_and(|s| category_enabled(settings, s.info.transport));
        if !accepted.contains(&id) && !known {
            continue;
        }
        if let Change::Accepted(reading) = monitor.apply(&id, outcome, result.at) {
            if let Some(s) = settings.find_device_mut(&id) {
                let stored = StoredReading::from_valid(reading);
                let differs = s
                    .last_reading
                    .map(|r| r.percent != stored.percent || r.charge != stored.charge)
                    .unwrap_or(true);
                // Время меняется при каждом опросе; файл переписываем только
                // при изменении уровня или состояния зарядки.
                s.last_reading = Some(stored);
                if differs {
                    summary.settings_changed = true;
                }
            }
        }
    }

    // 3. Устройства, которых нет в выдаче успешно отработавших источников.
    let missing: Vec<(DeviceId, bool)> = monitor
        .devices()
        .filter(|s| result.covered.contains(&s.info.transport))
        .filter(|s| !accepted.contains(&s.info.id))
        .map(|s| {
            (
                s.info.id.clone(),
                settings.find_device(&s.info.id).is_some(),
            )
        })
        .collect();
    for (id, saved) in missing {
        if saved {
            monitor.apply(&id, PollOutcome::NotPresent, result.at);
        } else {
            monitor.remove_device(&id);
            capabilities.remove(&id);
        }
    }

    summary
}

/// Приводит монитор в соответствие с включёнными категориями:
/// - устройства отключённых категорий убираются из монитора (настройки и
///   сохранённые показания не трогаются — при включении всё вернётся);
/// - сохранённые устройства включённых категорий, которых нет в мониторе,
///   добавляются с последним достоверным показанием (помечено устаревшим).
///
/// Вызывается при запуске и при изменении категорий в окне настроек.
/// Возвращает `true`, если состав монитора изменился.
pub fn sync_categories(
    monitor: &mut BatteryMonitor,
    settings: &AppSettings,
    capabilities: &mut HashMap<DeviceId, BatteryCapability>,
) -> bool {
    let mut changed = false;
    let hidden: Vec<DeviceId> = monitor
        .devices()
        .filter(|s| !category_enabled(settings, s.info.transport))
        .map(|s| s.info.id.clone())
        .collect();
    for id in hidden {
        monitor.remove_device(&id);
        capabilities.remove(&id);
        changed = true;
    }
    for d in &settings.devices {
        if !category_enabled(settings, d.transport) || monitor.get(&d.id).is_some() {
            continue;
        }
        monitor.upsert_device(DeviceInfo {
            id: d.id.clone(),
            transport: d.transport,
            kind: d.kind,
            system_name: d.system_name.clone(),
            manufacturer: d.manufacturer.clone(),
            vendor_id: d.vendor_id,
            product_id: d.product_id,
        });
        if let Some(reading) = d.last_reading.and_then(|r| r.to_valid()) {
            monitor.restore_last_valid(&d.id, reading);
        }
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use wdbm_core::battery::MonitorConfig;
    use wdbm_core::device::{
        BatterySample, ChargeState, DeviceInfo, DeviceKind, DisplayState, Percent,
    };

    fn info(transport: Transport, key: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::from_system_key(transport, key),
            transport,
            kind: DeviceKind::Mouse,
            system_name: name.into(),
            manufacturer: None,
            vendor_id: Some(0x1234),
            product_id: Some(0x5678),
        }
    }

    fn found(i: &DeviceInfo, cap: BatteryCapability) -> DiscoveredDevice {
        DiscoveredDevice {
            info: i.clone(),
            connection: ConnectionState::Connected,
            capability: cap,
        }
    }

    fn sample(p: u8) -> PollOutcome {
        PollOutcome::Sample(BatterySample::known(
            Percent::try_from(p).unwrap(),
            ChargeState::Unknown,
        ))
    }

    fn unsupported() -> BatteryCapability {
        BatteryCapability::Unsupported {
            reason_key: "reason.no_documentation",
            detail: "test".into(),
        }
    }

    fn hid_scan(
        devices: Vec<DiscoveredDevice>,
        outcomes: Vec<(DeviceId, PollOutcome)>,
        t: u64,
    ) -> ScanResult {
        ScanResult {
            devices,
            outcomes,
            discovered: true,
            covered: covered_transports(DeviceCategory::UsbHid).to_vec(),
            errors: vec![],
            at: Timestamp(t),
        }
    }

    struct Fixture {
        monitor: BatteryMonitor,
        settings: AppSettings,
        caps: HashMap<DeviceId, BatteryCapability>,
    }

    impl Fixture {
        fn new() -> Self {
            Fixture {
                monitor: BatteryMonitor::new(MonitorConfig::default()),
                settings: AppSettings::default(),
                caps: HashMap::new(),
            }
        }
        fn apply(&mut self, r: ScanResult) -> ScanSummary {
            apply_scan(&mut self.monitor, &mut self.settings, &mut self.caps, r)
        }
    }

    #[test]
    fn readable_device_is_saved_with_reading() {
        let mut f = Fixture::new();
        let mouse = info(Transport::UsbHid, "usb\\a", "Mouse");
        let s = f.apply(hid_scan(
            vec![found(&mouse, BatteryCapability::Readable)],
            vec![(mouse.id.clone(), sample(80))],
            1000,
        ));
        assert!(s.settings_changed);
        assert_eq!(s.accepted, 1);
        let saved = f.settings.find_device(&mouse.id).unwrap();
        assert_eq!(saved.last_reading.unwrap().percent, 80);
        assert_eq!(
            f.monitor
                .get(&mouse.id)
                .unwrap()
                .displayed_level()
                .map(|p| p.get()),
            Some(80)
        );
    }

    #[test]
    fn same_reading_does_not_rewrite_settings() {
        let mut f = Fixture::new();
        let mouse = info(Transport::UsbHid, "usb\\a", "Mouse");
        let scan = |t| {
            hid_scan(
                vec![found(&mouse, BatteryCapability::Readable)],
                vec![(mouse.id.clone(), sample(80))],
                t,
            )
        };
        assert!(f.apply(scan(1000)).settings_changed);
        assert!(!f.apply(scan(1030)).settings_changed);
    }

    #[test]
    fn unsupported_device_is_shown_but_not_saved_and_never_gets_level() {
        let mut f = Fixture::new();
        let rx = info(Transport::Receiver24, "usb\\rx", "Receiver");
        let s = f.apply(hid_scan(
            vec![found(&rx, unsupported())],
            vec![(
                rx.id.clone(),
                PollOutcome::Sample(BatterySample::unknown_level(ChargeState::Unknown)),
            )],
            1000,
        ));
        assert!(!s.settings_changed);
        assert!(f.settings.devices.is_empty());
        let st = f.monitor.get(&rx.id).unwrap();
        assert_eq!(st.displayed_level(), None);
        assert_eq!(st.display_state(), DisplayState::UnknownLevel);
        assert!(matches!(
            f.caps.get(&rx.id),
            Some(BatteryCapability::Unsupported { .. })
        ));
    }

    #[test]
    fn unplugged_saved_device_becomes_disconnected_and_keeps_reading() {
        let mut f = Fixture::new();
        let mouse = info(Transport::UsbHid, "usb\\a", "Mouse");
        f.apply(hid_scan(
            vec![found(&mouse, BatteryCapability::Readable)],
            vec![(mouse.id.clone(), sample(55))],
            1000,
        ));
        f.apply(hid_scan(vec![], vec![], 1030));
        let st = f.monitor.get(&mouse.id).unwrap();
        assert_eq!(st.connection(), ConnectionState::Disconnected);
        assert_eq!(st.last_valid().map(|r| r.level.get()), Some(55));
        assert!(f.settings.find_device(&mouse.id).is_some());
    }

    #[test]
    fn unplugged_unsupported_device_disappears() {
        let mut f = Fixture::new();
        let rx = info(Transport::Receiver24, "usb\\rx", "Receiver");
        f.apply(hid_scan(vec![found(&rx, unsupported())], vec![], 1000));
        assert!(f.monitor.get(&rx.id).is_some());
        f.apply(hid_scan(vec![], vec![], 1030));
        assert!(f.monitor.get(&rx.id).is_none());
        assert!(!f.caps.contains_key(&rx.id));
    }

    #[test]
    fn failed_source_does_not_mark_devices_disconnected() {
        let mut f = Fixture::new();
        let mouse = info(Transport::UsbHid, "usb\\a", "Mouse");
        f.apply(hid_scan(
            vec![found(&mouse, BatteryCapability::Readable)],
            vec![(mouse.id.clone(), sample(55))],
            1000,
        ));
        f.apply(ScanResult {
            discovered: true,
            errors: vec![SourceError {
                source_name: "hid",
                message: "boom".into(),
            }],
            at: Timestamp(1030),
            ..ScanResult::default()
        });
        assert_eq!(
            f.monitor.get(&mouse.id).unwrap().connection(),
            ConnectionState::Connected
        );
    }

    #[test]
    fn disabled_category_is_ignored() {
        let mut f = Fixture::new();
        f.settings.monitoring.categories.receivers = false;
        let rx = info(Transport::Receiver24, "usb\\rx", "Receiver");
        let mouse = info(Transport::UsbHid, "usb\\a", "Mouse");
        let s = f.apply(hid_scan(
            vec![
                found(&rx, unsupported()),
                found(&mouse, BatteryCapability::Readable),
            ],
            vec![],
            1000,
        ));
        assert_eq!(s.accepted, 1);
        assert!(f.monitor.get(&rx.id).is_none());
        assert!(f.monitor.get(&mouse.id).is_some());
    }

    #[test]
    fn without_auto_discovery_only_saved_devices_are_accepted() {
        let mut f = Fixture::new();
        f.settings.general.auto_discovery = false;
        let known = info(Transport::UsbHid, "usb\\known", "Known");
        let new = info(Transport::UsbHid, "usb\\new", "New");
        f.settings.devices.push(SavedDevice {
            id: known.id.clone(),
            transport: known.transport,
            kind: known.kind,
            system_name: "Known".into(),
            custom_name: Some("Моя мышь".into()),
            manufacturer: None,
            vendor_id: known.vendor_id,
            product_id: known.product_id,
            manual: false,
            notifications_enabled: true,
            priority_rank: None,
            last_reading: None,
            last_alert_percent: None,
        });
        f.monitor.upsert_device(known.clone());
        let s = f.apply(hid_scan(
            vec![
                found(&known, BatteryCapability::Readable),
                found(&new, BatteryCapability::Readable),
            ],
            vec![(known.id.clone(), sample(40)), (new.id.clone(), sample(90))],
            1000,
        ));
        assert_eq!(s.accepted, 1);
        assert!(f.monitor.get(&new.id).is_none());
        assert!(f.settings.find_device(&new.id).is_none());
        // Пользовательское имя сохранено.
        assert_eq!(
            f.settings.find_device(&known.id).unwrap().display_name(),
            "Моя мышь"
        );
    }

    #[test]
    fn bluetooth_devices_untouched_by_hid_scan() {
        let mut f = Fixture::new();
        let bt = info(Transport::BluetoothLe, "bt", "Headphones");
        f.monitor.upsert_device(bt.clone());
        f.apply(hid_scan(vec![], vec![], 1000));
        // Источник HID не отвечает за Bluetooth: устройство остаётся как было.
        assert!(f.monitor.get(&bt.id).is_some());
        assert_eq!(f.monitor.get(&bt.id).unwrap().last_attempt(), None);
    }

    fn bt_scan(
        devices: Vec<DiscoveredDevice>,
        outcomes: Vec<(DeviceId, PollOutcome)>,
        t: u64,
    ) -> ScanResult {
        ScanResult {
            devices,
            outcomes,
            discovered: true,
            covered: covered_transports(DeviceCategory::Bluetooth).to_vec(),
            errors: vec![],
            at: Timestamp(t),
        }
    }

    #[test]
    fn paired_but_disconnected_unknown_device_is_hidden() {
        let mut f = Fixture::new();
        let phones = info(
            Transport::BluetoothClassic,
            "AABBCCDDEEFF",
            "Old headphones",
        );
        let mut d = found(&phones, BatteryCapability::NotChecked);
        d.connection = ConnectionState::Disconnected;
        let s = f.apply(bt_scan(
            vec![d],
            vec![(phones.id.clone(), PollOutcome::NotPresent)],
            1000,
        ));
        assert_eq!(s.accepted, 0);
        assert!(f.monitor.get(&phones.id).is_none());
    }

    #[test]
    fn bluetooth_headphones_lifecycle() {
        let mut f = Fixture::new();
        let phones = info(Transport::BluetoothLe, "112233445566", "Buds");
        // Подключены, заряд читается — сохраняются.
        f.apply(bt_scan(
            vec![found(&phones, BatteryCapability::Readable)],
            vec![(phones.id.clone(), sample(64))],
            1000,
        ));
        assert!(f.settings.find_device(&phones.id).is_some());
        // Отключены, но сопряжены: узел есть, состояние «отключено».
        let mut d = found(&phones, BatteryCapability::NotChecked);
        d.connection = ConnectionState::Disconnected;
        f.apply(bt_scan(
            vec![d],
            vec![(phones.id.clone(), PollOutcome::NotPresent)],
            1030,
        ));
        let st = f.monitor.get(&phones.id).unwrap();
        assert_eq!(st.connection(), ConnectionState::Disconnected);
        assert_eq!(st.last_valid().map(|r| r.level.get()), Some(64));
    }

    #[test]
    fn connected_device_without_battery_is_shown_not_saved() {
        let mut f = Fixture::new();
        let mouse = info(Transport::BluetoothLe, "665544332211", "BT mouse");
        f.apply(bt_scan(
            vec![found(&mouse, BatteryCapability::NotExposed)],
            vec![(
                mouse.id.clone(),
                PollOutcome::Sample(BatterySample::unknown_level(ChargeState::Unknown)),
            )],
            1000,
        ));
        assert!(f.settings.devices.is_empty());
        assert_eq!(f.monitor.get(&mouse.id).unwrap().displayed_level(), None);
        assert_eq!(f.caps.get(&mouse.id), Some(&BatteryCapability::NotExposed));
    }

    #[test]
    fn poll_only_pass_updates_known_devices_without_removing_others() {
        let mut f = Fixture::new();
        let a = info(Transport::UsbHid, "usb\\a", "A");
        let rx = info(Transport::Receiver24, "usb\\rx", "Receiver");
        f.apply(hid_scan(
            vec![
                found(&a, BatteryCapability::Readable),
                found(&rx, unsupported()),
            ],
            vec![(a.id.clone(), sample(80))],
            1000,
        ));
        // Проход без поиска: только опрос «a».
        f.apply(ScanResult {
            outcomes: vec![(a.id.clone(), sample(78))],
            at: Timestamp(1030),
            ..ScanResult::default()
        });
        assert_eq!(
            f.monitor
                .get(&a.id)
                .unwrap()
                .displayed_level()
                .map(|p| p.get()),
            Some(78)
        );
        // Приёмник не опрашивался, но и не пропал.
        assert!(f.monitor.get(&rx.id).is_some());
    }

    #[test]
    fn poll_for_removed_device_is_ignored() {
        let mut f = Fixture::new();
        let a = info(Transport::UsbHid, "usb\\a", "A");
        f.apply(ScanResult {
            outcomes: vec![(a.id.clone(), sample(50))],
            at: Timestamp(1000),
            ..ScanResult::default()
        });
        assert!(f.monitor.get(&a.id).is_none());
    }

    #[test]
    fn category_switch_hides_and_restores_devices() {
        let mut f = Fixture::new();
        let mouse = info(Transport::UsbHid, "usb\\a", "Mouse");
        let rx = info(Transport::Receiver24, "rx\\b", "MX Master");
        f.apply(ScanResult {
            devices: vec![
                found(&mouse, BatteryCapability::Readable),
                found(&rx, BatteryCapability::Readable),
            ],
            outcomes: vec![(mouse.id.clone(), sample(80)), (rx.id.clone(), sample(40))],
            discovered: true,
            covered: covered_transports(DeviceCategory::UsbHid).to_vec(),
            errors: vec![],
            at: Timestamp(1000),
        });
        assert_eq!(f.monitor.len(), 2);

        f.settings.monitoring.categories.receivers = false;
        assert!(sync_categories(&mut f.monitor, &f.settings, &mut f.caps));
        assert!(f.monitor.get(&rx.id).is_none(), "категория отключена");
        assert!(!f.caps.contains_key(&rx.id));
        assert!(
            f.settings.find_device(&rx.id).is_some(),
            "привязка сохранена"
        );
        assert!(!sync_categories(&mut f.monitor, &f.settings, &mut f.caps));

        f.settings.monitoring.categories.receivers = true;
        assert!(sync_categories(&mut f.monitor, &f.settings, &mut f.caps));
        let state = f.monitor.get(&rx.id).expect("устройство вернулось");
        assert_eq!(state.displayed_level().map(|p| p.get()), Some(40));
        assert!(state.is_stale(), "до нового опроса — последнее показание");
    }

    #[test]
    fn startup_skips_disabled_categories() {
        let mut settings = AppSettings::default();
        let bt = info(Transport::BluetoothLe, "bt", "Headphones");
        settings.devices.push(SavedDevice {
            id: bt.id.clone(),
            transport: bt.transport,
            kind: bt.kind,
            system_name: bt.system_name.clone(),
            custom_name: None,
            manufacturer: None,
            vendor_id: None,
            product_id: None,
            manual: false,
            notifications_enabled: true,
            priority_rank: None,
            last_reading: None,
            last_alert_percent: None,
        });
        settings.monitoring.categories.bluetooth = false;
        let mut monitor = BatteryMonitor::new(MonitorConfig::default());
        let mut caps = HashMap::new();
        assert!(!sync_categories(&mut monitor, &settings, &mut caps));
        assert!(monitor.is_empty());
        settings.monitoring.categories.bluetooth = true;
        assert!(sync_categories(&mut monitor, &settings, &mut caps));
        assert_eq!(monitor.len(), 1);
    }
}
