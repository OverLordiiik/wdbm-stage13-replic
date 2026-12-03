//! Правила уведомлений о низком заряде (ТЗ, раздел 9).
//!
//! Модуль решает, *нужно ли* уведомление; показ системного уведомления
//! Windows выполняет платформенный слой.
//!
//! - не повторяет уведомление, пока уровень не снизится ещё на `repeat_step`;
//! - не уведомляет об отключённых, спящих устройствах и об устаревших данных;
//! - не уведомляет, если устройство сообщает о зарядке (и сбрасывает состояние);
//! - учитывает индивидуальное включение уведомлений для каждого устройства;
//! - после подъёма заряда выше порога + гистерезиса уведомление снова «взводится».
//!
//! Уровень, о котором уже уведомили, сохраняется в настройках
//! ([`crate::settings::SavedDevice::last_alert_percent`]) и восстанавливается
//! при запуске ([`LowBatteryNotifier::restore`]): перезапуск программы
//! или компьютера не повторяет то же уведомление.

use std::collections::HashMap;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::device::{ChargeState, ConnectionState, DeviceId, Percent};

/// Порог низкого заряда.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(from = "u8", into = "u8"))]
pub enum LowBatteryThreshold {
    Off,
    P10,
    #[default]
    P20,
    P30,
}

impl LowBatteryThreshold {
    pub const ALL: [LowBatteryThreshold; 4] = [
        LowBatteryThreshold::P10,
        LowBatteryThreshold::P20,
        LowBatteryThreshold::P30,
        LowBatteryThreshold::Off,
    ];

    pub fn percent(self) -> Option<u8> {
        match self {
            LowBatteryThreshold::Off => None,
            LowBatteryThreshold::P10 => Some(10),
            LowBatteryThreshold::P20 => Some(20),
            LowBatteryThreshold::P30 => Some(30),
        }
    }
}

/// В JSON порог хранится числом: 0 — отключено, иначе 10/20/30.
impl From<u8> for LowBatteryThreshold {
    fn from(v: u8) -> Self {
        match v {
            0 => LowBatteryThreshold::Off,
            1..=14 => LowBatteryThreshold::P10,
            15..=24 => LowBatteryThreshold::P20,
            _ => LowBatteryThreshold::P30,
        }
    }
}

impl From<LowBatteryThreshold> for u8 {
    fn from(t: LowBatteryThreshold) -> u8 {
        t.percent().unwrap_or(0)
    }
}

/// Данные устройства для оценки уведомления.
#[derive(Debug, Clone, Copy)]
pub struct NotifyInput<'a> {
    pub id: &'a DeviceId,
    pub connection: ConnectionState,
    /// Последний достоверный уровень.
    pub level: Option<Percent>,
    pub charge: ChargeState,
    /// Данные устарели (ошибки чтения, нет свежего показания).
    pub stale: bool,
    /// Уведомления для этого устройства включены пользователем.
    pub enabled: bool,
}

/// Уведомление, которое нужно показать.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowBatteryAlert {
    pub id: DeviceId,
    pub level: Percent,
}

/// Отслеживает, о каких устройствах уже уведомляли.
#[derive(Debug, Clone)]
pub struct LowBatteryNotifier {
    /// Подъём выше `порог + hysteresis` снова разрешает уведомление.
    pub hysteresis: u8,
    /// Повторное уведомление — только при снижении ещё на столько пунктов.
    pub repeat_step: u8,
    last_notified: HashMap<DeviceId, u8>,
}

impl Default for LowBatteryNotifier {
    fn default() -> Self {
        LowBatteryNotifier {
            hysteresis: 5,
            repeat_step: 5,
            last_notified: HashMap::new(),
        }
    }
}

