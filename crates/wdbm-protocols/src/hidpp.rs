//! Logitech HID++ 2.0: обмен через приёмник и чтение заряда.
//!
//! Источники формата: открытая реализация Solaar
//! (`logitech_receiver/base.py`, `hidpp20.py`, `hidpp20_constants.py`,
//! `common.py`). Отсюда:
//! - отчёты: короткий `0x10` (7 байт) и длинный `0x11` (20 байт);
//!   байт 1 — номер устройства на приёмнике (1…6);
//! - запрос HID++ 2.0: `[id, устройство, индекс функции, (функция << 4) | sw_id, параметры…]`;
//! - ответ совпадает по первым двум байтам после номера устройства;
//! - ошибка HID++ 2.0: `[.., 0xFF, индекс, функция|sw_id, код]`;
//!   ошибка HID++ 1.0 (от приёмника): короткий отчёт `[.., 0x8F, индекс, функция|sw_id, код]`;
//! - ping: корневая функция (индекс 0) номер 1 → `[major, minor, метка]`;
//!   ошибка 1.0 `0x01` — устройство HID++ 1.0; `0x09`/`0x04` — устройство
//!   сопряжено, но недоступно (выключено, спит); `0x08` — устройства нет;
//! - корневая функция 0 (`getFeature`, параметр — ID функции) → индекс
//!   функции, 0 — не поддерживается;
//! - `0x0005` DEVICE_NAME: функция 0 — длина имени, 1 — фрагмент со
//!   смещением, 2 — тип устройства;
//! - `0x1004` UNIFIED_BATTERY, функция 1 → `[заряд %, уровень, состояние, …]`;
//!   заряд 0 означает, что устройство сообщает только грубый уровень;
//! - `0x1000` BATTERY_STATUS, функция 0 → `[заряд %, следующий уровень, состояние]`;
//!   заряд 0 — неизвестен;
//! - `0x1001` BATTERY_VOLTAGE — только напряжение (мВ). Пересчёт в проценты
//!   зависит от модели аккумулятора, поэтому программа его не выполняет и
//!   честно показывает «заряд неизвестен».
//!
//! Программа отправляет только запросы чтения: ни одна настройка
//! устройства не меняется.

use std::time::{Duration, Instant};

use wdbm_core::device::{BatterySample, ChargeState, DeviceKind, Percent};

use crate::{HidTransport, ProtocolError};

pub const REPORT_SHORT: u8 = 0x10;
pub const REPORT_LONG: u8 = 0x11;
pub const SHORT_LEN: usize = 7;
pub const LONG_LEN: usize = 20;

/// Usage на vendor-странице 0xFF00: короткие и длинные отчёты HID++.
pub const USAGE_SHORT: u16 = 0x0001;
pub const USAGE_LONG: u16 = 0x0002;

/// Идентификатор программы в запросах (младшие 4 бита байта функции).
/// Ненулевой: нулём помечены уведомления устройства.
pub const SW_ID: u8 = 0x0A;

/// Номера устройств на приёмнике.
pub const SLOTS: std::ops::RangeInclusive<u8> = 1..=6;

pub const FEATURE_ROOT: u16 = 0x0000;
pub const FEATURE_DEVICE_NAME: u16 = 0x0005;
pub const FEATURE_BATTERY_STATUS: u16 = 0x1000;
pub const FEATURE_BATTERY_VOLTAGE: u16 = 0x1001;
pub const FEATURE_UNIFIED_BATTERY: u16 = 0x1004;

/// Коды ошибок HID++ 1.0 (ответ приёмника).
pub const ERR10_INVALID_SUBID: u8 = 0x01;
pub const ERR10_CONNECT_FAIL: u8 = 0x04;
pub const ERR10_UNKNOWN_DEVICE: u8 = 0x08;
pub const ERR10_RESOURCE_ERROR: u8 = 0x09;

/// Время ожидания одного ответа.
pub const REPLY_TIMEOUT: Duration = Duration::from_millis(1000);

