//! Жизненный цикл приложения (модуль app).
//!
//! Порядок запуска:
//! 1. каталоги данных и журнал;
//! 2. загрузка настроек (с восстановлением из резервной копии при повреждении);
//! 3. выбор языка;
//! 4. единственный экземпляр: повторный запуск просит уже работающую
//!    программу показать окно и завершается;
//! 5. регистрация сохранённых устройств в мониторе (последние достоверные
//!    показания помечаются как устаревшие);
//! 6. главное окно и значок в трее;
//! 7. цикл событий работает, пока пользователь не выберет «Выход» в трее —
//!    закрытие окна только скрывает его (если включено «сворачивать при
//!    закрытии» и трей доступен).
//!
//! Окно настроек ([`crate::settings_ui`]) применяет изменения сразу: тема,
//! язык, прозрачность, размер карточек, стиль трея, интервал опроса и
//! категории устройств меняются без перезапуска.
//!
//! После каждого прохода опроса проверяются уведомления о низком заряде
//! ([`crate::notifications`]); показ — `platform::toast`.
//!
//! Поиск и опрос устройств выполняет фоновый поток ([`crate::worker`]);
//! его результаты применяются к состоянию в потоке интерфейса
//! ([`crate::discovery`]). Если источников данных нет, мониторинг честно
//! отображается как остановленный, а кнопка «Обновить» не показывается.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use slint::ComponentHandle;
use wdbm_config::{ConfigStore, LoadSource};
use wdbm_core::battery::{BatteryMonitor, MonitorConfig};
use wdbm_core::device::{ConnectionState, DeviceId};
use wdbm_core::i18n::Catalog;
use wdbm_core::legal;
use wdbm_core::logging::{self, Level};
use wdbm_core::notify::LowBatteryThreshold;
use wdbm_core::settings::{sanitize_custom_name, AppSettings, SavedDevice, Theme};
use wdbm_core::source::BatteryCapability;
use wdbm_core::time::Timestamp;
use wdbm_core::{log_error, log_info, log_warn, APP_NAME, APP_VERSION};

use crate::discovery::{self, ScanResult};
use crate::notifications::{Alert, Notifications};
use crate::paths::AppPaths;
use crate::settings_ui;
use crate::ui::{self, DialogMode, MainWindow, SettingsWindow};
use crate::worker::{ScheduleSender, Worker};
use crate::{platform, single_instance, system, tray, view};

mod diagnostics_flow;
mod legal_flow;
mod update_flow;

/// Состояние приложения (живёт в потоке интерфейса).
struct AppState {
    settings: AppSettings,
    store: ConfigStore,
    monitor: BatteryMonitor,
    catalog: Catalog,
    utc_offset: i64,
    /// Есть несохранённые изменения (при выключенном автосохранении).
    dirty: bool,
    /// Возможность чтения заряда по результатам последнего обнаружения.
    capabilities: HashMap<DeviceId, BatteryCapability>,
    /// Последний поиск устройств завершился ошибкой всех источников.
    scan_failed: bool,
    /// Уведомления о низком заряде.
    notifications: Notifications,
    /// Каталог данных (значок уведомлений).
    data_dir: PathBuf,
    /// Ошибка показа уведомления уже записана в журнал (не повторять).
    toast_error_logged: bool,
    /// Автозапуск: путь к EXE и запись другой копии программы.
    autostart: AutostartInfo,
    /// Обновления: состояние вкладки, фоновые операции, перезапуск.
    updates: update_flow::Updates,
    /// Вкладка «Диагностика».
    diag: diagnostics_flow::DiagState,
    /// Ошибки источников при последнем поиске устройств (для диагностики).
    last_scan_errors: Vec<String>,
    /// Когда выполнялся последний поиск устройств.
    last_scan_at: Option<Timestamp>,
}

/// Сведения об автозапуске для окна настроек.
#[derive(Debug, Default)]
struct AutostartInfo {
    /// Путь к работающему EXE (`None` — не удалось определить).
    exe: Option<String>,
    /// Автозапуск настроен для другой существующей копии программы.
    other_copy: Option<String>,
}

impl AppState {
    /// Уровень, о котором уже уведомили (для новой привязки).
    fn notifications_level(&self, id: &DeviceId) -> Option<u8> {
        self.notifications.notified_level(id)
    }

    fn display_name(&self, id: &DeviceId) -> String {
        if let Some(d) = self.settings.find_device(id) {
            return d.display_name().to_string();
        }
        self.monitor
            .get(id)
            .map(|s| s.info.system_name.clone())
            .unwrap_or_default()
    }

    /// Сохраняет настройки, если включено автосохранение; иначе отмечает
    /// изменения для сохранения при выходе. Возвращает текст ошибки.
    fn persist(&mut self) -> Option<String> {
        if !self.settings.general.auto_save {
            self.dirty = true;
            return None;
        }
        self.save_now()
    }

    fn save_now(&mut self) -> Option<String> {
        match self.store.save(&self.settings) {
            Ok(()) => {
                self.dirty = false;
                None
            }
            Err(e) => {
                log_error!("не удалось сохранить настройки: {e}");
                Some(
                    self.catalog
                        .tf("error.save_failed", &[("error", &e.to_string())]),
                )
            }
        }
    }
}

/// Текущая непрозрачность главного окна: окно показывается из разных мест
/// (трей, повторный запуск), и каждый показ применяет её заново.
static OPACITY: AtomicU8 = AtomicU8::new(100);

/// Тёмная ли тема по настройкам.
fn is_dark(settings: &AppSettings) -> bool {
    match settings.appearance.theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::System => system::system_prefers_dark(),
    }
}

