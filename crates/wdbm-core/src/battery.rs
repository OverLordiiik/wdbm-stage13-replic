//! Монитор аккумуляторов.
//!
//! Монитор не опрашивает устройства сам: он принимает результаты опроса
//! ([`PollOutcome`]) от источников данных и ведёт по каждому устройству
//! состояние — последнее достоверное показание, ошибки, подключение,
//! проверку резких скачков. Планирование опроса (таймер, Tokio) живёт в
//! приложении; здесь — только детерминированная логика, которую можно
//! полностью покрыть тестами.
//!
//! Правила из ТЗ:
//! - ошибка чтения никогда не записывает 0% и не стирает последнее показание;
//! - резкий скачок проверяется повторным чтением, а не отбрасывается молча:
//!   на время проверки показывается прежнее значение, а причина фиксируется в
//!   диагностике; проверка ограничена несколькими опросами;
//! - повторные ошибки и отсутствие устройства увеличивают интервал опроса
//!   (без бесконечных частых переподключений).

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::device::{
    BatterySample, ChargeState, ConnectionState, DeviceId, DeviceInfo, DisplayState, Percent,
    ValidReading,
};
use crate::time::Timestamp;

// ---------------------------------------------------------------------------
// Интервал опроса
// ---------------------------------------------------------------------------

/// Допустимые интервалы опроса (ТЗ, раздел 6). По умолчанию — 30 секунд.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(from = "u32", into = "u32"))]
pub enum PollInterval {
    S5,
    S10,
    S15,
    #[default]
    S30,
    S60,
    S120,
    S300,
}

impl PollInterval {
    pub const ALL: [PollInterval; 7] = [
        PollInterval::S5,
        PollInterval::S10,
        PollInterval::S15,
        PollInterval::S30,
        PollInterval::S60,
        PollInterval::S120,
        PollInterval::S300,
    ];

    pub fn secs(self) -> u32 {
        match self {
            PollInterval::S5 => 5,
            PollInterval::S10 => 10,
            PollInterval::S15 => 15,
            PollInterval::S30 => 30,
            PollInterval::S60 => 60,
            PollInterval::S120 => 120,
            PollInterval::S300 => 300,
        }
    }

    /// Ближайший допустимый интервал (для повреждённых или старых настроек).
    pub fn nearest(secs: u32) -> PollInterval {
        *Self::ALL
            .iter()
            .min_by_key(|i| i.secs().abs_diff(secs))
            .expect("список интервалов не пуст")
    }
}

impl From<u32> for PollInterval {
    fn from(secs: u32) -> Self {
        PollInterval::nearest(secs)
    }
}

impl From<PollInterval> for u32 {
    fn from(i: PollInterval) -> u32 {
        i.secs()
    }
}

// ---------------------------------------------------------------------------
// Результат опроса
// ---------------------------------------------------------------------------

/// Вид ошибки чтения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadErrorKind {
    /// Устройство не ответило вовремя.
    Timeout,
    /// Нет доступа к интерфейсу (занят или запрещён системой).
    AccessDenied,
    /// Интерфейс занят официальным ПО производителя — опрос отложен.
    Busy,
    /// Ответ не соответствует протоколу.
    Protocol,
    /// Ошибка ввода-вывода / системного API.
    Io,
}

/// Ошибка чтения аккумулятора с понятным сообщением.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadError {
    pub kind: ReadErrorKind,
    pub message: String,
}