/// Ответ на запрос.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// Параметры ответа (байты после байта функции).
    Ok(Vec<u8>),
    /// Ошибка HID++ 1.0 от приёмника.
    Error10(u8),
    /// Ошибка HID++ 2.0 от устройства.
    Error20(u8),
}

/// Длинный запрос HID++ 2.0.
pub fn build_request(device: u8, feature_index: u8, function: u8, params: &[u8]) -> [u8; LONG_LEN] {
    let mut r = [0u8; LONG_LEN];
    r[0] = REPORT_LONG;
    r[1] = device;
    r[2] = feature_index;
    r[3] = (function << 4) | SW_ID;
    let n = params.len().min(LONG_LEN - 4);
    r[4..4 + n].copy_from_slice(&params[..n]);
    r
}

/// Проверяет, является ли входной отчёт ответом на запрос; если да —
/// разбирает его. Чужие ответы и уведомления дают `None`.
pub fn match_reply(report: &[u8], device: u8, feature_index: u8, function: u8) -> Option<Reply> {
    let len = match *report.first()? {
        REPORT_SHORT => SHORT_LEN,
        REPORT_LONG => LONG_LEN,
        _ => return None,
    };
    if report.len() < len {
        return None;
    }
    let r = &report[..len];
    // Bluetooth-устройства иногда отвечают с номером 0x00 вместо 0xFF.
    if r[1] != device && r[1] != device ^ 0xFF {
        return None;
    }
    let fn_byte = (function << 4) | SW_ID;
    if r[0] == REPORT_SHORT && r[2] == 0x8F && r[3] == feature_index && r[4] == fn_byte {
        return Some(Reply::Error10(r[5]));
    }
    if r[2] == 0xFF && r[3] == feature_index && r[4] == fn_byte {
        return Some(Reply::Error20(r[5]));
    }
    if r[2] == feature_index && r[3] == fn_byte {
        return Some(Reply::Ok(r[4..].to_vec()));
    }
    None
}

/// Отправляет запрос и ждёт ответа на него, пропуская чужие отчёты.
pub fn exchange(
    t: &mut dyn HidTransport,
    device: u8,
    feature_index: u8,
    function: u8,
    params: &[u8],
) -> Result<Reply, ProtocolError> {
    let request = build_request(device, feature_index, function, params);
    t.write_report(&request)?;
    let deadline = Instant::now() + REPLY_TIMEOUT;
    let mut buf = [0u8; 64];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ProtocolError::Timeout);
        }
        let n = t.read_report(&mut buf, left)?;
        if let Some(reply) = match_reply(&buf[..n], device, feature_index, function) {
            return Ok(reply);
        }
    }
}

/// Успешный ответ или ошибка.
fn ok(reply: Reply) -> Result<Vec<u8>, ProtocolError> {
    match reply {
        Reply::Ok(p) => Ok(p),
        Reply::Error10(ERR10_RESOURCE_ERROR | ERR10_CONNECT_FAIL) => {
            Err(ProtocolError::DeviceOffline)
        }
        Reply::Error10(c) | Reply::Error20(c) => Err(ProtocolError::DeviceError(c)),
    }
}

/// Результат ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ping {
    /// Устройство HID++ 2.0 и выше на связи.
    Online { major: u8, minor: u8 },
    /// Устройство HID++ 1.0 (заряд по этому протоколу не читается).
    Hidpp10,
    /// Сопряжено, но сейчас недоступно (выключено, спит, вне зоны).
    Offline,
    /// В этом слоте устройства нет.
    Empty,
}