type Shared = Rc<RefCell<AppState>>;
type WorkerHandle = Rc<Option<Worker>>;

thread_local! {
    /// Обработчик результатов фонового опроса. Регистрируется в потоке
    /// интерфейса; фоновый поток доставляет результат через
    /// `slint::invoke_from_event_loop`, и обработчик выполняется здесь же.
    static SCAN_HANDLER: RefCell<Option<Box<dyn Fn(ScanResult)>>> = RefCell::new(None);
}

#[cfg(windows)]
type TrayHandle = Rc<Option<tray::Tray>>;
#[cfg(not(windows))]
type TrayHandle = Rc<Option<()>>;

pub fn run(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "--version") {
        println!("{APP_NAME} {APP_VERSION}");
        return ExitCode::SUCCESS;
    }

    logging::install_panic_hook();

    let paths = match AppPaths::resolve() {
        Ok(p) => p,
        Err(e) => {
            system::show_message(
                APP_NAME,
                &format!("Не удалось создать каталог данных: {e}"),
                true,
            );
            return ExitCode::FAILURE;
        }
    };

    let debug = args.iter().any(|a| a == "--debug");
    if let Err(e) = logging::init(&paths.logs, if debug { Level::Debug } else { Level::Info }) {
        eprintln!("журнал недоступен: {e}");
    }
    log_info!("запуск {APP_NAME} {APP_VERSION}");

    let mut store = ConfigStore::new(&paths.data);
    let report = store.load();
    for w in &report.warnings {
        log_warn!("настройки: {w}");
    }
    log_info!("настройки загружены: {:?}", report.source);
    let mut settings = report.settings;

    let catalog = Catalog::load(settings.language.resolve(&system::user_locale_name()));

    // Проверка показа уведомлений: одно пробное уведомление и выход.
    if args.iter().any(|a| a == "--test-notification") {
        return test_notification(&paths, &catalog);
    }

    // Обновление: подтверждение, откат, очистка следов прошлой установки.
    let mut update_settings_changed = false;
    let update_startup = update_flow::on_startup(
        &paths.data,
        &mut settings,
        &catalog,
        &mut update_settings_changed,
    );
    if matches!(update_startup, update_flow::Startup::Exit) {
        return ExitCode::SUCCESS;
    }

    let guard = match single_instance::acquire() {
        Ok(Some(guard)) => Some(guard),
        Ok(None) => {
            if single_instance::signal_existing() {
                log_info!("программа уже запущена — окно показано в первом экземпляре");
            } else {
                system::show_message(
                    &catalog.t("app.title"),
                    &catalog.t("error.already_running"),
                    false,
                );
            }
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            // Не блокируем запуск из-за сбоя проверки — только записываем.
            log_warn!("проверка единственного экземпляра не удалась: {e}");
            None
        }
    };

    let notice = match report.source {
        LoadSource::Backup => catalog.t("config.restored_from_backup"),
        LoadSource::Defaults if report.read_only => catalog.t("config.newer_version"),
        LoadSource::Defaults => catalog.t("config.reset_to_defaults"),
        LoadSource::Primary | LoadSource::FirstRun => String::new(),
    };
    let first_run = report.source == LoadSource::FirstRun;
    let (notice, pending_confirm) = match &update_startup {
        update_flow::Startup::Updated(text) => (join_notice(&notice, text), true),
        update_flow::Startup::RolledBack(text) => (join_notice(&notice, text), false),
        _ => (notice, false),
    };

    // Фактическое состояние автозапуска — в реестре: путь после перемещения
    // программы обновляется, дубли удаляются.
    let (autostart, autostart_changed) = sync_autostart(&mut settings);

    // Пользовательское соглашение: до создания окон, трея и опроса устройств.
    let mut legal_changed = false;
    if legal::needs_acceptance(settings.legal.accepted_version) {
        match legal_flow::ask(&catalog, is_dark(&settings)) {
            Ok(legal_flow::Answer::Accepted) => {
                settings.legal.accepted_version = Some(legal::AGREEMENT_VERSION);
                settings.legal.accepted_at_unix = Some(Timestamp::now().0);
                legal_changed = true;
                log_info!(
                    "пользовательское соглашение принято (версия {})",
                    legal::AGREEMENT_VERSION
                );
            }
            Ok(legal_flow::Answer::Declined) => {
                log_info!("пользовательское соглашение не принято — выход");
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                log_error!("окно соглашения: {e}");
                system::show_message(&catalog.t("error.title"), &e, true);
                return ExitCode::FAILURE;
            }
        }
    }

    let notifications = Notifications::new(&settings);
    let mut monitor = BatteryMonitor::new(MonitorConfig::default());
    let mut capabilities = HashMap::new();
    discovery::sync_categories(&mut monitor, &settings, &mut capabilities);
    let state: Shared = Rc::new(RefCell::new(AppState {
        monitor,
        settings,
        store,
        catalog,
        utc_offset: system::local_utc_offset_secs(),
        dirty: false,
        capabilities,
        scan_failed: false,
        notifications,
        data_dir: paths.data.clone(),
        toast_error_logged: false,
        autostart,
        updates: update_flow::Updates::new(update_flow::operations(&paths.data), pending_confirm),
        diag: diagnostics_flow::DiagState::new(),
        last_scan_errors: Vec::new(),
        last_scan_at: None,
    }));
    if autostart_changed || update_settings_changed {
        if let Some(err) = state.borrow_mut().persist() {
            log_warn!("{err}");
        }
    }

    // Принятие соглашения сохраняется сразу, независимо от автосохранения.
    if legal_changed {
        if let Some(err) = state.borrow_mut().save_now() {
            log_warn!("{err}");
        }
    }

    if first_run && state.borrow().settings.general.auto_save {
        if let Some(err) = state.borrow_mut().save_now() {
            log_warn!("{err}");
        } else {
            log_info!("создан файл настроек");
        }
    }

    let window = match MainWindow::new() {
        Ok(w) => w,
        Err(e) => return fail_ui(&state, &e.to_string()),
    };
    let settings_window = match SettingsWindow::new() {
        Ok(w) => w,
        Err(e) => return fail_ui(&state, &e.to_string()),
    };
    {
        let st = state.borrow();
        ui::apply_strings(&window, &st.catalog);
        apply_appearance(&window, &settings_window, &st.settings);
        ui::apply_settings_strings(
            &settings_window,
            &st.catalog,
            settings_ui::options(&st.catalog),
            &st.data_dir.to_string_lossy(),
        );
        ui::set_notice(&window, &notice);
        OPACITY.store(st.settings.appearance.opacity_percent, Ordering::Relaxed);
    }

    let sources = platform::sources();
    let has_sources = !sources.is_empty();
    ui::set_can_refresh(&window, has_sources);
    {
        let st = state.borrow();
        if has_sources {
            ui::set_status(&window, &st.catalog.t("monitor.status.scanning"), true);
        } else {
            ui::set_status(&window, &st.catalog.t("monitor.status.no_sources"), false);
        }
    }

    let tray = create_tray(&state, &window);
    refresh(&window, &state.borrow(), &tray);

    let worker: WorkerHandle = Rc::new(if has_sources {
        start_worker(&window, &state, &tray, sources)
    } else {
        None
    });
    wire_callbacks(&window, &settings_window, &state, &tray, &worker);
    wire_settings(&window, &settings_window, &state, &tray, &worker);
    let _update_timer = update_flow::wire(&window, &settings_window, &state, &tray);
    diagnostics_flow::wire(&settings_window, &state);
    legal_flow::wire(&settings_window, &state);
    legal_flow::wire_licenses(&settings_window, &state);

    // Уведомления о подключении и отключении устройств: поиск сразу, а не
    // при следующем плановом проходе.
    #[cfg(windows)]
    let watcher = (*worker)
        .as_ref()
        .and_then(|w| platform::watch::DeviceWatcher::start(w.device_change_notifier()));

    if let Some(guard) = &guard {
        let weak = window.as_weak();
        guard.listen_for_activation(move || {
            let _ = weak.upgrade_in_event_loop(|w| show_window(&w));
        });
    }

    let tray_available = tray.is_some();
    {
        // Настройка читается при каждом закрытии: её можно поменять в окне
        // настроек без перезапуска.
        let state = Rc::clone(&state);
        window.window().on_close_requested(move || {
            let hide = state.borrow().settings.general.minimize_to_tray_on_close && tray_available;
            if !hide {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    let start_minimized =
        args.iter().any(|a| a == "--minimized") || state.borrow().settings.general.start_minimized;
    if start_minimized && tray_available {
        log_info!("запуск в свёрнутом виде (в трее)");
    } else if let Err(e) = window.show() {
        return fail_ui(&state, &e.to_string());
    } else {
        system::set_window_opacity(window.window(), OPACITY.load(Ordering::Relaxed));
    }

    // Новая версия подтверждает успешный запуск через несколько секунд.
    let _confirm_timer = update_flow::schedule_confirm(&state);

    let result = slint::run_event_loop_until_quit();
    update_flow::confirm_on_exit(&state);
    let handoff = state.borrow_mut().updates.handoff.take();

    // Сохранение несохранённых изменений при выходе.
    {
        let mut st = state.borrow_mut();
        if st.dirty {
            if let Some(err) = st.save_now() {
                log_warn!("{err}");
            }
        }
    }
    SCAN_HANDLER.with(|h| h.borrow_mut().take());
    update_flow::shutdown();
    diagnostics_flow::shutdown();
    legal_flow::shutdown();
    #[cfg(windows)]
    drop(watcher);
    drop(worker);
    drop(tray);
    drop(settings_window);
    drop(guard);

    // EXE заменён новой версией: окно, трей и мьютекс уже закрыты.
    if let Some(swap) = handoff {
        let st = state.borrow();
        return update_flow::run_handoff(&st.data_dir, &swap, &st.catalog);
    }

    match result {
        Ok(()) => {
            log_info!("завершение работы");
            ExitCode::SUCCESS
        }
        Err(e) => fail_ui(&state, &e.to_string()),
    }
}

/// Два уведомления в одной строке (пустые пропускаются).
fn join_notice(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        _ => format!("{a} {b}"),
    }
}

fn fail_ui(state: &Shared, error: &str) -> ExitCode {
    log_error!("ошибка интерфейса: {error}");
    let title = state.borrow().catalog.t("error.title");
    system::show_message(&title, error, true);
    ExitCode::FAILURE
}

fn show_window(w: &MainWindow) {
    if let Err(e) = w.show() {
        log_warn!("не удалось показать окно: {e}");
        return;
    }
    system::set_window_opacity(w.window(), OPACITY.load(Ordering::Relaxed));
}

/// Тема, размер карточек для обоих окон.
fn apply_appearance(window: &MainWindow, settings_window: &SettingsWindow, s: &AppSettings) {
    let dark = is_dark(s);
    let card_size = settings_ui::build_view(s).card_size;
    ui::apply_theme(window, dark, system::icon_font(), card_size);
    ui::apply_settings_theme(settings_window, dark, system::icon_font());
}

/// Создаёт значок в трее. Без трея программа продолжает работу как обычное
/// окно (закрытие окна завершает программу).
#[cfg(windows)]
fn create_tray(state: &Shared, window: &MainWindow) -> TrayHandle {
    use std::sync::Mutex;

    let st = state.borrow();
    let model = tray::model::build(&st.monitor, &st.settings, &st.catalog);
    // slint::Weak передаётся в обработчик через Mutex, чтобы обработчик
    // был Send + Sync независимо от реализации Weak.
    let weak = Mutex::new(window.as_weak());
    let created = tray::Tray::create(
        &st.catalog,
        &model,
        st.settings.appearance.tray_style,
        st.settings.monitoring.low_battery_threshold,
        st.updates.ops.is_some(),
        move |cmd| match cmd {
            tray::TrayCommand::Open => {
                if let Ok(w) = weak.lock() {
                    let _ = w.upgrade_in_event_loop(|w| show_window(&w));
                }
            }
            tray::TrayCommand::Refresh => {
                // Тот же путь, что и кнопка «Обновить» в окне.
                if let Ok(w) = weak.lock() {
                    let _ = w.upgrade_in_event_loop(|w| w.invoke_refresh_clicked());
                }
            }
            tray::TrayCommand::SetThreshold(t) => {
                if let Ok(w) = weak.lock() {
                    let code = i32::from(u8::from(t));
                    let _ = w.upgrade_in_event_loop(move |w| w.invoke_threshold_selected(code));
                }
            }
            tray::TrayCommand::Settings => {
                if let Ok(w) = weak.lock() {
                    let _ = w.upgrade_in_event_loop(|w| w.invoke_settings_clicked());
                }
            }
            tray::TrayCommand::CheckUpdates => update_flow::request_open_and_check(),
            tray::TrayCommand::Exit => {
                log_info!("выход по команде из трея");
                let _ = slint::quit_event_loop();
            }
        },
    );
    match created {
        Ok(t) => Rc::new(Some(t)),
        Err(e) => {
            log_error!("значок в трее не создан: {e}");
            Rc::new(None)
        }
    }
}

#[cfg(not(windows))]
fn create_tray(_state: &Shared, _window: &MainWindow) -> TrayHandle {
    Rc::new(None)
}

/// Запускает фоновый поток опроса и регистрирует обработчик результатов.
fn start_worker(
    window: &MainWindow,
    state: &Shared,
    tray_handle: &TrayHandle,
    sources: Vec<Box<dyn wdbm_core::source::DeviceSource>>,
) -> Option<Worker> {
    let interval = state.borrow().settings.monitoring.interval_secs;
    // Результаты доставляются через очередь цикла событий, которая начнёт
    // обрабатываться только после запуска цикла, поэтому обработчик можно
    // зарегистрировать сразу после запуска потока.
    let started = Worker::start(sources, interval, |result| {
        slint::invoke_from_event_loop(move || {
            SCAN_HANDLER.with(|h| {
                if let Some(f) = h.borrow().as_ref() {
                    f(result);
                }
            });
        })
        .is_ok()
    });
    match started {
        Ok(worker) => {
            let weak = window.as_weak();
            let state = Rc::clone(state);
            let tray_handle = Rc::clone(tray_handle);
            let schedule = worker.schedule_sender();
            SCAN_HANDLER.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |result: ScanResult| {
                    if let Some(w) = weak.upgrade() {
                        on_scan_result(&w, &state, &tray_handle, &schedule, result);
                    }
                }));
            });
            Some(worker)
        }
        Err(e) => {
            log_error!("не удалось запустить фоновый опрос: {e}");
            if let Some(w) = window.as_weak().upgrade() {
                let st = state.borrow();
                ui::set_status(
                    &w,
                    &st.catalog
                        .tf("monitor.status.scan_error", &[("error", &e.to_string())]),
                    false,
                );
            }
            None
        }
    }
}

