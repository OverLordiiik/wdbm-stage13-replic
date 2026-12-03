//! Интерфейс источников данных об устройствах.
//!
//! Каждый источник (Bluetooth, USB HID, адаптеры приёмников 2.4 ГГц)
//! реализует [`DeviceSource`]. Монитор и интерфейс работают только через этот
//! интерфейс, поэтому их можно тестировать на [`VirtualSource`] — поддельном
//! источнике со сценарием показаний — без физической периферии.
//!
//! `VirtualSource` предназначен только для тестов и никогда не подключается
//! в рабочую сборку приложения: фиктивные значения заряда пользователю не
//! показываются.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use crate::battery::PollOutcome;
use crate::device::{ConnectionState, DeviceCategory, DeviceId, DeviceInfo};

/// Может ли источник прочитать заряд устройства.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatteryCapability {
    /// Заряд читается (подтверждено пробным чтением).
    Readable,
    /// Устройство на связи, но Windows / устройство не предоставляет заряд.
    NotExposed,
    /// Протокол устройства не поддерживается; причина — для диагностики.
    Unsupported {
        /// Ключ локализации краткой причины для интерфейса
        /// (например, `reason.protocol_planned`).
        reason_key: &'static str,
        /// Подробности для диагностики (на английском, без персональных данных).
        detail: String,
    },
    /// Проверка ещё не выполнялась.
    NotChecked,
}

impl BatteryCapability {
    pub fn i18n_key(&self) -> &'static str {
        match self {
            BatteryCapability::Readable => "capability.readable",
            BatteryCapability::NotExposed => "capability.not_exposed",
            BatteryCapability::Unsupported { .. } => "capability.unsupported",
            BatteryCapability::NotChecked => "capability.not_checked",
        }
    }
}

/// Устройство, найденное при обнаружении.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDevice {
    pub info: DeviceInfo,
    pub connection: ConnectionState,
    pub capability: BatteryCapability,
}

/// Ошибка источника (перечисление устройств не удалось целиком).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError {
    pub source_name: &'static str,
    pub message: String,
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.source_name, self.message)
    }
}

impl std::error::Error for SourceError {}

/// Источник данных об устройствах.
pub trait DeviceSource: Send {
    /// Имя источника для журнала и диагностики.
    fn name(&self) -> &'static str;

    /// Категория, которую пользователь может отключить в настройках.
    fn category(&self) -> DeviceCategory;

    /// Перечисляет устройства, видимые сейчас.
    fn discover(&mut self) -> Result<Vec<DiscoveredDevice>, SourceError>;

    /// Опрашивает одно устройство. Не должен блокировать дольше нескольких
    /// секунд: приложение вызывает его вне потока интерфейса.
    fn poll(&mut self, id: &DeviceId) -> PollOutcome;
}

/// Поддельный источник для тестов: выдаёт заранее заданную последовательность
/// результатов опроса для каждого устройства.
#[derive(Debug)]
pub struct VirtualSource {
    category: DeviceCategory,
    devices: BTreeMap<DeviceId, (DiscoveredDevice, VecDeque<PollOutcome>)>,
    fail_discovery: Option<String>,
}

impl VirtualSource {
    pub fn new(category: DeviceCategory) -> Self {
        VirtualSource {
            category,
            devices: BTreeMap::new(),
            fail_discovery: None,
        }
    }

    /// Добавляет виртуальное устройство со сценарием опроса.
    pub fn add_device(
        &mut self,
        device: DiscoveredDevice,
        script: impl IntoIterator<Item = PollOutcome>,
    ) -> &mut Self {
        self.devices.insert(
            device.info.id.clone(),
            (device, script.into_iter().collect()),
        );
        self
    }

    /// Убирает устройство (имитация физического отключения).
    pub fn unplug(&mut self, id: &DeviceId) {
        self.devices.remove(id);
    }

    /// Следующее перечисление завершится ошибкой.
    pub fn fail_next_discovery(&mut self, message: impl Into<String>) {
        self.fail_discovery = Some(message.into());
    }
}