pub fn ping(t: &mut dyn HidTransport, device: u8) -> Result<Ping, ProtocolError> {
    const MARK: u8 = 0x5A;
    match exchange(t, device, 0x00, 0x1, &[0, 0, MARK]) {
        Ok(Reply::Ok(p)) if p.len() >= 3 && p[2] == MARK => Ok(Ping::Online {
            major: p[0],
            minor: p[1],
        }),
        Ok(Reply::Ok(_)) => Err(ProtocolError::Malformed("ping mark mismatch".into())),
        Ok(Reply::Error10(ERR10_INVALID_SUBID)) => Ok(Ping::Hidpp10),
        Ok(Reply::Error10(ERR10_RESOURCE_ERROR | ERR10_CONNECT_FAIL)) => Ok(Ping::Offline),
        Ok(Reply::Error10(ERR10_UNKNOWN_DEVICE)) => Ok(Ping::Empty),
        Ok(Reply::Error10(c) | Reply::Error20(c)) => Err(ProtocolError::DeviceError(c)),
        Err(e) => Err(e),
    }
}

/// Индекс функции по её ID; `None` — функция не поддерживается.
pub fn feature_index(
    t: &mut dyn HidTransport,
    device: u8,
    feature: u16,
) -> Result<Option<u8>, ProtocolError> {
    let [hi, lo] = feature.to_be_bytes();
    let p = ok(exchange(t, device, 0x00, 0x0, &[hi, lo])?)?;
    Ok(p.first().copied().filter(|&i| i != 0))
}

/// Имя устройства (функция DEVICE_NAME).
pub fn device_name(
    t: &mut dyn HidTransport,
    device: u8,
    index: u8,
) -> Result<Option<String>, ProtocolError> {
    let len = usize::from(
        *ok(exchange(t, device, index, 0x0, &[])?)?
            .first()
            .unwrap_or(&0),
    )
    .min(64);
    let mut name = Vec::with_capacity(len);
    while name.len() < len {
        let p = ok(exchange(t, device, index, 0x1, &[name.len() as u8])?)?;
        let take = (len - name.len()).min(p.len());
        if take == 0 {
            break;
        }
        name.extend_from_slice(&p[..take]);
    }
    let s = String::from_utf8_lossy(&name)
        .trim_matches(char::from(0))
        .trim()
        .to_string();
    Ok((!s.is_empty()).then_some(s))
}

/// Тип устройства из DEVICE_NAME (функция 2). Значения 0–7 — по Solaar;
/// остальные считаются «прочим».
pub fn device_kind_from_code(code: u8) -> DeviceKind {
    match code {
        0x00 | 0x02 => DeviceKind::Keyboard, // клавиатура, цифровой блок
        0x03 | 0x05 => DeviceKind::Mouse,    // мышь, трекбол
        _ => DeviceKind::Other,              // пульт, тачпад, презентер, приёмник…
    }
}

pub fn device_kind(
    t: &mut dyn HidTransport,
    device: u8,
    index: u8,
) -> Result<DeviceKind, ProtocolError> {
    let p = ok(exchange(t, device, index, 0x2, &[])?)?;
    Ok(device_kind_from_code(*p.first().unwrap_or(&0xFF)))
}

/// Байт состояния зарядки (общий для 0x1000 и 0x1004).
pub fn charge_state(status: u8) -> ChargeState {
    match status {
        0x00 => ChargeState::Discharging,
        0x01 | 0x02 | 0x04 => ChargeState::Charging, // заряжается, почти полон, медленная зарядка
        0x03 => ChargeState::Full,
        _ => ChargeState::Unknown, // неисправный аккумулятор, перегрев, неизвестно
    }
}

fn percent(value: u8) -> Result<Option<Percent>, ProtocolError> {
    match value {
        0 => Ok(None),
        v => Percent::new(i64::from(v))
            .map(Some)
            .map_err(|_| ProtocolError::Malformed(format!("battery {v}% out of range"))),
    }
}

/// Как читается заряд устройства.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryAccess {
    /// `0x1004` UNIFIED_BATTERY по индексу.
    Unified(u8),
    /// `0x1000` BATTERY_STATUS по индексу.
    Status(u8),
    /// Только `0x1001` BATTERY_VOLTAGE: процент не вычисляется.
    VoltageOnly,
    /// Устройство не сообщает заряд по HID++ 2.0.
    None,
}