impl ReadError {
    pub fn new(kind: ReadErrorKind, message: impl Into<String>) -> Self {
        ReadError {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ReadError {}

/// Результат одного опроса устройства источником данных.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    /// Устройство на связи и ответило.
    Sample(BatterySample),
    /// Устройство не найдено в системе / не подключено.
    NotPresent,
    /// Устройство известно, но не отвечает (сон, вне зоны действия).
    Asleep,
    /// Устройство на связи, но чтение не удалось.
    Error(ReadError),
}

/// Что изменилось после применения результата опроса.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Показание принято как достоверное.
    Accepted(ValidReading),
    /// Резкий скачок: ждём подтверждения, показываем прежнее значение.
    JumpPending {
        previous: Percent,
        candidate: Percent,
    },
    /// Устройство на связи, но уровень заряда не сообщает.
    LevelUnknown,
    /// Устройство отключилось или уснуло.
    Unavailable(ConnectionState),
    /// Ошибка чтения; последнее достоверное показание сохранено.
    Failed(ReadError),
    /// Устройство не зарегистрировано в мониторе.
    UnknownDevice,
}

// ---------------------------------------------------------------------------
// Настройки проверки достоверности
// ---------------------------------------------------------------------------

/// Параметры проверки показаний.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorConfig {
    /// Изменение (в п.п.), начиная с которого скачок считается подозрительным.
    pub jump_threshold: u8,
    /// Скачок подозрителен только если с прошлого показания прошло меньше
    /// этого времени: за час мышь вполне может разрядиться на 30%.
    pub jump_window_secs: u64,
    /// Допуск, при котором повторное чтение подтверждает скачок.
    pub confirm_tolerance: u8,
    /// Сколько неподтверждённых чтений допускается, прежде чем принять новое
    /// значение безусловно (проверка не должна блокировать данные навсегда).
    pub max_pending_reads: u8,
    /// После скольких ошибок подряд показывать состояние «Ошибка чтения».
    pub errors_before_error_state: u32,
    /// Максимальный множитель интервала опроса при повторных сбоях.
    pub max_backoff_factor: u32,
    /// Размер журнала диагностических событий на устройство.
    pub diagnostics_capacity: usize,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        MonitorConfig {
            jump_threshold: 25,
            jump_window_secs: 15 * 60,
            confirm_tolerance: 5,
            max_pending_reads: 2,
            errors_before_error_state: 3,
            max_backoff_factor: 8,
            diagnostics_capacity: 16,
        }
    }
}

// ---------------------------------------------------------------------------
// Состояние устройства
// ---------------------------------------------------------------------------

/// Диагностическое событие (ограниченный журнал на устройство).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticEvent {
    pub at: Timestamp,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingJump {
    level: Percent,
    charge: ChargeState,
    reads: u8,
}

/// Состояние одного устройства в мониторе.
#[derive(Debug, Clone)]
pub struct DeviceMonitorState {
    pub info: DeviceInfo,
    connection: ConnectionState,
    last_valid: Option<ValidReading>,
    /// Последнее сообщённое состояние зарядки (даже если уровень неизвестен).
    charge: ChargeState,
    /// Последний успешный опрос сообщил уровень заряда.
    level_reported: bool,
    last_success: Option<Timestamp>,
    last_attempt: Option<Timestamp>,
    last_error: Option<ReadError>,
    consecutive_failures: u32,
    consecutive_absent: u32,
    reconnected: bool,
    pending: Option<PendingJump>,
    diagnostics: VecDeque<DiagnosticEvent>,
    errors_before_error_state: u32,
}

impl DeviceMonitorState {
    fn new(info: DeviceInfo, cfg: &MonitorConfig) -> Self {
        DeviceMonitorState {
            info,
            connection: ConnectionState::Disconnected,
            last_valid: None,
            charge: ChargeState::Unknown,
            level_reported: false,
            last_success: None,
            last_attempt: None,
            last_error: None,
            consecutive_failures: 0,
            consecutive_absent: 0,
            reconnected: false,
            pending: None,
            diagnostics: VecDeque::with_capacity(cfg.diagnostics_capacity),
            errors_before_error_state: cfg.errors_before_error_state,
        }
    }

    pub fn connection(&self) -> ConnectionState {
        self.connection
    }

    /// Последнее достоверное показание (может быть устаревшим, если
    /// устройство отключено — см. [`Self::is_stale`]).
    pub fn last_valid(&self) -> Option<ValidReading> {
        self.last_valid
    }

    pub fn charge(&self) -> ChargeState {
        self.charge
    }

    pub fn last_success(&self) -> Option<Timestamp> {
        self.last_success
    }

    pub fn last_attempt(&self) -> Option<Timestamp> {
        self.last_attempt
    }