impl LowBatteryNotifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Оценивает устройство; возвращает уведомление, если его нужно показать.
    pub fn evaluate(
        &mut self,
        input: NotifyInput<'_>,
        threshold: LowBatteryThreshold,
    ) -> Option<LowBatteryAlert> {
        let limit = threshold.percent()?;
        if !input.enabled {
            return None;
        }
        // Отключённое или молчащее устройство — не «разряженное».
        if input.connection != ConnectionState::Connected || input.stale {
            return None;
        }
        if input.charge.on_power() {
            self.last_notified.remove(input.id);
            return None;
        }
        let level = input.level?;
        let value = level.get();
        if value > limit.saturating_add(self.hysteresis) {
            self.last_notified.remove(input.id);
            return None;
        }
        if value > limit {
            return None;
        }
        if let Some(&previous) = self.last_notified.get(input.id) {
            if value.saturating_add(self.repeat_step) > previous {
                return None;
            }
        }
        self.last_notified.insert(input.id.clone(), value);
        Some(LowBatteryAlert {
            id: input.id.clone(),
            level,
        })
    }

    /// Уровень, о котором последний раз уведомляли (`None` — уведомление
    /// «взведено»).
    pub fn notified_level(&self, id: &DeviceId) -> Option<u8> {
        self.last_notified.get(id).copied()
    }

    /// Восстанавливает сохранённое состояние. Значение вне 0..=100
    /// отбрасывается.
    pub fn restore(&mut self, id: &DeviceId, level: u8) {
        if level <= 100 {
            self.last_notified.insert(id.clone(), level);
        }
    }

    /// Забывает устройство (удалено пользователем).
    pub fn forget(&mut self, id: &DeviceId) {
        self.last_notified.remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Transport;

    fn id() -> DeviceId {
        DeviceId::from_system_key(Transport::BluetoothLe, "mouse")
    }

    fn input(id: &DeviceId, level: u8) -> NotifyInput<'_> {
        NotifyInput {
            id,
            connection: ConnectionState::Connected,
            level: Some(Percent::try_from(level).unwrap()),
            charge: ChargeState::Discharging,
            stale: false,
            enabled: true,
        }
    }

    #[test]
    fn notifies_once_at_threshold() {
        let id = id();
        let mut n = LowBatteryNotifier::new();
        let t = LowBatteryThreshold::P20;
        assert!(n.evaluate(input(&id, 25), t).is_none());
        assert!(n.evaluate(input(&id, 20), t).is_some());
        assert!(
            n.evaluate(input(&id, 20), t).is_none(),
            "без изменения — без повтора"
        );
        assert!(
            n.evaluate(input(&id, 18), t).is_none(),
            "мелкое снижение — без повтора"
        );
        assert!(
            n.evaluate(input(&id, 15), t).is_some(),
            "снижение на 5 п.п. — повтор"
        );
    }

    #[test]
    fn off_threshold_never_notifies() {
        let id = id();
        let mut n = LowBatteryNotifier::new();
        assert!(n
            .evaluate(input(&id, 1), LowBatteryThreshold::Off)
            .is_none());
    }

    #[test]
    fn disconnected_asleep_and_stale_are_ignored() {
        let id = id();
        let mut n = LowBatteryNotifier::new();
        let t = LowBatteryThreshold::P30;
        for conn in [ConnectionState::Disconnected, ConnectionState::Asleep] {
            let mut i = input(&id, 5);
            i.connection = conn;
            assert!(n.evaluate(i, t).is_none());
        }
        let mut i = input(&id, 5);
        i.stale = true;
        assert!(n.evaluate(i, t).is_none());
    }

    #[test]
    fn charging_suppresses_and_rearms() {
        let id = id();
        let mut n = LowBatteryNotifier::new();
        let t = LowBatteryThreshold::P20;
        assert!(n.evaluate(input(&id, 10), t).is_some());
        let mut charging = input(&id, 10);
        charging.charge = ChargeState::Charging;
        assert!(n.evaluate(charging, t).is_none());
        // Сняли с зарядки, уровень снова низкий — уведомление разрешено.
        assert!(n.evaluate(input(&id, 10), t).is_some());
    }

    #[test]
    fn rearms_after_recovery_with_hysteresis() {
        let id = id();
        let mut n = LowBatteryNotifier::new();
        let t = LowBatteryThreshold::P20;
        assert!(n.evaluate(input(&id, 19), t).is_some());
        assert!(n.evaluate(input(&id, 23), t).is_none()); // в полосе гистерезиса
        assert!(n.evaluate(input(&id, 19), t).is_none()); // ещё не перевзведено
        assert!(n.evaluate(input(&id, 26), t).is_none()); // выше порога + 5
        assert!(n.evaluate(input(&id, 19), t).is_some());
    }

    #[test]
    fn per_device_toggle_and_unknown_level() {
        let id = id();
        let mut n = LowBatteryNotifier::new();
        let mut i = input(&id, 5);
        i.enabled = false;
        assert!(n.evaluate(i, LowBatteryThreshold::P20).is_none());
        let mut i = input(&id, 5);
        i.level = None;
        assert!(n.evaluate(i, LowBatteryThreshold::P20).is_none());
    }

    #[test]
    fn devices_are_tracked_independently() {
        let a = DeviceId::from_system_key(Transport::UsbHid, "a");
        let b = DeviceId::from_system_key(Transport::UsbHid, "b");
        let mut n = LowBatteryNotifier::new();
        let t = LowBatteryThreshold::P10;
        assert!(n.evaluate(input(&a, 8), t).is_some());
        assert!(n.evaluate(input(&b, 8), t).is_some());
    }

    #[test]
    fn restored_state_prevents_repeat_after_restart() {
        let id = id();
        let t = LowBatteryThreshold::P20;
        let mut first = LowBatteryNotifier::new();
        assert!(first.evaluate(input(&id, 15), t).is_some());
        let saved = first.notified_level(&id);
        assert_eq!(saved, Some(15));

        // «Перезапуск»: новое состояние из сохранённого значения.
        let mut second = LowBatteryNotifier::new();
        second.restore(&id, saved.unwrap());
        assert!(second.evaluate(input(&id, 15), t).is_none());
        assert!(second.evaluate(input(&id, 10), t).is_some());

        // Зарядка снова «взводит» уведомление и сбрасывает сохранённое.
        let mut c = input(&id, 10);
        c.charge = ChargeState::Charging;
        assert!(second.evaluate(c, t).is_none());
        assert_eq!(second.notified_level(&id), None);
    }

    #[test]
    fn restore_rejects_invalid_level() {
        let id = id();
        let mut n = LowBatteryNotifier::new();
        n.restore(&id, 180);
        assert_eq!(n.notified_level(&id), None);
    }

    #[test]
    fn full_state_counts_as_on_power() {
        let id = id();
        let mut n = LowBatteryNotifier::new();
        let mut i = input(&id, 5);
        i.charge = ChargeState::Full;
        assert!(n.evaluate(i, LowBatteryThreshold::P30).is_none());
    }

    #[test]
    fn threshold_number_mapping() {
        for t in LowBatteryThreshold::ALL {
            assert_eq!(LowBatteryThreshold::from(u8::from(t)), t);
        }
        assert_eq!(LowBatteryThreshold::from(99), LowBatteryThreshold::P30);
    }
}