pub fn battery_access(
    t: &mut dyn HidTransport,
    device: u8,
) -> Result<BatteryAccess, ProtocolError> {
    if let Some(i) = feature_index(t, device, FEATURE_UNIFIED_BATTERY)? {
        return Ok(BatteryAccess::Unified(i));
    }
    if let Some(i) = feature_index(t, device, FEATURE_BATTERY_STATUS)? {
        return Ok(BatteryAccess::Status(i));
    }
    if feature_index(t, device, FEATURE_BATTERY_VOLTAGE)?.is_some() {
        return Ok(BatteryAccess::VoltageOnly);
    }
    Ok(BatteryAccess::None)
}

/// Разбор ответа UNIFIED_BATTERY get_status.
pub fn decode_unified(p: &[u8]) -> Result<BatterySample, ProtocolError> {
    if p.len() < 3 {
        return Err(ProtocolError::Malformed(
            "short unified battery reply".into(),
        ));
    }
    let charge = charge_state(p[2]);
    Ok(match percent(p[0])? {
        Some(level) => BatterySample::known(level, charge),
        // Только грубый уровень («полный/хороший/низкий»): процент не
        // выдумывается.
        None => BatterySample::unknown_level(charge),
    })
}

/// Разбор ответа BATTERY_STATUS.
pub fn decode_status(p: &[u8]) -> Result<BatterySample, ProtocolError> {
    if p.len() < 3 {
        return Err(ProtocolError::Malformed(
            "short battery status reply".into(),
        ));
    }
    let charge = charge_state(p[2]);
    Ok(match percent(p[0])? {
        Some(level) => BatterySample::known(level, charge),
        None => BatterySample::unknown_level(charge),
    })
}

/// Читает заряд.
pub fn read_battery(
    t: &mut dyn HidTransport,
    device: u8,
    access: BatteryAccess,
) -> Result<BatterySample, ProtocolError> {
    match access {
        BatteryAccess::Unified(i) => decode_unified(&ok(exchange(t, device, i, 0x1, &[])?)?),
        BatteryAccess::Status(i) => decode_status(&ok(exchange(t, device, i, 0x0, &[])?)?),
        BatteryAccess::VoltageOnly | BatteryAccess::None => Err(ProtocolError::FeatureNotSupported),
    }
}

/// Устройство в слоте приёмника.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotDevice {
    pub slot: u8,
    pub state: SlotState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotState {
    Online {
        name: Option<String>,
        kind: DeviceKind,
        access: BatteryAccess,
    },
    /// Сопряжено, но недоступно сейчас.
    Offline,
    /// Устройство HID++ 1.0.
    Hidpp10,
}

/// Опрашивает слоты приёмника. Пустые слоты пропускаются. Ошибка
/// отдельного слота не прерывает перечисление остальных; ошибка
/// ввода-вывода (приёмник вынут) — прерывает.
pub fn list_slots(t: &mut dyn HidTransport) -> Result<Vec<SlotDevice>, ProtocolError> {
    let mut out = Vec::new();
    for slot in SLOTS {
        let state = match ping(t, slot) {
            Ok(Ping::Empty) => continue,
            Ok(Ping::Offline) => SlotState::Offline,
            Ok(Ping::Hidpp10) => SlotState::Hidpp10,
            Ok(Ping::Online { .. }) => match describe(t, slot) {
                Ok(s) => s,
                Err(ProtocolError::DeviceOffline) => SlotState::Offline,
                Err(e @ ProtocolError::Io(_)) => return Err(e),
                Err(_) => continue,
            },
            Err(e @ ProtocolError::Io(_)) => return Err(e),
            // Тайм-аут или странный ответ: слот пропускается в этот раз.
            Err(_) => continue,
        };
        out.push(SlotDevice { slot, state });
    }
    Ok(out)
}