    pub fn last_error(&self) -> Option<&ReadError> {
        self.last_error.as_ref()
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    pub fn diagnostics(&self) -> impl Iterator<Item = &DiagnosticEvent> {
        self.diagnostics.iter()
    }

    /// Ждёт ли монитор подтверждения резкого скачка.
    pub fn pending_candidate(&self) -> Option<Percent> {
        self.pending.map(|p| p.level)
    }

    /// Показание не отражает текущее состояние (устройство не на связи или
    /// последние опросы неудачны).
    pub fn is_stale(&self) -> bool {
        self.connection != ConnectionState::Connected
            || self.consecutive_failures > 0
            || !self.level_reported
    }

    /// Уровень для отображения: последний достоверный, если он есть.
    /// Неизвестный уровень — `None`, никогда не 0%.
    pub fn displayed_level(&self) -> Option<Percent> {
        self.last_valid.map(|r| r.level)
    }

    /// Состояние карточки.
    pub fn display_state(&self) -> DisplayState {
        match self.connection {
            ConnectionState::Disconnected => DisplayState::Disconnected,
            ConnectionState::Asleep => DisplayState::Asleep,
            ConnectionState::Connected => {
                if self.consecutive_failures >= self.errors_before_error_state {
                    DisplayState::ReadError
                } else if self.charge == ChargeState::Full {
                    DisplayState::Full
                } else if self.charge == ChargeState::Charging {
                    DisplayState::Charging
                } else if !self.level_reported || self.last_valid.is_none() {
                    DisplayState::UnknownLevel
                } else {
                    DisplayState::Connected
                }
            }
        }
    }

    fn push_diag(&mut self, at: Timestamp, message: String, capacity: usize) {
        if capacity == 0 {
            return;
        }
        while self.diagnostics.len() >= capacity {
            self.diagnostics.pop_front();
        }
        self.diagnostics.push_back(DiagnosticEvent { at, message });
    }
}

// ---------------------------------------------------------------------------
// Монитор
// ---------------------------------------------------------------------------

/// Монитор аккумуляторов всех устройств.
#[derive(Debug, Default)]
pub struct BatteryMonitor {
    cfg: MonitorConfig,
    devices: BTreeMap<DeviceId, DeviceMonitorState>,
}

impl BatteryMonitor {
    pub fn new(cfg: MonitorConfig) -> Self {
        BatteryMonitor {
            cfg,
            devices: BTreeMap::new(),
        }
    }

    pub fn config(&self) -> &MonitorConfig {
        &self.cfg
    }

    /// Регистрирует устройство или обновляет его статическую информацию,
    /// сохраняя накопленное состояние.
    pub fn upsert_device(&mut self, info: DeviceInfo) {
        match self.devices.get_mut(&info.id) {
            Some(state) => state.info = info,
            None => {
                let state = DeviceMonitorState::new(info.clone(), &self.cfg);
                self.devices.insert(info.id, state);
            }
        }
    }

    /// Удаляет устройство из мониторинга.
    pub fn remove_device(&mut self, id: &DeviceId) -> bool {
        self.devices.remove(id).is_some()
    }

    pub fn get(&self, id: &DeviceId) -> Option<&DeviceMonitorState> {
        self.devices.get(id)
    }

    pub fn devices(&self) -> impl Iterator<Item = &DeviceMonitorState> {
        self.devices.values()
    }