/// Применяет результат прохода опроса (поток интерфейса).
fn on_scan_result(
    window: &MainWindow,
    state: &Shared,
    tray_handle: &TrayHandle,
    schedule: &ScheduleSender,
    result: ScanResult,
) {
    let discovered = result.discovered;
    let all_failed = discovered && result.covered.is_empty() && !result.errors.is_empty();
    let polled: Vec<DeviceId> = result.outcomes.iter().map(|(id, _)| id.clone()).collect();
    let error_list: Vec<String> = result.errors.iter().map(|e| e.to_string()).collect();
    let error_text = error_list.join("; ");
    let at = result.at;

    let (save_error, pending_alerts) = {
        let mut guard = state.borrow_mut();
        let st = &mut *guard;
        let summary = discovery::apply_scan(
            &mut st.monitor,
            &mut st.settings,
            &mut st.capabilities,
            result,
        );
        let alerts = st
            .notifications
            .evaluate(&st.monitor, &mut st.settings, &st.catalog);
        let save_error = if summary.settings_changed || alerts.settings_changed {
            st.persist()
        } else {
            None
        };

        // Сроки следующего опроса считает монитор (обычный интервал,
        // увеличенный после ошибок, ускоренный для проверки скачка).
        let base = st.settings.monitoring.interval_secs;
        let next: Vec<(DeviceId, Timestamp)> = polled
            .into_iter()
            .filter(|id| st.monitor.get(id).is_some())
            .map(|id| {
                let delay = st.monitor.next_poll_delay(&id, base);
                (id, at.plus_secs(delay))
            })
            .collect();
        schedule.send(next);

        if discovered {
            st.scan_failed = all_failed;
            st.last_scan_errors = error_list;
            st.last_scan_at = Some(at);
        }
        (save_error, alerts.alerts)
    };

    {
        let st = state.borrow();
        if st.scan_failed {
            if discovered {
                ui::set_status(
                    window,
                    &st.catalog
                        .tf("monitor.status.scan_error", &[("error", &error_text)]),
                    false,
                );
            }
        } else {
            let connected = st
                .monitor
                .devices()
                .filter(|s| s.connection() == ConnectionState::Connected)
                .count();
            ui::set_status(window, &scanned_text(&st, connected, at), true);
        }
    }
    if let Some(err) = save_error {
        ui::set_notice(window, &err);
    }
    refresh(window, &state.borrow(), tray_handle);
    show_alerts(state, pending_alerts);
}

