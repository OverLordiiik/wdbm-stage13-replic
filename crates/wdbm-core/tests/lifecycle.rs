//! Сквозной сценарий на виртуальном устройстве: подключение, чтение,
//! ошибки, сон, отключение, повторное подключение. Проверяется главное
//! правило ТЗ — неизвестное значение никогда не превращается в 0% — и то,
//! что диагностический отчёт говорит то же самое.

use std::collections::HashMap;

use wdbm_core::battery::{BatteryMonitor, MonitorConfig, PollOutcome, ReadError, ReadErrorKind};
use wdbm_core::device::{
    BatterySample, ChargeState, ConnectionState, DeviceId, DeviceInfo, DeviceKind, DisplayState,
    Percent, Transport,
};
use wdbm_core::diagnostics::{collect_devices, to_json, Report};
use wdbm_core::source::BatteryCapability;
use wdbm_core::time::Timestamp;

fn device() -> DeviceInfo {
    DeviceInfo {
        id: DeviceId::from_system_key(Transport::BluetoothLe, "11:22:33:44:55:66"),
        transport: Transport::BluetoothLe,
        kind: DeviceKind::Mouse,
        system_name: "Virtual Mouse".into(),
        manufacturer: None,
        vendor_id: None,
        product_id: None,
    }
}

fn sample(level: u8, charge: ChargeState) -> PollOutcome {
    PollOutcome::Sample(BatterySample::known(
        Percent::new(i64::from(level)).unwrap(),
        charge,
    ))
}

fn snapshot(m: &BatteryMonitor, id: &DeviceId) -> (Option<u8>, DisplayState, ConnectionState) {
    let s = m.get(id).unwrap();
    (
        s.displayed_level().map(|p| p.get()),
        s.display_state(),
        s.connection(),
    )
}

#[test]
fn unknown_is_never_shown_as_zero_through_the_whole_life_cycle() {
    let info = device();
    let id = info.id.clone();
    let mut m = BatteryMonitor::new(MonitorConfig::default());
    m.upsert_device(info);
    let t = |s: u64| Timestamp(1_800_000_000 + s);

    // Ещё ни одного чтения: уровня нет, а не 0%.
    assert_eq!(snapshot(&m, &id).0, None);

    m.apply(&id, sample(64, ChargeState::Discharging), t(0));
    assert_eq!(snapshot(&m, &id).0, Some(64));

    // Ошибка чтения: показание сохраняется, ноль не появляется.
    let err = || {
        PollOutcome::Error(ReadError {
            kind: ReadErrorKind::Timeout,
            message: "no answer".into(),
        })
    };
    for n in 1..=5 {
        m.apply(&id, err(), t(n * 30));
        let (level, _, _) = snapshot(&m, &id);
        assert_eq!(level, Some(64), "после ошибки {n}");
    }

    // Сон и отключение: последнее показание остаётся, но состояние честное.
    m.apply(&id, PollOutcome::Asleep, t(300));
    assert_eq!(snapshot(&m, &id).2, ConnectionState::Asleep);
    m.apply(&id, PollOutcome::NotPresent, t(330));
    let (level, state, conn) = snapshot(&m, &id);
    assert_eq!(conn, ConnectionState::Disconnected);
    assert_eq!(state, DisplayState::Disconnected);
    assert_eq!(level, Some(64));

    // Диагностика говорит то же самое: 64, а не 0, и «отключено».
    let mut caps = HashMap::new();
    caps.insert(id.clone(), BatteryCapability::Readable);
    let report = Report {
        generated: t(400),
        devices: collect_devices(&m, &caps),
        ..Report::default()
    };
    let json = to_json(&report);
    assert!(json.contains("\"level_percent\":64"), "{json}");
    assert!(json.contains("\"connection\":\"disconnected\""), "{json}");
    assert!(!json.contains("\"level_percent\":0"));

    // Повторное подключение: свежее значение без перезапуска.
    m.apply(&id, sample(63, ChargeState::Discharging), t(600));
    let (level, _, conn) = snapshot(&m, &id);
    assert_eq!((level, conn), (Some(63), ConnectionState::Connected));
}

#[test]
fn device_that_never_reports_a_level_stays_unknown() {
    let info = device();
    let id = info.id.clone();
    let mut m = BatteryMonitor::new(MonitorConfig::default());
    m.upsert_device(info);
    for n in 0..10 {
        m.apply(
            &id,
            PollOutcome::Error(ReadError {
                kind: ReadErrorKind::Protocol,
                message: "bad reply".into(),
            }),
            Timestamp(1_800_000_000 + n * 30),
        );
    }
    assert_eq!(m.get(&id).unwrap().displayed_level(), None);
    let mut caps = HashMap::new();
    caps.insert(id, BatteryCapability::NotExposed);
    let json = to_json(&Report {
        devices: collect_devices(&m, &caps),
        ..Report::default()
    });
    assert!(json.contains("\"level_percent\":null"), "{json}");
    assert!(json.contains("\"status\":\"not_exposed\""));
}

#[test]
fn two_identical_devices_are_not_mixed_up() {
    let mut m = BatteryMonitor::new(MonitorConfig::default());
    let mk = |addr: &str| {
        let mut d = device();
        d.id = DeviceId::from_system_key(Transport::BluetoothLe, addr);
        d
    };
    let (a, b) = (mk("AA:00:00:00:00:01"), mk("AA:00:00:00:00:02"));
    let (ia, ib) = (a.id.clone(), b.id.clone());
    assert_ne!(ia, ib);
    m.upsert_device(a);
    m.upsert_device(b);
    m.apply(
        &ia,
        sample(80, ChargeState::Discharging),
        Timestamp(1_800_000_000),
    );
    m.apply(
        &ib,
        sample(15, ChargeState::Charging),
        Timestamp(1_800_000_000),
    );
    assert_eq!(
        m.get(&ia).unwrap().displayed_level().map(|p| p.get()),
        Some(80)
    );
    assert_eq!(
        m.get(&ib).unwrap().displayed_level().map(|p| p.get()),
        Some(15)
    );
    assert_eq!(m.len(), 2);
}