    pub fn len(&self) -> usize {
        self.devices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Восстанавливает последнее достоверное показание из настроек
    /// (устройство остаётся «отключённым» до первого опроса).
    pub fn restore_last_valid(&mut self, id: &DeviceId, reading: ValidReading) -> bool {
        match self.devices.get_mut(id) {
            Some(state) => {
                state.last_valid = Some(reading);
                state.charge = reading.charge;
                true
            }
            None => false,
        }
    }

    /// Применяет результат опроса.
    pub fn apply(&mut self, id: &DeviceId, outcome: PollOutcome, now: Timestamp) -> Change {
        let cfg = self.cfg;
        let Some(state) = self.devices.get_mut(id) else {
            return Change::UnknownDevice;
        };
        state.last_attempt = Some(now);

        match outcome {
            PollOutcome::NotPresent | PollOutcome::Asleep => {
                let new_conn = if outcome == PollOutcome::Asleep {
                    ConnectionState::Asleep
                } else {
                    ConnectionState::Disconnected
                };
                if state.connection != new_conn {
                    state.push_diag(
                        now,
                        format!("подключение: {:?} → {:?}", state.connection, new_conn),
                        cfg.diagnostics_capacity,
                    );
                }
                state.connection = new_conn;
                state.consecutive_absent = state.consecutive_absent.saturating_add(1);
                state.consecutive_failures = 0;
                state.pending = None;
                Change::Unavailable(new_conn)
            }

            PollOutcome::Error(err) => {
                Self::mark_connected(state, now, &cfg);
                state.consecutive_failures = state.consecutive_failures.saturating_add(1);
                state.push_diag(
                    now,
                    format!("ошибка чтения: {err}"),
                    cfg.diagnostics_capacity,
                );
                state.last_error = Some(err.clone());
                // Последнее достоверное показание НЕ трогаем: никаких 0%.
                Change::Failed(err)
            }

            PollOutcome::Sample(sample) => {
                Self::mark_connected(state, now, &cfg);
                state.consecutive_failures = 0;
                state.last_success = Some(now);
                state.charge = sample.charge;

                match sample.level {
                    None => {
                        state.level_reported = false;
                        state.pending = None;
                        Change::LevelUnknown
                    }
                    Some(level) => {
                        state.level_reported = true;
                        Self::apply_level(state, level, sample.charge, now, &cfg)
                    }
                }
            }
        }
    }

    fn mark_connected(state: &mut DeviceMonitorState, now: Timestamp, cfg: &MonitorConfig) {
        if state.connection != ConnectionState::Connected {
            state.push_diag(
                now,
                format!("подключение: {:?} → Connected", state.connection),
                cfg.diagnostics_capacity,
            );
            state.connection = ConnectionState::Connected;
            state.reconnected = true;
        }
        state.consecutive_absent = 0;
    }

    fn apply_level(
        state: &mut DeviceMonitorState,
        level: Percent,
        charge: ChargeState,
        now: Timestamp,
        cfg: &MonitorConfig,
    ) -> Change {
        let accept = |state: &mut DeviceMonitorState| {
            let reading = ValidReading {
                level,
                charge,
                at: now,
            };
            state.last_valid = Some(reading);
            state.pending = None;
            state.reconnected = false;
            Change::Accepted(reading)
        };

        let Some(prev) = state.last_valid else {
            return accept(state);
        };

        let diff = level.abs_diff(prev.level);
        let plausible = diff < cfg.jump_threshold
            || now.secs_since(prev.at) > cfg.jump_window_secs
            // На зарядке уровень растёт.
            || (charge.on_power() && level > prev.level)
            // При подключении/отключении питания контроллер часто пересчитывает заряд.
            || charge.on_power() != prev.charge.on_power()
            // После переподключения старое значение не опорное.
            || state.reconnected;

        if plausible {
            return accept(state);
        }

        match state.pending {
            Some(p) if p.level.abs_diff(level) <= cfg.confirm_tolerance => {
                state.push_diag(
                    now,
                    format!(
                        "скачок {} → {} подтверждён повторным чтением",
                        prev.level, level
                    ),
                    cfg.diagnostics_capacity,
                );
                accept(state)
            }
            Some(p) if p.reads >= cfg.max_pending_reads => {
                state.push_diag(
                    now,
                    format!(
                        "показания нестабильны ({} → {} → {}); принято последнее",
                        prev.level, p.level, level
                    ),
                    cfg.diagnostics_capacity,
                );
                accept(state)
            }
            Some(p) => {
                state.pending = Some(PendingJump {
                    level,
                    charge,
                    reads: p.reads.saturating_add(1),
                });
                Change::JumpPending {
                    previous: prev.level,
                    candidate: level,
                }
            }
            None => {
                state.push_diag(
                    now,
                    format!(
                        "резкий скачок {} → {} за {} с; ожидается подтверждение",
                        prev.level,
                        level,
                        now.secs_since(prev.at)
                    ),
                    cfg.diagnostics_capacity,
                );
                state.pending = Some(PendingJump {
                    level,
                    charge,
                    reads: 1,
                });
                Change::JumpPending {
                    previous: prev.level,
                    candidate: level,
                }
            }
        }
    }

    /// Задержка до следующего опроса устройства (в секундах).
    ///
    /// При повторных ошибках или отсутствии устройства интервал растёт
    /// экспоненциально до `max_backoff_factor`, чтобы не создавать бесконечные
    /// частые попытки переподключения. При ожидании подтверждения скачка
    /// повторное чтение выполняется быстрее (но не чаще 5 секунд).
    pub fn next_poll_delay(&self, id: &DeviceId, base: PollInterval) -> u64 {
        let base_secs = u64::from(base.secs());
        let Some(state) = self.devices.get(id) else {
            return base_secs;
        };
        if state.pending.is_some() {
            return (base_secs / 3).max(5);
        }
        let misses = state.consecutive_failures.max(state.consecutive_absent);
        if misses <= 1 {
            return base_secs;
        }
        let factor = 1u32
            .checked_shl(misses - 1)
            .unwrap_or(u32::MAX)
            .min(self.cfg.max_backoff_factor.max(1));
        base_secs.saturating_mul(u64::from(factor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{DeviceKind, Transport};

    fn info(key: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::from_system_key(Transport::BluetoothLe, key),
            transport: Transport::BluetoothLe,
            kind: DeviceKind::Mouse,
            system_name: format!("Mouse {key}"),
            manufacturer: None,
            vendor_id: None,
            product_id: None,
        }
    }

    fn pct(v: u8) -> Percent {
        Percent::try_from(v).unwrap()
    }

    fn sample(v: u8) -> PollOutcome {
        PollOutcome::Sample(BatterySample::known(pct(v), ChargeState::Discharging))
    }

    fn monitor_with(key: &str) -> (BatteryMonitor, DeviceId) {
        let mut m = BatteryMonitor::new(MonitorConfig::default());
        let i = info(key);
        let id = i.id.clone();
        m.upsert_device(i);
        (m, id)
    }

    #[test]
    fn interval_default_and_snapping() {
        assert_eq!(PollInterval::default().secs(), 30);
        assert_eq!(PollInterval::nearest(0), PollInterval::S5);
        assert_eq!(PollInterval::nearest(29), PollInterval::S30);
        assert_eq!(PollInterval::nearest(100_000), PollInterval::S300);
        for i in PollInterval::ALL {
            assert_eq!(PollInterval::from(i.secs()), i);
        }
    }

    #[test]
    fn first_reading_is_accepted() {
        let (mut m, id) = monitor_with("a");
        let c = m.apply(&id, sample(80), Timestamp(100));
        assert!(matches!(c, Change::Accepted(r) if r.level == pct(80)));
        let s = m.get(&id).unwrap();
        assert_eq!(s.display_state(), DisplayState::Connected);
        assert_eq!(s.last_success(), Some(Timestamp(100)));
    }

    #[test]
    fn read_error_keeps_last_valid_and_never_writes_zero() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(64), Timestamp(100));
        for t in 1..=5 {
            let c = m.apply(
                &id,
                PollOutcome::Error(ReadError::new(ReadErrorKind::Timeout, "нет ответа")),
                Timestamp(100 + t * 30),
            );
            assert!(matches!(c, Change::Failed(_)));
        }
        let s = m.get(&id).unwrap();
        assert_eq!(s.displayed_level(), Some(pct(64)));
        assert_eq!(s.display_state(), DisplayState::ReadError);
        assert!(s.is_stale());
        assert_eq!(s.last_success(), Some(Timestamp(100)));
        assert!(s.last_error().is_some());
    }

    #[test]
    fn single_error_does_not_switch_to_error_state() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(64), Timestamp(100));
        m.apply(
            &id,
            PollOutcome::Error(ReadError::new(ReadErrorKind::Io, "сбой")),
            Timestamp(130),
        );
        assert_eq!(m.get(&id).unwrap().display_state(), DisplayState::Connected);
    }