/// Повторная проверка уведомлений без нового опроса (изменился порог или
/// переключатель устройства).
fn recheck_notifications(state: &Shared) -> Option<String> {
    let (alerts, save_error) = {
        let mut guard = state.borrow_mut();
        let st = &mut *guard;
        let pass = st
            .notifications
            .evaluate(&st.monitor, &mut st.settings, &st.catalog);
        let err = if pass.settings_changed {
            st.persist()
        } else {
            None
        };
        (pass.alerts, err)
    };
    show_alerts(state, alerts);
    save_error
}

/// Показывает уведомления Windows. Ошибка показа пишется в журнал один раз
/// за запуск; программа продолжает работу (заряд виден в окне и в трее).
fn show_alerts(state: &Shared, alerts: Vec<Alert>) {
    if alerts.is_empty() {
        return;
    }
    let mut st = state.borrow_mut();
    for alert in alerts {
        log_info!("уведомление о низком заряде: {}", alert.id);
        if let Err(e) = show_toast(&st.data_dir, &alert) {
            if !st.toast_error_logged {
                log_warn!("уведомление не показано: {e}");
                st.toast_error_logged = true;
            }
        }
    }
}

#[cfg(windows)]
fn show_toast(data_dir: &std::path::Path, alert: &Alert) -> Result<(), String> {
    platform::toast::ensure_registered(data_dir)?;
    platform::toast::show(
        &alert.title,
        &alert.body,
        &crate::notifications::toast_tag(&alert.id),
    )
}

