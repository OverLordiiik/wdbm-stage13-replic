//! Фоновый поток мониторинга.
//!
//! Перечисление устройств и чтение заряда — блокирующие вызовы Windows,
//! поэтому они выполняются вне потока интерфейса, в одном потоке
//! `wdbm-worker` (без пула и без асинхронной среды выполнения).
//!
//! Что делает поток:
//! - **поиск устройств** (полное перечисление): при запуске, раз в
//!   30–60 секунд, сразу после подключения или отключения любого устройства
//!   (уведомление Windows, серия событий объединяется) и по кнопке
//!   «Обновить»;
//! - **опрос заряда** каждого устройства по его собственному сроку. Сроки
//!   вычисляет монитор в потоке интерфейса: обычный интервал из настроек,
//!   увеличенный ×2…×8 после ошибок и для отключённых устройств, ускоренный
//!   для перепроверки резкого скачка заряда. Поток только соблюдает сроки;
//! - **выход из сна**: если поток проснулся намного позже запланированного,
//!   компьютер спал. Тогда выполняются поиск и опрос всех устройств, а
//!   через 20 секунд ещё один поиск, когда Bluetooth-устройства успеют
//!   переподключиться.
//!
//! Все события одного пробуждения передаются в интерфейс одним
//! результатом, поэтому очередь событий не накапливается.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use wdbm_core::battery::PollInterval;
use wdbm_core::device::{ConnectionState, DeviceId};
use wdbm_core::schedule::PollScheduler;
use wdbm_core::source::DeviceSource;
use wdbm_core::time::Timestamp;
use wdbm_core::{log_debug, log_info, log_warn};

use crate::discovery::{covered_transports, ScanResult};

/// Пауза для объединения серии событий подключения в один поиск.
const DEBOUNCE: Duration = Duration::from_millis(1500);
/// Наибольшее ожидание объединения (если события идут непрерывно).
const DEBOUNCE_MAX: Duration = Duration::from_secs(5);
/// Опоздание пробуждения, после которого считаем, что компьютер спал.
const RESUME_SLACK_SECS: u64 = 30;
/// Повторный поиск после выхода из сна.
const RESUME_RESCAN_SECS: u64 = 20;
/// Наибольшее ожидание между пробуждениями.
const MAX_WAIT_SECS: u64 = 300;

enum Command {
    /// Обновление по запросу пользователя: поиск и опрос всех устройств.
    Refresh,
    /// Подключено или отключено устройство: поиск.
    DevicesChanged,
    /// Точные сроки следующего опроса от монитора.
    Schedule(Vec<(DeviceId, Timestamp)>),
    /// Пользователь изменил интервал опроса в настройках.
    SetInterval(PollInterval),
    Shutdown,
}

/// Управление фоновым потоком. При уничтожении поток получает команду
/// завершиться (без ожидания: идущий проход не задерживает выход).
pub struct Worker {
    tx: Sender<Command>,
}

impl Worker {
    /// Запускает поток. `deliver` вызывается в фоновом потоке после каждого
    /// пробуждения, в котором что-то было сделано; `false` означает, что
    /// получатель исчез и поток можно завершить.
    pub fn start(
        sources: Vec<Box<dyn DeviceSource>>,
        interval: PollInterval,
        deliver: impl Fn(ScanResult) -> bool + Send + 'static,
    ) -> std::io::Result<Worker> {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("wdbm-worker".into())
            .spawn(move || run(Engine::new(sources, interval), rx, deliver))?;
        Ok(Worker { tx })
    }

    /// Поиск и опрос всех устройств как можно скорее.
    pub fn request_refresh(&self) {
        let _ = self.tx.send(Command::Refresh);
    }

    /// Применяет новый интервал опроса без перезапуска.
    pub fn set_interval(&self, interval: PollInterval) {
        let _ = self.tx.send(Command::SetInterval(interval));
    }

    /// Канал для передачи сроков следующего опроса (из потока интерфейса).
    pub fn schedule_sender(&self) -> ScheduleSender {
        ScheduleSender(self.tx.clone())
    }

    /// Функция для уведомлений о подключении устройств (вызывается из
    /// любого потока).
    pub fn device_change_notifier(&self) -> impl Fn() + Send + Sync + 'static {
        let tx = self.tx.clone();
        move || {
            let _ = tx.send(Command::DevicesChanged);
        }
    }
}

/// Передаёт фоновому потоку сроки следующего опроса.
#[derive(Clone)]
pub struct ScheduleSender(Sender<Command>);

impl ScheduleSender {
    pub fn send(&self, schedule: Vec<(DeviceId, Timestamp)>) {
        if !schedule.is_empty() {
            let _ = self.0.send(Command::Schedule(schedule));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Shutdown);
    }
}