    #[test]
    fn error_without_any_reading_is_unknown_not_zero() {
        let (mut m, id) = monitor_with("a");
        m.apply(
            &id,
            PollOutcome::Error(ReadError::new(ReadErrorKind::Io, "сбой")),
            Timestamp(10),
        );
        let s = m.get(&id).unwrap();
        assert_eq!(s.displayed_level(), None);
        assert_eq!(s.display_state(), DisplayState::UnknownLevel);
    }

    #[test]
    fn unknown_level_state() {
        let (mut m, id) = monitor_with("a");
        let c = m.apply(
            &id,
            PollOutcome::Sample(BatterySample::unknown_level(ChargeState::Unknown)),
            Timestamp(10),
        );
        assert_eq!(c, Change::LevelUnknown);
        let s = m.get(&id).unwrap();
        assert_eq!(s.displayed_level(), None);
        assert_eq!(s.display_state(), DisplayState::UnknownLevel);
    }

    #[test]
    fn disconnect_and_reconnect() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(70), Timestamp(100));
        assert_eq!(
            m.apply(&id, PollOutcome::NotPresent, Timestamp(130)),
            Change::Unavailable(ConnectionState::Disconnected)
        );
        let s = m.get(&id).unwrap();
        assert_eq!(s.display_state(), DisplayState::Disconnected);
        assert_eq!(
            s.displayed_level(),
            Some(pct(70)),
            "последнее показание сохраняется"
        );
        assert!(s.is_stale());

        // Переподключение с сильно другим значением принимается сразу:
        // старое показание после разрыва не является опорным.
        let c = m.apply(&id, sample(20), Timestamp(160));
        assert!(matches!(c, Change::Accepted(r) if r.level == pct(20)));
        assert_eq!(m.get(&id).unwrap().display_state(), DisplayState::Connected);
    }

    #[test]
    fn asleep_state() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(70), Timestamp(100));
        m.apply(&id, PollOutcome::Asleep, Timestamp(130));
        assert_eq!(m.get(&id).unwrap().display_state(), DisplayState::Asleep);
    }

    #[test]
    fn charging_and_full_states() {
        let (mut m, id) = monitor_with("a");
        m.apply(
            &id,
            PollOutcome::Sample(BatterySample::known(pct(50), ChargeState::Charging)),
            Timestamp(10),
        );
        assert_eq!(m.get(&id).unwrap().display_state(), DisplayState::Charging);
        m.apply(
            &id,
            PollOutcome::Sample(BatterySample::known(pct(100), ChargeState::Full)),
            Timestamp(40),
        );
        assert_eq!(m.get(&id).unwrap().display_state(), DisplayState::Full);
        assert_eq!(m.get(&id).unwrap().displayed_level(), Some(pct(100)));
    }

    #[test]
    fn suspicious_jump_is_confirmed_by_second_read() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(90), Timestamp(100));
        let c = m.apply(&id, sample(30), Timestamp(130));
        assert_eq!(
            c,
            Change::JumpPending {
                previous: pct(90),
                candidate: pct(30)
            }
        );
        let s = m.get(&id).unwrap();
        assert_eq!(s.displayed_level(), Some(pct(90)));
        assert_eq!(s.pending_candidate(), Some(pct(30)));
        assert!(s.diagnostics().any(|d| d.message.contains("скачок")));

        let c = m.apply(&id, sample(32), Timestamp(140));
        assert!(matches!(c, Change::Accepted(r) if r.level == pct(32)));
        assert!(m.get(&id).unwrap().pending_candidate().is_none());
    }

    #[test]
    fn single_glitch_is_discarded_with_diagnostic_reason() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(90), Timestamp(100));
        m.apply(&id, sample(5), Timestamp(130));
        // Следующее чтение вернулось к норме: оно правдоподобно относительно
        // опорного значения и принимается, выброс 5% не попадает в данные.
        let c = m.apply(&id, sample(89), Timestamp(160));
        assert!(matches!(c, Change::Accepted(r) if r.level == pct(89)));
        let s = m.get(&id).unwrap();
        assert!(s.diagnostics().any(|d| d.message.contains("90% → 5%")));
    }

    #[test]
    fn unstable_readings_are_accepted_after_limit() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(90), Timestamp(100));
        assert!(matches!(
            m.apply(&id, sample(30), Timestamp(110)),
            Change::JumpPending { .. }
        ));
        assert!(matches!(
            m.apply(&id, sample(50), Timestamp(120)),
            Change::JumpPending { .. }
        ));
        // Лимит неподтверждённых чтений исчерпан: новое значение принимается.
        let c = m.apply(&id, sample(40), Timestamp(130));
        assert!(matches!(c, Change::Accepted(r) if r.level == pct(40)));
    }

    #[test]
    fn large_change_after_long_gap_is_plausible() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(90), Timestamp(0));
        let c = m.apply(&id, sample(40), Timestamp(2 * 3600));
        assert!(matches!(c, Change::Accepted(_)));
    }

    #[test]
    fn rising_while_charging_is_plausible() {
        let (mut m, id) = monitor_with("a");
        m.apply(
            &id,
            PollOutcome::Sample(BatterySample::known(pct(20), ChargeState::Charging)),
            Timestamp(0),
        );
        let c = m.apply(
            &id,
            PollOutcome::Sample(BatterySample::known(pct(60), ChargeState::Charging)),
            Timestamp(30),
        );
        assert!(matches!(c, Change::Accepted(_)));
    }

    #[test]
    fn identical_models_do_not_mix() {
        let mut m = BatteryMonitor::new(MonitorConfig::default());
        let a = info("unit-1");
        let b = info("unit-2");
        let (ida, idb) = (a.id.clone(), b.id.clone());
        m.upsert_device(a);
        m.upsert_device(b);
        m.apply(&ida, sample(10), Timestamp(1));
        m.apply(&idb, sample(95), Timestamp(1));
        assert_eq!(m.get(&ida).unwrap().displayed_level(), Some(pct(10)));
        assert_eq!(m.get(&idb).unwrap().displayed_level(), Some(pct(95)));
    }

    #[test]
    fn unknown_device_is_reported() {
        let mut m = BatteryMonitor::new(MonitorConfig::default());
        let id = DeviceId::from_system_key(Transport::UsbHid, "missing");
        assert_eq!(
            m.apply(&id, sample(50), Timestamp(0)),
            Change::UnknownDevice
        );
    }

    #[test]
    fn backoff_grows_and_is_capped() {
        let (mut m, id) = monitor_with("a");
        let base = PollInterval::S30;
        assert_eq!(m.next_poll_delay(&id, base), 30);
        let mut delays = Vec::new();
        for t in 0..6 {
            m.apply(&id, PollOutcome::NotPresent, Timestamp(t));
            delays.push(m.next_poll_delay(&id, base));
        }
        assert_eq!(delays, vec![30, 60, 120, 240, 240, 240]);
        m.apply(&id, sample(50), Timestamp(10));
        assert_eq!(m.next_poll_delay(&id, base), 30);
    }

    #[test]
    fn pending_jump_rechecks_sooner() {
        let (mut m, id) = monitor_with("a");
        m.apply(&id, sample(90), Timestamp(0));
        m.apply(&id, sample(10), Timestamp(30));
        assert_eq!(m.next_poll_delay(&id, PollInterval::S30), 10);
        assert_eq!(m.next_poll_delay(&id, PollInterval::S5), 5);
    }

    #[test]
    fn diagnostics_are_bounded() {
        let (mut m, id) = monitor_with("a");
        for t in 0..100 {
            m.apply(
                &id,
                PollOutcome::Error(ReadError::new(ReadErrorKind::Io, "x")),
                Timestamp(t),
            );
        }
        let cap = m.config().diagnostics_capacity;
        assert_eq!(m.get(&id).unwrap().diagnostics().count(), cap);
    }

    #[test]
    fn restore_and_remove() {
        let (mut m, id) = monitor_with("a");
        let r = ValidReading {
            level: pct(55),
            charge: ChargeState::Discharging,
            at: Timestamp(5),
        };
        assert!(m.restore_last_valid(&id, r));
        let s = m.get(&id).unwrap();
        assert_eq!(s.displayed_level(), Some(pct(55)));
        assert_eq!(s.display_state(), DisplayState::Disconnected);
        assert!(m.remove_device(&id));
        assert!(m.is_empty());
    }
}
