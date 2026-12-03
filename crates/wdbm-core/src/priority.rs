//! Выбор устройства для отображения в трее (ТЗ, раздел 4).

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::device::{DeviceId, DeviceKind, Percent};

/// Приоритет устройства для иконки трея.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum TrayPriority {
    Mouse,
    Keyboard,
    Headphones,
    /// Устройство с самым низким зарядом.
    #[default]
    LowestBattery,
    /// Порядок, заданный пользователем (`priority_rank` у устройств).
    Custom,
}

/// Кандидат на отображение в трее.
#[derive(Debug, Clone)]
pub struct TrayCandidate<'a> {
    pub id: &'a DeviceId,
    pub kind: DeviceKind,
    pub level: Option<Percent>,
    pub connected: bool,
    /// Меньше — важнее. `None` — без пользовательского приоритета.
    pub custom_rank: Option<u32>,
}

/// Выбирает устройство для трея.
///
/// Рассматриваются подключённые устройства с известным зарядом; если таких
/// нет — подключённые с неизвестным зарядом (трей покажет «?»). При
/// нескольких подходящих устройствах одного типа выбирается более
/// разряженное: пользователю важнее знать о том, что скоро сядет.
/// Порядок детерминирован (при равенстве — по идентификатору).
pub fn select_tray_device<'c, 'a>(
    candidates: &'c [TrayCandidate<'a>],
    priority: TrayPriority,
) -> Option<&'c TrayCandidate<'a>> {
    let with_level: Vec<&TrayCandidate> = candidates
        .iter()
        .filter(|c| c.connected && c.level.is_some())
        .collect();

    if with_level.is_empty() {
        return candidates
            .iter()
            .filter(|c| c.connected)
            .min_by(|a, b| rank_key(a).cmp(&rank_key(b)).then_with(|| a.id.cmp(b.id)));
    }

    let lowest = |pool: &[&'c TrayCandidate<'a>]| -> Option<&'c TrayCandidate<'a>> {
        pool.iter()
            .copied()
            .min_by(|a, b| a.level.cmp(&b.level).then_with(|| a.id.cmp(b.id)))
    };

    let by_kind = |pred: fn(DeviceKind) -> bool| {
        let pool: Vec<&TrayCandidate> = with_level
            .iter()
            .copied()
            .filter(|c| pred(c.kind))
            .collect();
        lowest(&pool).or_else(|| lowest(&with_level))
    };

    match priority {
        TrayPriority::Mouse => by_kind(|k| k == DeviceKind::Mouse),
        TrayPriority::Keyboard => by_kind(|k| k == DeviceKind::Keyboard),
        TrayPriority::Headphones => by_kind(DeviceKind::is_audio),
        TrayPriority::LowestBattery => lowest(&with_level),
        TrayPriority::Custom => with_level.iter().copied().min_by(|a, b| {
            rank_key(a)
                .cmp(&rank_key(b))
                .then_with(|| a.level.cmp(&b.level))
                .then_with(|| a.id.cmp(b.id))
        }),
    }
}

fn rank_key(c: &TrayCandidate) -> u32 {
    c.custom_rank.unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Transport;

    fn pct(v: u8) -> Option<Percent> {
        Some(Percent::try_from(v).unwrap())
    }

    struct Fixture {
        ids: Vec<DeviceId>,
    }

    impl Fixture {
        fn new(n: usize) -> Self {
            Fixture {
                ids: (0..n)
                    .map(|i| DeviceId::from_system_key(Transport::UsbHid, &format!("d{i}")))
                    .collect(),
            }
        }
        fn c(&self, i: usize, kind: DeviceKind, level: Option<Percent>) -> TrayCandidate<'_> {
            TrayCandidate {
                id: &self.ids[i],
                kind,
                level,
                connected: true,
                custom_rank: None,
            }
        }
    }

    #[test]
    fn empty_list_selects_nothing() {
        assert!(select_tray_device(&[], TrayPriority::Mouse).is_none());
    }

    #[test]
    fn preferred_kind_wins_over_lower_other() {
        let f = Fixture::new(2);
        let c = [
            f.c(0, DeviceKind::Keyboard, pct(10)),
            f.c(1, DeviceKind::Mouse, pct(80)),
        ];
        assert_eq!(
            select_tray_device(&c, TrayPriority::Mouse).unwrap().id,
            &f.ids[1]
        );
        assert_eq!(
            select_tray_device(&c, TrayPriority::Keyboard).unwrap().id,
            &f.ids[0]
        );
    }

    #[test]
    fn missing_kind_falls_back_to_lowest() {
        let f = Fixture::new(2);
        let c = [
            f.c(0, DeviceKind::Keyboard, pct(60)),
            f.c(1, DeviceKind::Mouse, pct(40)),
        ];
        assert_eq!(
            select_tray_device(&c, TrayPriority::Headphones).unwrap().id,
            &f.ids[1]
        );
    }

    #[test]
    fn two_mice_pick_lower_battery() {
        let f = Fixture::new(2);
        let c = [
            f.c(0, DeviceKind::Mouse, pct(70)),
            f.c(1, DeviceKind::Mouse, pct(30)),
        ];
        assert_eq!(
            select_tray_device(&c, TrayPriority::Mouse).unwrap().id,
            &f.ids[1]
        );
    }

    #[test]
    fn headset_counts_as_headphones() {
        let f = Fixture::new(2);
        let c = [
            f.c(0, DeviceKind::Mouse, pct(5)),
            f.c(1, DeviceKind::Headset, pct(90)),
        ];
        assert_eq!(
            select_tray_device(&c, TrayPriority::Headphones).unwrap().id,
            &f.ids[1]
        );
    }

    #[test]
    fn disconnected_and_unknown_are_skipped() {
        let f = Fixture::new(3);
        let mut off = f.c(0, DeviceKind::Mouse, pct(1));
        off.connected = false;
        let c = [
            off,
            f.c(1, DeviceKind::Mouse, None),
            f.c(2, DeviceKind::Mouse, pct(50)),
        ];
        assert_eq!(
            select_tray_device(&c, TrayPriority::LowestBattery)
                .unwrap()
                .id,
            &f.ids[2]
        );
    }

    #[test]
    fn only_unknown_levels_still_selects_connected() {
        let f = Fixture::new(2);
        let mut off = f.c(0, DeviceKind::Mouse, pct(10));
        off.connected = false;
        let c = [off, f.c(1, DeviceKind::Keyboard, None)];
        let s = select_tray_device(&c, TrayPriority::Mouse).unwrap();
        assert_eq!(s.id, &f.ids[1]);
        assert_eq!(s.level, None);
    }

    #[test]
    fn custom_rank_order() {
        let f = Fixture::new(3);
        let mut a = f.c(0, DeviceKind::Mouse, pct(10));
        a.custom_rank = Some(2);
        let mut b = f.c(1, DeviceKind::Keyboard, pct(90));
        b.custom_rank = Some(1);
        let c3 = f.c(2, DeviceKind::Headset, pct(5));
        let c = [a, b, c3];
        assert_eq!(
            select_tray_device(&c, TrayPriority::Custom).unwrap().id,
            &f.ids[1]
        );
    }
}