fn describe(t: &mut dyn HidTransport, slot: u8) -> Result<SlotState, ProtocolError> {
    let (name, kind) = match feature_index(t, slot, FEATURE_DEVICE_NAME)? {
        Some(i) => (device_name(t, slot, i)?, device_kind(t, slot, i)?),
        None => (None, DeviceKind::Other),
    };
    Ok(SlotState::Online {
        name,
        kind,
        access: battery_access(t, slot)?,
    })
}

#[cfg(test)]
pub(crate) mod sim {
    //! Имитация приёмника с устройствами HID++ для тестов.

    use super::*;
    use std::collections::VecDeque;

    #[derive(Clone)]
    pub enum SimSlot {
        Empty,
        Offline,
        Hidpp10,
        Device {
            name: &'static str,
            kind: u8,
            /// (ID функции, индекс)
            features: Vec<(u16, u8)>,
            /// Ответ на чтение заряда (параметры).
            battery: Vec<u8>,
        },
    }

    pub struct SimReceiver {
        pub slots: [SimSlot; 6],
        queue: VecDeque<Vec<u8>>,
        /// Перед каждым ответом — чужое уведомление.
        pub noise: bool,
        pub unplugged: bool,
        pub writes: usize,
    }

    impl SimReceiver {
        pub fn new(slots: [SimSlot; 6]) -> Self {
            SimReceiver {
                slots,
                queue: VecDeque::new(),
                noise: false,
                unplugged: false,
                writes: 0,
            }
        }

        fn short_err10(dev: u8, idx: u8, fnb: u8, code: u8) -> Vec<u8> {
            vec![REPORT_SHORT, dev, 0x8F, idx, fnb, code, 0]
        }

        fn long(dev: u8, idx: u8, fnb: u8, params: &[u8]) -> Vec<u8> {
            let mut r = vec![0u8; LONG_LEN];
            r[0] = REPORT_LONG;
            r[1] = dev;
            r[2] = idx;
            r[3] = fnb;
            r[4..4 + params.len()].copy_from_slice(params);
            r
        }

        fn respond(&self, req: &[u8]) -> Vec<u8> {
            let (dev, idx, fnb) = (req[1], req[2], req[3]);
            let function = fnb >> 4;
            let slot = &self.slots[usize::from(dev - 1)];
            match slot {
                SimSlot::Empty => Self::short_err10(dev, idx, fnb, ERR10_UNKNOWN_DEVICE),
                SimSlot::Offline => Self::short_err10(dev, idx, fnb, ERR10_RESOURCE_ERROR),
                SimSlot::Hidpp10 => Self::short_err10(dev, idx, fnb, ERR10_INVALID_SUBID),
                SimSlot::Device {
                    name,
                    kind,
                    features,
                    battery,
                } => {
                    let index_of = |id: u16| features.iter().find(|f| f.0 == id).map(|f| f.1);
                    if idx == 0 && function == 1 {
                        return Self::long(dev, idx, fnb, &[4, 2, req[6]]);
                    }
                    if idx == 0 && function == 0 {
                        let id = u16::from_be_bytes([req[4], req[5]]);
                        return Self::long(dev, idx, fnb, &[index_of(id).unwrap_or(0), 0, 0]);
                    }
                    if Some(idx) == index_of(FEATURE_DEVICE_NAME) {
                        return match function {
                            0 => Self::long(dev, idx, fnb, &[name.len() as u8]),
                            1 => {
                                let off = usize::from(req[4]);
                                let end = (off + 16).min(name.len());
                                Self::long(dev, idx, fnb, &name.as_bytes()[off..end])
                            }
                            _ => Self::long(dev, idx, fnb, &[*kind]),
                        };
                    }
                    if Some(idx) == index_of(FEATURE_UNIFIED_BATTERY) && function == 1
                        || Some(idx) == index_of(FEATURE_BATTERY_STATUS) && function == 0
                    {
                        return Self::long(dev, idx, fnb, battery);
                    }
                    // Неизвестная функция — ошибка HID++ 2.0 INVALID_FEATURE_INDEX.
                    Self::long(dev, 0xFF, idx, &[fnb, 0x06])
                }
            }
        }
    }