#[cfg(not(windows))]
fn show_toast(_data_dir: &std::path::Path, _alert: &Alert) -> Result<(), String> {
    Err("уведомления доступны только в Windows".into())
}

/// `--test-notification`: показывает пробное уведомление и завершает работу.
fn test_notification(paths: &AppPaths, catalog: &Catalog) -> ExitCode {
    let alert = Alert {
        id: DeviceId::from_system_key(wdbm_core::device::Transport::UsbHid, "test"),
        title: catalog.t("notify.title"),
        body: catalog.t("notify.test"),
    };
    match show_toast(&paths.data, &alert) {
        Ok(()) => {
            log_info!("пробное уведомление отправлено");
            ExitCode::SUCCESS
        }
        Err(e) => {
            log_warn!("пробное уведомление не показано: {e}");
            system::show_message(
                &catalog.t("app.title"),
                &catalog.tf("notify.test_failed", &[("error", &e)]),
                true,
            );
            ExitCode::FAILURE
        }
    }
}

fn scanned_text(st: &AppState, count: usize, at: Timestamp) -> String {
    st.catalog.tf(
        "monitor.status.scanned",
        &[
            ("count", &count.to_string()),
            ("time", &at.format_hms(st.utc_offset)),
        ],
    )
}

/// Перестраивает карточки и значок трея.
fn refresh(window: &MainWindow, st: &AppState, tray_handle: &TrayHandle) {
    let mut cards: Vec<view::CardView> = st
        .monitor
        .devices()
        .map(|s| {
            view::build_card(
                s,
                st.settings.find_device(&s.info.id),
                st.capabilities.get(&s.info.id),
                &st.catalog,
                st.utc_offset,
            )
        })
        .collect();
    // Стабильный порядок по имени (без учёта регистра).
    cards.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    ui::set_cards(window, cards);

    #[cfg(windows)]
    if let Some(t) = tray_handle.as_ref() {
        let model = tray::model::build(&st.monitor, &st.settings, &st.catalog);
        t.update(&model, st.settings.appearance.tray_style);
    }
    #[cfg(not(windows))]
    let _ = tray_handle;
}