impl DeviceSource for VirtualSource {
    fn name(&self) -> &'static str {
        "virtual"
    }

    fn category(&self) -> DeviceCategory {
        self.category
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredDevice>, SourceError> {
        if let Some(message) = self.fail_discovery.take() {
            return Err(SourceError {
                source_name: "virtual",
                message,
            });
        }
        Ok(self.devices.values().map(|(d, _)| d.clone()).collect())
    }

    fn poll(&mut self, id: &DeviceId) -> PollOutcome {
        match self.devices.get_mut(id) {
            // Сценарий исчерпан — повторяем последний результат.
            Some((_, script)) if script.len() > 1 => {
                script.pop_front().unwrap_or(PollOutcome::NotPresent)
            }
            Some((_, script)) => script.front().cloned().unwrap_or(PollOutcome::NotPresent),
            None => PollOutcome::NotPresent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battery::{BatteryMonitor, Change, MonitorConfig, ReadError, ReadErrorKind};
    use crate::device::{BatterySample, ChargeState, DeviceKind, DisplayState, Percent, Transport};
    use crate::time::Timestamp;

    fn device(key: &str) -> DiscoveredDevice {
        DiscoveredDevice {
            info: DeviceInfo {
                id: DeviceId::from_system_key(Transport::UsbHid, key),
                transport: Transport::UsbHid,
                kind: DeviceKind::Keyboard,
                system_name: "Virtual keyboard".into(),
                manufacturer: Some("Test".into()),
                vendor_id: Some(0x1234),
                product_id: Some(0x5678),
            },
            connection: ConnectionState::Connected,
            capability: BatteryCapability::Readable,
        }
    }

    fn ok(v: u8) -> PollOutcome {
        PollOutcome::Sample(BatterySample::known(
            Percent::try_from(v).unwrap(),
            ChargeState::Discharging,
        ))
    }

    /// Сквозной сценарий: обнаружение → опрос → ошибка → отключение →
    /// повторное подключение, через интерфейс источника.
    #[test]
    fn end_to_end_with_virtual_source() {
        let mut src = VirtualSource::new(DeviceCategory::UsbHid);
        let dev = device("kbd-1");
        let id = dev.info.id.clone();
        src.add_device(
            dev,
            [
                ok(77),
                PollOutcome::Error(ReadError::new(ReadErrorKind::Timeout, "таймаут")),
                ok(76),
            ],
        );

        let mut mon = BatteryMonitor::new(MonitorConfig::default());
        for d in src.discover().unwrap() {
            mon.upsert_device(d.info);
        }
        assert_eq!(mon.len(), 1);

        assert!(matches!(
            mon.apply(&id, src.poll(&id), Timestamp(0)),
            Change::Accepted(_)
        ));
        assert!(matches!(
            mon.apply(&id, src.poll(&id), Timestamp(30)),
            Change::Failed(_)
        ));
        assert_eq!(
            mon.get(&id).unwrap().displayed_level(),
            Some(Percent::try_from(77).unwrap())
        );
        assert!(matches!(
            mon.apply(&id, src.poll(&id), Timestamp(60)),
            Change::Accepted(_)
        ));

        src.unplug(&id);
        mon.apply(&id, src.poll(&id), Timestamp(90));
        assert_eq!(
            mon.get(&id).unwrap().display_state(),
            DisplayState::Disconnected
        );

        src.add_device(device("kbd-1"), [ok(75)]);
        mon.apply(&id, src.poll(&id), Timestamp(120));
        assert_eq!(
            mon.get(&id).unwrap().display_state(),
            DisplayState::Connected
        );
    }

    #[test]
    fn discovery_failure_is_reported() {
        let mut src = VirtualSource::new(DeviceCategory::Bluetooth);
        src.fail_next_discovery("адаптер выключен");
        let err = src.discover().unwrap_err();
        assert!(err.to_string().contains("адаптер выключен"));
        assert!(src.discover().unwrap().is_empty());
    }

    #[test]
    fn missing_device_polls_not_present() {
        let mut src = VirtualSource::new(DeviceCategory::UsbHid);
        let id = DeviceId::from_system_key(Transport::UsbHid, "nope");
        assert_eq!(src.poll(&id), PollOutcome::NotPresent);
    }
}
