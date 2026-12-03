//! Расписание опроса устройств.
//!
//! Хранит для каждого устройства момент следующего опроса. Сами интервалы
//! (обычный, увеличенный после ошибок, ускоренный при проверке скачка)
//! вычисляет [`crate::battery::BatteryMonitor::next_poll_delay`]: фоновый
//! поток получает их из потока интерфейса и только соблюдает сроки.
//!
//! Защита от перевода часов назад: срок дальше, чем [`MAX_DELAY_SECS`] от
//! текущего момента, считается наступившим, поэтому опрос не может
//! «зависнуть» на часы.

use std::collections::BTreeMap;

use crate::device::DeviceId;
use crate::time::Timestamp;

/// Наибольшая допустимая задержка: 300 с × 8 (наибольший интервал и
/// наибольший множитель увеличения при ошибках).
pub const MAX_DELAY_SECS: u64 = 300 * 8;

/// Расписание опроса.
#[derive(Debug, Default, Clone)]
pub struct PollScheduler {
    slots: BTreeMap<DeviceId, Timestamp>,
}

impl PollScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Начинает отслеживать устройство. Новое устройство опрашивается сразу;
    /// уже известное сохраняет свой срок. Возвращает `true` для нового.
    pub fn track(&mut self, id: &DeviceId, now: Timestamp) -> bool {
        if self.slots.contains_key(id) {
            return false;
        }
        self.slots.insert(id.clone(), now);
        true
    }

    /// Оставляет только перечисленные устройства.
    pub fn retain(&mut self, keep: &[DeviceId]) {
        self.slots.retain(|id, _| keep.contains(id));
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn contains(&self, id: &DeviceId) -> bool {
        self.slots.contains_key(id)
    }

    /// Предварительный срок после опроса (до того, как поток интерфейса
    /// пришлёт точный): через базовый интервал.
    pub fn mark_polled(&mut self, id: &DeviceId, now: Timestamp, base_secs: u64) {
        if let Some(due) = self.slots.get_mut(id) {
            *due = now.plus_secs(base_secs);
        }
    }

    /// Устанавливает точный срок. Для неотслеживаемых устройств ничего не
    /// делает (устройство могло исчезнуть, пока шло сообщение).
    pub fn set_due(&mut self, id: &DeviceId, due: Timestamp) {
        if let Some(slot) = self.slots.get_mut(id) {
            *slot = due;
        }
    }

    fn is_due(due: Timestamp, now: Timestamp) -> bool {
        due <= now || due.secs_since(now) > MAX_DELAY_SECS
    }

    /// Устройства, которые пора опросить (в детерминированном порядке).
    pub fn due(&self, now: Timestamp) -> Vec<DeviceId> {
        self.slots
            .iter()
            .filter(|(_, &due)| Self::is_due(due, now))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Ближайший срок опроса.
    pub fn next_due(&self, now: Timestamp) -> Option<Timestamp> {
        self.slots
            .values()
            .map(|&due| if Self::is_due(due, now) { now } else { due })
            .min()
    }

    /// Делает все сроки наступившими (обновление по запросу, выход из сна).
    pub fn reset(&mut self, now: Timestamp) {
        for due in self.slots.values_mut() {
            *due = now;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Transport;

    fn id(k: &str) -> DeviceId {
        DeviceId::from_system_key(Transport::UsbHid, k)
    }

    #[test]
    fn new_device_is_due_immediately_known_keeps_slot() {
        let mut s = PollScheduler::new();
        let t = Timestamp(1000);
        assert!(s.track(&id("a"), t));
        assert_eq!(s.due(t), vec![id("a")]);
        s.mark_polled(&id("a"), t, 30);
        assert!(!s.track(&id("a"), Timestamp(1010)));
        assert!(s.due(Timestamp(1010)).is_empty());
        assert_eq!(s.due(Timestamp(1030)), vec![id("a")]);
    }

    #[test]
    fn exact_due_overrides_provisional() {
        let mut s = PollScheduler::new();
        let t = Timestamp(1000);
        s.track(&id("a"), t);
        s.mark_polled(&id("a"), t, 30);
        // Монитор попросил увеличенный интервал после ошибок.
        s.set_due(&id("a"), Timestamp(1120));
        assert!(s.due(Timestamp(1030)).is_empty());
        assert_eq!(s.next_due(Timestamp(1030)), Some(Timestamp(1120)));
        assert_eq!(s.due(Timestamp(1120)), vec![id("a")]);
    }

    #[test]
    fn set_due_for_untracked_is_ignored() {
        let mut s = PollScheduler::new();
        s.set_due(&id("ghost"), Timestamp(5));
        assert!(s.is_empty());
    }

    #[test]
    fn retain_forgets_vanished_devices() {
        let mut s = PollScheduler::new();
        s.track(&id("a"), Timestamp(0));
        s.track(&id("b"), Timestamp(0));
        s.retain(&[id("b")]);
        assert_eq!(s.len(), 1);
        assert!(s.contains(&id("b")));
    }

    #[test]
    fn clock_moved_back_does_not_stall_polling() {
        let mut s = PollScheduler::new();
        s.track(&id("a"), Timestamp(100_000));
        s.mark_polled(&id("a"), Timestamp(100_000), 30);
        // Часы переведены на сутки назад.
        let now = Timestamp(100_000 - 86_400);
        assert_eq!(s.due(now), vec![id("a")]);
        assert_eq!(s.next_due(now), Some(now));
    }

    #[test]
    fn reset_makes_everything_due() {
        let mut s = PollScheduler::new();
        s.track(&id("a"), Timestamp(0));
        s.track(&id("b"), Timestamp(0));
        s.set_due(&id("a"), Timestamp(500));
        s.set_due(&id("b"), Timestamp(900));
        s.reset(Timestamp(10));
        assert_eq!(s.due(Timestamp(10)).len(), 2);
    }

    #[test]
    fn next_due_is_earliest() {
        let mut s = PollScheduler::new();
        assert_eq!(s.next_due(Timestamp(0)), None);
        s.track(&id("a"), Timestamp(0));
        s.track(&id("b"), Timestamp(0));
        s.set_due(&id("a"), Timestamp(50));
        s.set_due(&id("b"), Timestamp(20));
        assert_eq!(s.next_due(Timestamp(0)), Some(Timestamp(20)));
    }
}