/// Подключает обработчики действий интерфейса.
fn wire_callbacks(
    window: &MainWindow,
    settings_window: &SettingsWindow,
    state: &Shared,
    tray_handle: &TrayHandle,
    worker: &WorkerHandle,
) {
    // «Обновить» (кнопка в окне и пункт меню трея).
    {
        let weak = window.as_weak();
        let state = Rc::clone(state);
        let worker = Rc::clone(worker);
        window.on_refresh_clicked(move || {
            let Some(worker) = worker.as_ref() else {
                return;
            };
            if let Some(w) = weak.upgrade() {
                let st = state.borrow();
                ui::set_status(&w, &st.catalog.t("monitor.status.scanning"), true);
            }
            log_info!("обновление данных по запросу пользователя");
            worker.request_refresh();
        });
    }

    // Переименование: открыть диалог с текущим именем.
    {
        let weak = window.as_weak();
        let state = Rc::clone(state);
        window.on_rename_requested(move |id| {
            let (Some(w), Some(id)) = (weak.upgrade(), DeviceId::parse(&id)) else {
                return;
            };
            let st = state.borrow();
            let current = st.display_name(&id);
            ui::open_dialog(
                &w,
                DialogMode::Rename,
                id.as_str(),
                &st.catalog.t("dialog.rename_title"),
                &st.catalog.t("dialog.rename_hint"),
                &current,
            );
        });
    }

    // Удаление: открыть диалог подтверждения.
    {
        let weak = window.as_weak();
        let state = Rc::clone(state);
        window.on_remove_requested(move |id| {
            let (Some(w), Some(id)) = (weak.upgrade(), DeviceId::parse(&id)) else {
                return;
            };
            let st = state.borrow();
            let name = st.display_name(&id);
            ui::open_dialog(
                &w,
                DialogMode::Remove,
                id.as_str(),
                &st.catalog.t("dialog.remove_title"),
                &st.catalog.tf("dialog.remove_text", &[("name", &name)]),
                "",
            );
        });
    }

    // Колокольчик на карточке: уведомления для устройства.
    {
        let weak = window.as_weak();
        let state = Rc::clone(state);
        let tray_handle = Rc::clone(tray_handle);
        window.on_notify_toggled(move |id| {
            let (Some(w), Some(id)) = (weak.upgrade(), DeviceId::parse(&id)) else {
                return;
            };
            let mut error = toggle_notifications(&mut state.borrow_mut(), &id);
            if error.is_none() {
                error = recheck_notifications(&state);
            }
            ui::set_notice(&w, error.as_deref().unwrap_or(""));
            refresh(&w, &state.borrow(), &tray_handle);
        });
    }

    // Порог уведомлений из меню трея.
    {
        let weak = window.as_weak();
        let settings_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        let tray_handle = Rc::clone(tray_handle);
        window.on_threshold_selected(move |code| {
            let threshold = LowBatteryThreshold::from(u8::try_from(code).unwrap_or(0));
            let mut error = {
                let mut st = state.borrow_mut();
                st.settings.monitoring.low_battery_threshold = threshold;
                log_info!("порог уведомлений: {}%", u8::from(threshold));
                st.persist()
            };
            #[cfg(windows)]
            if let Some(t) = tray_handle.as_ref() {
                t.set_threshold(threshold);
            }
            #[cfg(not(windows))]
            let _ = &tray_handle;
            if error.is_none() {
                error = recheck_notifications(&state);
            }
            if let (Some(w), Some(e)) = (weak.upgrade(), error) {
                ui::set_notice(&w, &e);
            }
            if let Some(sw) = settings_weak.upgrade() {
                update_settings_view(&sw, &state.borrow());
            }
        });
    }

    // Подтверждение диалога.
    {
        let weak = window.as_weak();
        let state = Rc::clone(state);
        let tray_handle = Rc::clone(tray_handle);
        window.on_dialog_accepted(move |mode, id, input| {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let (Some(mode), Some(id)) = (DialogMode::from_i32(mode), DeviceId::parse(&id)) else {
                ui::close_dialog(&w);
                return;
            };
            let error = {
                let mut st = state.borrow_mut();
                match mode {
                    DialogMode::Rename => rename_device(&mut st, &id, &input),
                    DialogMode::Remove => remove_device(&mut st, &id),
                }
            };
            ui::close_dialog(&w);
            ui::set_notice(&w, error.as_deref().unwrap_or(""));
            refresh(&w, &state.borrow(), &tray_handle);
        });
    }
}

/// Значения окна настроек из текущего состояния.
fn update_settings_view(sw: &SettingsWindow, st: &AppState) {
    let unsaved = st.dirty && !st.settings.general.auto_save;
    ui::set_settings_view(
        sw,
        settings_ui::build_view(&st.settings),
        unsaved,
        &autostart_note(st),
    );
    update_flow::refresh_view(sw, st);
    sw.set_legal_accepted_text(legal_flow::accepted_text(st).into());
}

/// Проверка автозапуска при запуске программы. Возвращает сведения и
/// признак, что значение в настройках исправлено по реестру.
#[cfg(windows)]
fn sync_autostart(settings: &mut AppSettings) -> (AutostartInfo, bool) {
    use wdbm_core::autostart;
    let exe = match platform::autostart::current_exe() {
        Ok(e) => e,
        Err(e) => {
            log_warn!("автозапуск: путь к программе не определён: {e}");
            return (AutostartInfo::default(), false);
        }
    };
    let exists = |p: &str| std::path::Path::new(p).is_file();
    let mut key = platform::autostart::RegistryRunKey;
    // Пути в журнал не пишутся: в них имя пользователя.
    let (enabled, other_copy) = match autostart::sync_on_startup(&mut key, &exe, &exists) {
        Ok(s) => {
            if s.path_fixed {
                log_info!("автозапуск: путь обновлён после перемещения программы");
            }
            if s.normalized {
                log_info!("автозапуск: запись приведена к стандартному виду");
            }
            if s.duplicates_removed > 0 {
                log_info!(
                    "автозапуск: удалено повторяющихся записей: {}",
                    s.duplicates_removed
                );
            }
            if s.other_copy.is_some() {
                log_info!("автозапуск настроен для другой копии программы");
            }
            (s.enabled, s.other_copy)
        }
        Err(e) => {
            log_warn!("автозапуск: проверка не удалась: {e}");
            return (
                AutostartInfo {
                    exe: Some(exe),
                    other_copy: None,
                },
                false,
            );
        }
    };
    let changed = settings.general.autostart != enabled;
    if changed {
        log_info!(
            "автозапуск по реестру: {}",
            if enabled {
                "включён"
            } else {
                "выключен"
            }
        );
        settings.general.autostart = enabled;
    }
    (
        AutostartInfo {
            exe: Some(exe),
            other_copy,
        },
        changed,
    )
}

