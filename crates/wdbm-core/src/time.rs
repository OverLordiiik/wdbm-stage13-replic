//! Абстракция времени. Монитор работает с `Timestamp` (секунды Unix),
//! чтобы тесты могли подставлять искусственное время.

use std::time::{SystemTime, UNIX_EPOCH};

/// Момент времени в секундах от эпохи Unix (по умолчанию — сама эпоха).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Timestamp(pub u64);

impl Timestamp {
    pub fn now() -> Self {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Timestamp(secs)
    }

    /// Сколько секунд прошло от `earlier` до `self` (0, если часы ушли назад).
    pub fn secs_since(self, earlier: Timestamp) -> u64 {
        self.0.saturating_sub(earlier.0)
    }

    pub fn plus_secs(self, secs: u64) -> Timestamp {
        Timestamp(self.0.saturating_add(secs))
    }

    /// Время в формате `ЧЧ:ММ:СС` (UTC со смещением `offset_secs`).
    pub fn format_hms(self, offset_secs: i64) -> String {
        let t = (self.0 as i64 + offset_secs).rem_euclid(86_400);
        format!("{:02}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60)
    }

    /// Дата и время в формате `ГГГГ-ММ-ДД ЧЧ:ММ` (ISO 8601, понятен на всех
    /// языках интерфейса).
    pub fn format_date_hm(self, offset_secs: i64) -> String {
        let local = self.0 as i64 + offset_secs;
        let days = local.div_euclid(86_400);
        let t = local.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", t / 3600, (t / 60) % 60)
    }
}

/// Номер дня от 1970-01-01 → (год, месяц, день) по григорианскому
/// календарю (алгоритм Г. Хиннанта).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Источник текущего времени.
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

/// Системные часы.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secs_since_never_negative() {
        assert_eq!(Timestamp(10).secs_since(Timestamp(20)), 0);
        assert_eq!(Timestamp(20).secs_since(Timestamp(10)), 10);
    }

    #[test]
    fn format_hms_wraps_day() {
        assert_eq!(Timestamp(3_661).format_hms(0), "01:01:01");
        assert_eq!(Timestamp(0).format_hms(8 * 3600), "08:00:00");
        assert_eq!(Timestamp(0).format_hms(-3600), "23:00:00");
    }

    #[test]
    fn format_date_hm_known_dates() {
        assert_eq!(Timestamp(0).format_date_hm(0), "1970-01-01 00:00");
        // 2026-11-30 06:20 UTC = 14:20 в Иркутске (UTC+8).
        assert_eq!(
            Timestamp(1_796_019_600).format_date_hm(8 * 3600),
            "2026-11-30 14:20"
        );
        // Високосный день и переход года.
        assert_eq!(Timestamp(951_782_400).format_date_hm(0), "2000-02-29 00:00");
        assert_eq!(
            Timestamp(1_767_225_599).format_date_hm(0),
            "2025-12-31 23:59"
        );
        assert_eq!(Timestamp(0).format_date_hm(-60), "1969-12-31 23:59");
    }
}