fn run(mut engine: Engine, rx: Receiver<Command>, deliver: impl Fn(ScanResult) -> bool) {
    loop {
        let now = Timestamp::now();
        if engine.check_resume(now) {
            log_info!("выход из сна: обновление всех устройств");
        }
        if let Some(result) = engine.tick(now) {
            if !deliver(result) {
                break;
            }
        }
        let wait = engine.plan_wait(Timestamp::now());
        match rx.recv_timeout(wait) {
            Ok(cmd) => {
                if !handle(&mut engine, cmd, &rx) {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    log_debug!("фоновый поток мониторинга завершён");
}

/// Обрабатывает команду. `false` — пора завершаться.
fn handle(engine: &mut Engine, cmd: Command, rx: &Receiver<Command>) -> bool {
    match cmd {
        Command::Shutdown => return false,
        Command::Refresh => engine.request_refresh(Timestamp::now()),
        Command::Schedule(list) => engine.apply_schedule(list),
        Command::SetInterval(interval) => engine.set_interval(interval, Timestamp::now()),
        Command::DevicesChanged => {
            // Объединяем серию событий: ждём паузы в DEBOUNCE.
            let started = std::time::Instant::now();
            while started.elapsed() < DEBOUNCE_MAX {
                match rx.recv_timeout(DEBOUNCE) {
                    Ok(Command::DevicesChanged) => continue,
                    Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => return false,
                    Ok(other) => {
                        if !handle(engine, other, rx) {
                            return false;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                }
            }
            log_debug!("изменился состав устройств: поиск");
            engine.devices_changed(Timestamp::now());
        }
    }
    true
}

/// Логика потока без самого потока и часов (проверяется тестами).
struct Engine {
    sources: Vec<Box<dyn DeviceSource>>,
    /// Какой источник отвечает за устройство и в каком состоянии
    /// подключения оно было при последнем поиске.
    owner: HashMap<DeviceId, (usize, ConnectionState)>,
    schedule: PollScheduler,
    base_secs: u64,
    next_discovery: Timestamp,
    extra_discovery: Option<Timestamp>,
    /// Когда поток должен был проснуться (для обнаружения сна).
    expected_wake: Option<Timestamp>,
    /// Последняя записанная в журнал ошибка каждого источника: повторяющаяся
    /// ошибка пишется один раз.
    reported: HashMap<&'static str, String>,
}

impl Engine {
    fn new(sources: Vec<Box<dyn DeviceSource>>, interval: PollInterval) -> Engine {
        Engine {
            sources,
            owner: HashMap::new(),
            schedule: PollScheduler::new(),
            base_secs: u64::from(interval.secs()),
            next_discovery: Timestamp(0),
            extra_discovery: None,
            expected_wake: None,
            reported: HashMap::new(),
        }
    }

    /// Интервал планового поиска: интервал опроса, но не чаще 30 и не реже
    /// 60 секунд (подключение замечается и раньше — по уведомлению).
    fn discovery_interval(&self) -> u64 {
        self.base_secs.clamp(30, 60)
    }

    fn request_refresh(&mut self, now: Timestamp) {
        self.next_discovery = now;
        self.schedule.reset(now);
    }

    /// Новый интервал: все устройства опрашиваются сразу, дальше монитор
    /// пришлёт сроки уже с новым интервалом. Плановый поиск — не позже
    /// нового интервала поиска.
    fn set_interval(&mut self, interval: PollInterval, now: Timestamp) {
        let secs = u64::from(interval.secs());
        if secs == self.base_secs {
            return;
        }
        log_info!("интервал опроса: {secs} с");
        self.base_secs = secs;
        self.schedule.reset(now);
        self.next_discovery = self
            .next_discovery
            .min(now.plus_secs(self.discovery_interval()));
    }

    fn devices_changed(&mut self, now: Timestamp) {
        self.next_discovery = now;
    }

    fn apply_schedule(&mut self, list: Vec<(DeviceId, Timestamp)>) {
        for (id, due) in list {
            self.schedule.set_due(&id, due);
        }
    }

    /// Проверяет, не спал ли компьютер. `true` — обнаружен выход из сна.
    fn check_resume(&mut self, now: Timestamp) -> bool {
        let Some(expected) = self.expected_wake.take() else {
            return false;
        };
        if now.secs_since(expected) <= RESUME_SLACK_SECS {
            return false;
        }
        self.request_refresh(now);
        self.extra_discovery = Some(now.plus_secs(RESUME_RESCAN_SECS));
        true
    }

    /// Сколько ждать до следующего дела; запоминает ожидаемое пробуждение.
    fn plan_wait(&mut self, now: Timestamp) -> Duration {
        let mut next = self.next_discovery;
        if let Some(extra) = self.extra_discovery {
            next = next.min(extra);
        }
        if let Some(due) = self.schedule.next_due(now) {
            next = next.min(due);
        }
        let secs = next.secs_since(now).clamp(1, MAX_WAIT_SECS);
        self.expected_wake = Some(now.plus_secs(secs));
        Duration::from_secs(secs)
    }

    /// Одно пробуждение: поиск (если пора) и опрос устройств, срок которых
    /// наступил. `None` — делать было нечего.
    fn tick(&mut self, now: Timestamp) -> Option<ScanResult> {
        let mut result = ScanResult {
            at: now,
            ..ScanResult::default()
        };
        let extra_due = self.extra_discovery.is_some_and(|t| t <= now);
        let discovered = now >= self.next_discovery || extra_due;
        if discovered {
            if extra_due {
                self.extra_discovery = None;
            }
            self.discover(now, &mut result);
            self.next_discovery = now.plus_secs(self.discovery_interval());
        }

        for id in self.schedule.due(now) {
            let Some(&(index, _)) = self.owner.get(&id) else {
                continue;
            };
            let outcome = self.sources[index].poll(&id);
            self.schedule.mark_polled(&id, now, self.base_secs);
            result.outcomes.push((id, outcome));
        }

        if !discovered && result.outcomes.is_empty() {
            return None;
        }
        log_debug!(
            "проход: поиск {}, опрошено {}, ошибок {}",
            discovered,
            result.outcomes.len(),
            result.errors.len()
        );
        Some(result)
    }

    fn discover(&mut self, now: Timestamp, result: &mut ScanResult) {
        result.discovered = true;
        let mut owner: HashMap<DeviceId, (usize, ConnectionState)> = HashMap::new();
        for (index, source) in self.sources.iter_mut().enumerate() {
            match source.discover() {
                Ok(devices) => {
                    if self.reported.remove(source.name()).is_some() {
                        log_info!("источник {}: снова работает", source.name());
                    }
                    for dev in &devices {
                        let id = &dev.info.id;
                        // Новое устройство опрашивается в этом же проходе.
                        let is_new = self.schedule.track(id, now);
                        // Известное устройство, состояние подключения которого
                        // изменилось (например, включили наушники), тоже
                        // опрашивается сразу, а не по увеличенному интервалу.
                        let changed = self
                            .owner
                            .get(id)
                            .is_some_and(|&(_, before)| before != dev.connection);
                        if !is_new && changed {
                            self.schedule.set_due(id, now);
                        }
                        owner.insert(id.clone(), (index, dev.connection));
                    }
                    result.devices.extend(devices);
                    result
                        .covered
                        .extend_from_slice(covered_transports(source.category()));
                }
                Err(e) => {
                    if self.reported.get(e.source_name) != Some(&e.message) {
                        log_warn!("источник {}: {}", e.source_name, e.message);
                        self.reported.insert(e.source_name, e.message.clone());
                    }
                    // Сбой перечисления — не повод забывать устройства
                    // источника: продолжаем опрашивать их по расписанию.
                    for (id, &(i, state)) in &self.owner {
                        if i == index {
                            owner.insert(id.clone(), (i, state));
                        }
                    }
                    result.errors.push(e);
                }
            }
        }
        let keep: Vec<DeviceId> = owner.keys().cloned().collect();
        self.schedule.retain(&keep);
        self.owner = owner;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use wdbm_core::battery::PollOutcome;
    use wdbm_core::device::{
        BatterySample, ChargeState, DeviceCategory, DeviceInfo, DeviceKind, Percent, Transport,
    };
    use wdbm_core::source::{BatteryCapability, DiscoveredDevice, SourceError, VirtualSource};

    /// Общий виртуальный источник: тест может менять его, пока им владеет
    /// поток или движок.
    #[derive(Clone)]
    struct Shared(Arc<Mutex<VirtualSource>>, Arc<Mutex<u32>>);

    impl DeviceSource for Shared {
        fn name(&self) -> &'static str {
            "virtual"
        }
        fn category(&self) -> DeviceCategory {
            DeviceCategory::UsbHid
        }
        fn discover(&mut self) -> Result<Vec<DiscoveredDevice>, SourceError> {
            self.0.lock().unwrap().discover()
        }
        fn poll(&mut self, id: &DeviceId) -> PollOutcome {
            *self.1.lock().unwrap() += 1;
            self.0.lock().unwrap().poll(id)
        }
    }

    fn mouse_id(key: &str) -> DeviceId {
        DeviceId::from_system_key(Transport::UsbHid, key)
    }

    fn add(v: &mut VirtualSource, key: &str, level: u8) {
        add_with(v, key, level, ConnectionState::Connected);
    }

    fn add_with(v: &mut VirtualSource, key: &str, level: u8, connection: ConnectionState) {
        v.add_device(
            DiscoveredDevice {
                info: DeviceInfo {
                    id: mouse_id(key),
                    transport: Transport::UsbHid,
                    kind: DeviceKind::Mouse,
                    system_name: key.into(),
                    manufacturer: None,
                    vendor_id: None,
                    product_id: None,
                },
                connection,
                capability: BatteryCapability::Readable,
            },
            [PollOutcome::Sample(BatterySample::known(
                Percent::try_from(level).unwrap(),
                ChargeState::Unknown,
            ))],
        );
    }

    fn shared_with(keys: &[&str]) -> Shared {
        let mut v = VirtualSource::new(DeviceCategory::UsbHid);
        for k in keys {
            add(&mut v, k, 70);
        }
        Shared(Arc::new(Mutex::new(v)), Arc::new(Mutex::new(0)))
    }

    fn engine(src: &Shared) -> Engine {
        Engine::new(vec![Box::new(src.clone())], PollInterval::S30)
    }

    fn polls(src: &Shared) -> u32 {
        *src.1.lock().unwrap()
    }

    #[test]
    fn first_tick_discovers_and_polls_everything() {
        let src = shared_with(&["a", "b"]);
        let mut e = engine(&src);
        let r = e.tick(Timestamp(1000)).unwrap();
        assert!(r.discovered);
        assert_eq!(r.devices.len(), 2);
        assert_eq!(r.outcomes.len(), 2);
        assert!(r.covered.contains(&Transport::UsbHid));
        assert!(r.covered.contains(&Transport::Receiver24));
    }

    #[test]
    fn interval_change_applies_without_restart() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000)).unwrap();
        // Было 30 с — стало 5 с: устройство опрашивается сразу.
        e.set_interval(PollInterval::S5, Timestamp(1002));
        let r = e.tick(Timestamp(1002)).unwrap();
        assert_eq!(r.outcomes.len(), 1);
        assert_eq!(e.base_secs, 5);
        // Без сроков от монитора следующий опрос — через новый интервал.
        assert!(e.tick(Timestamp(1006)).is_none());
        assert_eq!(e.tick(Timestamp(1007)).unwrap().outcomes.len(), 1);
        // Тот же интервал — ничего не меняется.
        e.set_interval(PollInterval::S5, Timestamp(1008));
        assert!(e.tick(Timestamp(1008)).is_none());
    }

    #[test]
    fn longer_interval_keeps_discovery_bounded() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000)).unwrap();
        e.set_interval(PollInterval::S300, Timestamp(1001));
        assert!(
            e.next_discovery <= Timestamp(1061),
            "поиск не реже раза в минуту"
        );
    }

    #[test]
    fn nothing_to_do_before_due() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000)).unwrap();
        assert!(e.tick(Timestamp(1010)).is_none());
        assert_eq!(polls(&src), 1);
    }

    #[test]
    fn poll_only_pass_has_no_coverage() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        // Поиск раз в 30 с совпадает с опросом — сдвинем срок опроса.
        e.apply_schedule(vec![(mouse_id("a"), Timestamp(1015))]);
        let r = e.tick(Timestamp(1015)).unwrap();
        assert!(!r.discovered);
        assert!(r.devices.is_empty());
        assert!(
            r.covered.is_empty(),
            "без поиска нельзя объявлять устройства пропавшими"
        );
        assert_eq!(r.outcomes.len(), 1);
    }

    #[test]
    fn monitor_schedule_controls_polling() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        // Монитор увеличил интервал после ошибок (×4).
        e.apply_schedule(vec![(mouse_id("a"), Timestamp(1120))]);
        // Поиск в 1030 и 1060, 1090: устройство известно — не опрашивается.
        for t in [1030, 1060, 1090] {
            let r = e.tick(Timestamp(t)).unwrap();
            assert!(r.outcomes.is_empty(), "t={t}");
        }
        let r = e.tick(Timestamp(1120)).unwrap();
        assert_eq!(r.outcomes.len(), 1);
    }

    #[test]
    fn new_device_is_polled_on_discovery() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        add(&mut src.0.lock().unwrap(), "b", 50);
        e.devices_changed(Timestamp(1005));
        let r = e.tick(Timestamp(1005)).unwrap();
        assert_eq!(r.devices.len(), 2);
        assert_eq!(r.outcomes.len(), 1);
        assert_eq!(r.outcomes[0].0, mouse_id("b"));
    }

    #[test]
    fn unplugged_device_is_forgotten() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        src.0.lock().unwrap().unplug(&mouse_id("a"));
        e.devices_changed(Timestamp(1002));
        let r = e.tick(Timestamp(1002)).unwrap();
        assert!(r.devices.is_empty());
        assert!(e.schedule.is_empty());
        assert!(e.owner.is_empty());
    }

    #[test]
    fn failed_discovery_keeps_polling_known_devices() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        src.0.lock().unwrap().fail_next_discovery("boom");
        let r = e.tick(Timestamp(1030)).unwrap();
        assert_eq!(r.errors.len(), 1);
        assert!(r.covered.is_empty());
        assert_eq!(r.outcomes.len(), 1, "устройство всё ещё опрашивается");
        assert_eq!(e.owner.len(), 1);
    }

    #[test]
    fn refresh_polls_everything_now() {
        let src = shared_with(&["a", "b"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        e.request_refresh(Timestamp(1003));
        let r = e.tick(Timestamp(1003)).unwrap();
        assert_eq!(r.devices.len(), 2);
        assert_eq!(r.outcomes.len(), 2);
    }

    #[test]
    fn resume_from_sleep_is_detected_and_rescans_later() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        let wait = e.plan_wait(Timestamp(1000));
        assert_eq!(wait, Duration::from_secs(30));
        // Проснулись через 2 часа вместо 30 секунд.
        let woke = Timestamp(1000 + 7200);
        assert!(e.check_resume(woke));
        let r = e.tick(woke).unwrap();
        assert_eq!(r.outcomes.len(), 1);
        assert!(!r.covered.is_empty());
        // Повторный поиск через 20 секунд.
        assert_eq!(e.plan_wait(woke), Duration::from_secs(RESUME_RESCAN_SECS));
        let r = e.tick(woke.plus_secs(RESUME_RESCAN_SECS)).unwrap();
        assert!(!r.covered.is_empty());
        assert_eq!(e.extra_discovery, None);
    }

    #[test]
    fn normal_wakeup_is_not_resume() {
        let src = shared_with(&["a"]);
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        e.plan_wait(Timestamp(1000));
        assert!(!e.check_resume(Timestamp(1031)));
    }

    #[test]
    fn wait_is_bounded() {
        let src = shared_with(&[]);
        let mut e = Engine::new(vec![Box::new(src.clone())], PollInterval::S300);
        e.tick(Timestamp(1000));
        let w = e.plan_wait(Timestamp(1000));
        assert!(w <= Duration::from_secs(MAX_WAIT_SECS));
        assert!(w >= Duration::from_secs(1));
        assert_eq!(w, Duration::from_secs(60), "поиск не реже раза в минуту");
    }

    #[test]
    fn worker_thread_scans_on_start_and_on_refresh() {
        let src = shared_with(&["a"]);
        let (done_tx, done_rx) = mpsc::channel();
        let worker = Worker::start(vec![Box::new(src.clone())], PollInterval::S300, move |r| {
            let _ = done_tx.send(r.outcomes.len());
            true
        })
        .unwrap();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        worker.request_refresh();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        let notify = worker.device_change_notifier();
        notify();
        notify();
        // Серия уведомлений — один поиск (после паузы объединения).
        let r = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(
            r, 0,
            "известное устройство при поиске не опрашивается повторно"
        );
        assert!(done_rx.recv_timeout(Duration::from_millis(2500)).is_err());
        drop(worker);
    }

    #[test]
    fn reconnected_device_is_polled_at_discovery_despite_backoff() {
        let src = shared_with(&[]);
        add_with(
            &mut src.0.lock().unwrap(),
            "phones",
            60,
            ConnectionState::Disconnected,
        );
        let mut e = engine(&src);
        e.tick(Timestamp(1000));
        // Отключено: монитор увеличил интервал до 240 с.
        e.apply_schedule(vec![(mouse_id("phones"), Timestamp(1240))]);
        assert!(e.tick(Timestamp(1030)).unwrap().outcomes.is_empty());
        // Наушники включили: поиск видит «подключено» и сразу опрашивает.
        add_with(
            &mut src.0.lock().unwrap(),
            "phones",
            60,
            ConnectionState::Connected,
        );
        e.devices_changed(Timestamp(1040));
        let r = e.tick(Timestamp(1040)).unwrap();
        assert_eq!(r.outcomes.len(), 1);
        assert_eq!(r.outcomes[0].0, mouse_id("phones"));
    }
}