#[cfg(not(windows))]
fn sync_autostart(settings: &mut AppSettings) -> (AutostartInfo, bool) {
    let changed = settings.general.autostart;
    settings.general.autostart = false;
    (AutostartInfo::default(), changed)
}

/// Включает или выключает автозапуск по `settings.general.autostart`.
/// При ошибке возвращает прежнее значение и текст ошибки.
fn apply_autostart(st: &mut AppState) -> Option<String> {
    let want = st.settings.general.autostart;
    let result = write_autostart(st, want);
    match result {
        Ok(()) => {
            log_info!(
                "автозапуск {}",
                if want {
                    "включён"
                } else {
                    "выключен"
                }
            );
            if want {
                st.autostart.other_copy = None;
            }
            None
        }
        Err(e) => {
            log_warn!("автозапуск не изменён: {e}");
            st.settings.general.autostart = !want;
            Some(st.catalog.tf("error.autostart_failed", &[("error", &e)]))
        }
    }
}

#[cfg(windows)]
fn write_autostart(st: &AppState, enable: bool) -> Result<(), String> {
    use wdbm_core::autostart;
    let exe = st
        .autostart
        .exe
        .as_deref()
        .ok_or_else(|| "путь к программе не определён".to_string())?;
    let mut key = platform::autostart::RegistryRunKey;
    if enable {
        autostart::enable(&mut key, exe)
    } else {
        let exists = |p: &str| std::path::Path::new(p).is_file();
        autostart::disable(&mut key, exe, &exists)
    }
}

#[cfg(not(windows))]
fn write_autostart(_st: &AppState, _enable: bool) -> Result<(), String> {
    Err("автозапуск доступен только в Windows".into())
}

/// Пояснение под переключателем автозапуска.
fn autostart_note(st: &AppState) -> String {
    if !st.settings.general.autostart {
        if let Some(path) = &st.autostart.other_copy {
            return st
                .catalog
                .tf("settings.autostart_other_copy", &[("path", path.as_str())]);
        }
        return String::new();
    }
    #[cfg(windows)]
    {
        if platform::autostart::disabled_in_task_manager(wdbm_core::autostart::VALUE_NAME) {
            return st.catalog.t("settings.autostart_blocked");
        }
    }
    String::new()
}

/// Подключает окно настроек.
fn wire_settings(
    window: &MainWindow,
    settings_window: &SettingsWindow,
    state: &Shared,
    tray_handle: &TrayHandle,
    worker: &WorkerHandle,
) {
    // Кнопка в окне и пункт меню трея.
    {
        let sw_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        window.on_settings_clicked(move || {
            let Some(sw) = sw_weak.upgrade() else {
                return;
            };
            update_settings_view(&sw, &state.borrow());
            if let Err(e) = sw.show() {
                log_warn!("не удалось показать окно настроек: {e}");
            }
        });
    }

    // Изменение настройки.
    {
        let weak = window.as_weak();
        let sw_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        let tray_handle = Rc::clone(tray_handle);
        let worker = Rc::clone(worker);
        // Сохранение прозрачности откладывается, пока ползунок двигается.
        let opacity_timer = Rc::new(slint::Timer::default());
        settings_window.on_setting_changed(move |key, value| {
            let (Some(w), Some(sw)) = (weak.upgrade(), sw_weak.upgrade()) else {
                return;
            };
            let Some(change) = settings_ui::decode(key, value) else {
                log_warn!("неизвестное изменение настроек: {key}={value}");
                return;
            };
            let fx = settings_ui::apply(&mut state.borrow_mut().settings, change);
            if !fx.changed {
                return;
            }
            log_info!("настройки: {change:?}");
            let error = apply_effects(&w, &sw, &state, &tray_handle, &worker, fx);
            if fx.opacity {
                let state = Rc::clone(&state);
                let weak = w.as_weak();
                opacity_timer.start(
                    slint::TimerMode::SingleShot,
                    Duration::from_millis(500),
                    move || {
                        let err = state.borrow_mut().persist();
                        if let (Some(w), Some(e)) = (weak.upgrade(), err) {
                            ui::set_notice(&w, &e);
                        }
                    },
                );
            } else {
                update_settings_view(&sw, &state.borrow());
            }
            if let Some(e) = error {
                ui::set_notice(&w, &e);
            }
        });
    }

    // Пользовательский порядок устройств для трея.
    {
        let weak = window.as_weak();
        let sw_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        let tray_handle = Rc::clone(tray_handle);
        settings_window.on_move_device(move |id, up| {
            let (Some(w), Some(sw), Some(id)) =
                (weak.upgrade(), sw_weak.upgrade(), DeviceId::parse(&id))
            else {
                return;
            };
            let error = {
                let mut st = state.borrow_mut();
                if !settings_ui::move_device(&mut st.settings, &id, up) {
                    return;
                }
                st.persist()
            };
            refresh(&w, &state.borrow(), &tray_handle);
            update_settings_view(&sw, &state.borrow());
            if let Some(e) = error {
                ui::set_notice(&w, &e);
            }
        });
    }

    // «Сохранить» при выключенном автосохранении.
    {
        let weak = window.as_weak();
        let sw_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        settings_window.on_save_clicked(move || {
            let error = state.borrow_mut().save_now();
            if let Some(sw) = sw_weak.upgrade() {
                update_settings_view(&sw, &state.borrow());
            }
            if let Some(w) = weak.upgrade() {
                ui::set_notice(&w, error.as_deref().unwrap_or(""));
            }
        });
    }

    // «Открыть папку данных».
    {
        let state = Rc::clone(state);
        settings_window.on_open_data_clicked(move || {
            let dir = state.borrow().data_dir.clone();
            if let Err(e) = system::open_folder(&dir) {
                log_warn!("не удалось открыть папку данных: {e}");
            }
        });
    }
}