    impl HidTransport for SimReceiver {
        fn write_report(&mut self, report: &[u8]) -> Result<(), ProtocolError> {
            if self.unplugged {
                return Err(ProtocolError::Io("device not connected".into()));
            }
            assert_eq!(report.len(), LONG_LEN);
            assert_eq!(report[3] & 0x0F, SW_ID);
            self.writes += 1;
            if self.noise {
                // Уведомление о заряде от другого устройства (sw_id = 0).
                self.queue.push_back(Self::long(2, 0x04, 0x00, &[50, 0, 0]));
            }
            let reply = self.respond(report);
            self.queue.push_back(reply);
            Ok(())
        }

        fn read_report(
            &mut self,
            buf: &mut [u8],
            _timeout: Duration,
        ) -> Result<usize, ProtocolError> {
            match self.queue.pop_front() {
                Some(r) => {
                    buf[..r.len()].copy_from_slice(&r);
                    Ok(r.len())
                }
                None => Err(ProtocolError::Timeout),
            }
        }

        fn get_feature(&mut self, _buf: &mut [u8]) -> Result<usize, ProtocolError> {
            Err(ProtocolError::FeatureNotSupported)
        }
    }

    pub fn mx_master() -> SimSlot {
        SimSlot::Device {
            name: "MX Master 3S Wireless Mouse",
            kind: 0x03,
            features: vec![(FEATURE_DEVICE_NAME, 0x03), (FEATURE_UNIFIED_BATTERY, 0x06)],
            battery: vec![85, 0x04, 0x00, 0x00],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sim::*;
    use super::*;

    fn receiver() -> SimReceiver {
        SimReceiver::new([
            mx_master(),
            SimSlot::Device {
                name: "K850",
                kind: 0x00,
                features: vec![(FEATURE_DEVICE_NAME, 0x02), (FEATURE_BATTERY_STATUS, 0x05)],
                battery: vec![40, 20, 0x01],
            },
            SimSlot::Offline,
            SimSlot::Hidpp10,
            SimSlot::Device {
                name: "G Pro",
                kind: 0x03,
                features: vec![(FEATURE_DEVICE_NAME, 0x02), (FEATURE_BATTERY_VOLTAGE, 0x07)],
                battery: vec![],
            },
            SimSlot::Empty,
        ])
    }

    #[test]
    fn request_layout() {
        let r = build_request(2, 0x06, 0x1, &[0xAB]);
        assert_eq!(&r[..5], &[0x11, 0x02, 0x06, 0x1A, 0xAB]);
        assert_eq!(r.len(), 20);
    }

    #[test]
    fn reply_matching() {
        let ok = [
            0x11, 2, 0x06, 0x1A, 85, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(
            match_reply(&ok, 2, 0x06, 1),
            Some(Reply::Ok(ok[4..].to_vec()))
        );
        // Другое устройство, другая функция, уведомление (sw_id 0).
        assert_eq!(match_reply(&ok, 1, 0x06, 1), None);
        assert_eq!(match_reply(&ok, 2, 0x06, 0), None);
        let note = [
            0x11, 2, 0x06, 0x10, 85, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(match_reply(&note, 2, 0x06, 1), None);
        let e10 = [0x10, 3, 0x8F, 0x00, 0x1A, 0x09, 0];
        assert_eq!(match_reply(&e10, 3, 0x00, 1), Some(Reply::Error10(0x09)));
        let e20 = [
            0x11, 2, 0xFF, 0x06, 0x1A, 0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(match_reply(&e20, 2, 0x06, 1), Some(Reply::Error20(0x07)));
        // Обрезанный отчёт.
        assert_eq!(match_reply(&ok[..10], 2, 0x06, 1), None);
    }

    #[test]
    fn ping_variants() {
        let mut r = receiver();
        assert_eq!(
            ping(&mut r, 1).unwrap(),
            Ping::Online { major: 4, minor: 2 }
        );
        assert_eq!(ping(&mut r, 3).unwrap(), Ping::Offline);
        assert_eq!(ping(&mut r, 4).unwrap(), Ping::Hidpp10);
        assert_eq!(ping(&mut r, 6).unwrap(), Ping::Empty);
    }

    #[test]
    fn list_and_read_slots() {
        let mut r = receiver();
        let slots = list_slots(&mut r).unwrap();
        assert_eq!(slots.len(), 5);
        assert_eq!(
            slots[0].state,
            SlotState::Online {
                name: Some("MX Master 3S Wireless Mouse".into()),
                kind: DeviceKind::Mouse,
                access: BatteryAccess::Unified(0x06),
            }
        );
        assert_eq!(slots[2].state, SlotState::Offline);
        assert_eq!(slots[3].state, SlotState::Hidpp10);
        assert!(matches!(
            slots[4].state,
            SlotState::Online {
                access: BatteryAccess::VoltageOnly,
                ..
            }
        ));

        let s = read_battery(&mut r, 1, BatteryAccess::Unified(0x06)).unwrap();
        assert_eq!(s.level.map(|p| p.get()), Some(85));
        assert_eq!(s.charge, ChargeState::Discharging);
        let s = read_battery(&mut r, 2, BatteryAccess::Status(0x05)).unwrap();
        assert_eq!(s.level.map(|p| p.get()), Some(40));
        assert_eq!(s.charge, ChargeState::Charging);
        assert_eq!(
            read_battery(&mut r, 5, BatteryAccess::VoltageOnly),
            Err(ProtocolError::FeatureNotSupported)
        );
    }

    #[test]
    fn notifications_are_skipped() {
        let mut r = receiver();
        r.noise = true;
        let s = read_battery(&mut r, 1, BatteryAccess::Unified(0x06)).unwrap();
        assert_eq!(s.level.map(|p| p.get()), Some(85));
    }

    #[test]
    fn device_went_offline_during_read() {
        let mut r = receiver();
        r.slots[0] = SimSlot::Offline;
        assert_eq!(
            read_battery(&mut r, 1, BatteryAccess::Unified(0x06)),
            Err(ProtocolError::DeviceOffline)
        );
    }

    #[test]
    fn unplugged_receiver_is_io_error() {
        let mut r = receiver();
        r.unplugged = true;
        assert!(matches!(list_slots(&mut r), Err(ProtocolError::Io(_))));
    }

    #[test]
    fn zero_percent_means_unknown_not_empty() {
        let s = decode_unified(&[0, 0x08, 0x00, 0]).unwrap();
        assert_eq!(s.level, None);
        let s = decode_status(&[0, 0, 0x03]).unwrap();
        assert_eq!(s.level, None);
        assert_eq!(s.charge, ChargeState::Full);
    }

    #[test]
    fn out_of_range_percent_is_error() {
        assert!(matches!(
            decode_unified(&[150, 0, 0]),
            Err(ProtocolError::Malformed(_))
        ));
        assert!(decode_status(&[1]).is_err());
    }

    #[test]
    fn charge_states() {
        assert_eq!(charge_state(0), ChargeState::Discharging);
        for s in [1, 2, 4] {
            assert_eq!(charge_state(s), ChargeState::Charging);
        }
        assert_eq!(charge_state(3), ChargeState::Full);
        assert_eq!(charge_state(5), ChargeState::Unknown);
        assert_eq!(charge_state(6), ChargeState::Unknown);
    }

    #[test]
    fn kinds() {
        assert_eq!(device_kind_from_code(0), DeviceKind::Keyboard);
        assert_eq!(device_kind_from_code(3), DeviceKind::Mouse);
        assert_eq!(device_kind_from_code(5), DeviceKind::Mouse);
        assert_eq!(device_kind_from_code(6), DeviceKind::Other);
    }

    #[test]
    fn long_name_is_read_in_fragments() {
        let mut r = receiver();
        let n = device_name(&mut r, 1, 0x03).unwrap();
        assert_eq!(n.as_deref(), Some("MX Master 3S Wireless Mouse"));
    }
}