/// Применяет последствия изменения настройки. Возвращает текст ошибки
/// сохранения.
fn apply_effects(
    window: &MainWindow,
    settings_window: &SettingsWindow,
    state: &Shared,
    tray_handle: &TrayHandle,
    worker: &WorkerHandle,
    fx: settings_ui::Effects,
) -> Option<String> {
    if fx.theme || fx.refresh {
        apply_appearance(window, settings_window, &state.borrow().settings);
    }
    if fx.opacity {
        let p = state.borrow().settings.appearance.opacity_percent;
        OPACITY.store(p, Ordering::Relaxed);
        system::set_window_opacity(window.window(), p);
    }
    if fx.language {
        let mut st = state.borrow_mut();
        st.catalog = Catalog::load(st.settings.language.resolve(&system::user_locale_name()));
        ui::apply_strings(window, &st.catalog);
        ui::apply_settings_strings(
            settings_window,
            &st.catalog,
            settings_ui::options(&st.catalog),
            &st.data_dir.to_string_lossy(),
        );
        update_flow::apply_strings(settings_window, &st);
        diagnostics_flow::show(settings_window, &st);
        #[cfg(windows)]
        if let Some(t) = tray_handle.as_ref() {
            t.retranslate(&st.catalog);
        }
        log_info!("язык интерфейса: {:?}", st.catalog.lang());
    }
    if fx.categories {
        {
            let mut guard = state.borrow_mut();
            let st = &mut *guard;
            discovery::sync_categories(&mut st.monitor, &st.settings, &mut st.capabilities);
        }
        if let Some(w) = worker.as_ref() {
            w.request_refresh();
        }
    }
    if fx.interval || fx.language {
        if let Some(w) = worker.as_ref() {
            w.set_interval(state.borrow().settings.monitoring.interval_secs);
            if fx.language {
                // Строка состояния обновится на новом языке после прохода.
                w.request_refresh();
            }
        }
    }
    if fx.notifications {
        #[cfg(windows)]
        if let Some(t) = tray_handle.as_ref() {
            t.set_threshold(state.borrow().settings.monitoring.low_battery_threshold);
        }
    }
    if fx.theme || fx.refresh || fx.language || fx.categories {
        refresh(window, &state.borrow(), tray_handle);
    }

    // Включена автоматическая проверка обновлений — проверить, если пора.
    if fx.updates && state.borrow().settings.updates.check_enabled {
        update_flow::on_auto_toggled();
    }

    // Автозапуск: запись в реестр; при ошибке значение возвращается.
    let autostart_error = if fx.autostart {
        apply_autostart(&mut state.borrow_mut())
    } else {
        None
    };

    // Сохранение: прозрачность сохраняется с задержкой (см. on_setting_changed).
    let mut error = if fx.opacity {
        None
    } else {
        let mut st = state.borrow_mut();
        if fx.save_now {
            st.save_now()
        } else {
            st.persist()
        }
    };
    if fx.notifications && error.is_none() {
        error = recheck_notifications(state);
    }
    autostart_error.or(error)
}

/// Задаёт пользовательское имя. Пустое имя возвращает системное.
fn rename_device(st: &mut AppState, id: &DeviceId, input: &str) -> Option<String> {
    let custom = sanitize_custom_name(input);
    ensure_saved(st, id)?;
    let device = st.settings.find_device_mut(id)?;
    // Имя, совпадающее с системным, не храним как пользовательское.
    device.custom_name = custom.filter(|c| c != &device.system_name);
    log_info!("устройство {id} переименовано");
    st.persist()
}

/// Включает или выключает уведомления для устройства.
fn toggle_notifications(st: &mut AppState, id: &DeviceId) -> Option<String> {
    ensure_saved(st, id)?;
    let device = st.settings.find_device_mut(id)?;
    device.notifications_enabled = !device.notifications_enabled;
    log_info!(
        "уведомления для {id}: {}",
        if device.notifications_enabled {
            "включены"
        } else {
            "выключены"
        }
    );
    st.persist()
}

/// Сохраняет привязку устройства, найденного обнаружением, чтобы
/// пользовательские изменения пережили перезапуск. `None` — устройства нет.
fn ensure_saved(st: &mut AppState, id: &DeviceId) -> Option<()> {
    if st.settings.find_device(id).is_none() {
        let info = st.monitor.get(id)?.info.clone();
        st.settings.devices.push(SavedDevice {
            id: info.id.clone(),
            transport: info.transport,
            kind: info.kind,
            system_name: info.system_name,
            custom_name: None,
            manufacturer: info.manufacturer,
            vendor_id: info.vendor_id,
            product_id: info.product_id,
            manual: false,
            notifications_enabled: true,
            priority_rank: None,
            last_reading: None,
            last_alert_percent: st.notifications_level(id),
        });
    }
    Some(())
}

/// Удаляет устройство из списка и из мониторинга.
fn remove_device(st: &mut AppState, id: &DeviceId) -> Option<String> {
    let removed_saved = st.settings.remove_device(id);
    let removed_live = st.monitor.remove_device(id);
    st.capabilities.remove(id);
    st.notifications.forget(id);
    if removed_saved || removed_live {
        log_info!("устройство {id} удалено из списка");
    }
    if removed_saved {
        st.persist()
    } else {
        None
    }
}
