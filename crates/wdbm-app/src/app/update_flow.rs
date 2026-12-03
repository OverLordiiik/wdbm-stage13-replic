//! Обновления в работающей программе: кнопки вкладки «Обновления», пункт
//! трея, автоматическая проверка раз в сутки, обработка результатов
//! фоновых операций, подтверждение запуска новой версии и передача
//! управления ей после замены EXE.
//!
//! Сеть используется только здесь и только если пользователь включил
//! автоматическую проверку или сам нажал «Проверить».

use std::cell::RefCell;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::ComponentHandle;
use wdbm_core::i18n::Catalog;
use wdbm_core::settings::AppSettings;
use wdbm_core::time::Timestamp;
use wdbm_core::{log_error, log_info, log_warn, APP_VERSION};
use wdbm_updater::check::CheckOutcome;
use wdbm_updater::download;
use wdbm_updater::install::{self, HandoffOutcome, StartupAction, StdLauncher};
use wdbm_updater::session::{Phase, Session};
use wdbm_updater::signature::Ed25519Verifier;
use wdbm_updater::transport::Transport;
use wdbm_updater::url::HttpsUrl;
use wdbm_updater::UpdateError;

use super::{AppState, Shared, TrayHandle};
use crate::ui::{self, MainWindow, SettingsWindow};
use crate::updates::{self, action, Operations, UpdateConfig, UpdateEvent};

/// Номер вкладки «Обновления» в окне настроек.
const UPDATES_TAB: i32 = 4;
/// Через сколько после запуска новая версия подтверждает успешный старт.
const CONFIRM_AFTER: Duration = Duration::from_secs(10);
/// Сколько старый процесс ждёт подтверждения от новой версии.
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(90);
/// Первая автоматическая проверка — через минуту после запуска, затем
/// раз в час смотрим, не прошли ли сутки.
const FIRST_AUTO_CHECK: Duration = Duration::from_secs(60);
const AUTO_CHECK_TICK: Duration = Duration::from_secs(3600);

/// Состояние обновлений в [`AppState`].
pub(super) struct Updates {
    pub session: Session,
    /// `None` — обновления в этой сборке не настроены.
    pub ops: Option<Operations>,
    /// EXE заменён: после выхода из цикла событий запустить новую версию.
    pub handoff: Option<install::State>,
    /// Эта версия только что установлена и должна подтвердить запуск.
    pub pending_confirm: bool,
}

impl Updates {
    pub fn new(ops: Option<Operations>, pending_confirm: bool) -> Updates {
        Updates {
            session: Session::new(),
            ops,
            handoff: None,
            pending_confirm,
        }
    }
}

/// Запросы к потоку интерфейса.
enum Request {
    Event(UpdateEvent),
    /// Пункт трея «Проверить обновления».
    OpenAndCheck,
    /// Включена автоматическая проверка — проверить, если пора.
    AutoCheck,
}

thread_local! {
    static HANDLER: RefCell<Option<Box<dyn Fn(Request)>>> = RefCell::new(None);
}

fn post(request: Request) {
    let _ = slint::invoke_from_event_loop(move || {
        HANDLER.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f(request);
            }
        });
    });
}

/// Пункт трея «Проверить обновления» (вызывается из любого потока).
pub(super) fn request_open_and_check() {
    post(Request::OpenAndCheck);
}

/// Адрес манифеста и публичный ключ, заданные при сборке
/// (`WDBM_UPDATE_URL`, `WDBM_UPDATE_PUBLIC_KEY`).
fn load_config() -> Option<UpdateConfig> {
    let url = option_env!("WDBM_UPDATE_URL")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let key = option_env!("WDBM_UPDATE_PUBLIC_KEY")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (Some(url), Some(key)) = (url, key) else {
        log_info!("обновления в этой сборке не настроены");
        return None;
    };
    let host = match HttpsUrl::parse(url) {
        Ok(u) => u.host,
        Err(e) => {
            log_warn!("адрес обновлений в сборке неверен: {e}");
            return None;
        }
    };
    let verifier = match Ed25519Verifier::from_hex(key) {
        Ok(v) => v,
        Err(e) => {
            log_warn!("ключ подписи обновлений в сборке неверен: {e}");
            return None;
        }
    };
    Some(UpdateConfig {
        manifest_url: url.to_string(),
        host,
        verifier: Arc::new(verifier),
    })
}

#[cfg(windows)]
fn transport() -> Option<Arc<dyn Transport>> {
    Some(Arc::new(crate::platform::http::WinHttpTransport::new()))
}

#[cfg(not(windows))]
fn transport() -> Option<Arc<dyn Transport>> {
    None
}

/// Операции обновления, если обновления настроены в сборке.
pub(super) fn operations(data_dir: &Path) -> Option<Operations> {
    let config = load_config()?;
    let transport = transport()?;
    Operations::new(Arc::new(config), transport, data_dir, APP_VERSION, |e| {
        post(Request::Event(e))
    })
}

/// Итог проверки при запуске.
pub(super) enum Startup {
    Normal,
    /// Эта версия только что установлена; уведомление для окна.
    Updated(String),
    /// Обновление не удалось, работает прежняя версия; уведомление.
    RolledBack(String),
    /// Выполнен откат и запущена прежняя версия — этот процесс завершается.
    Exit,
}

/// Вызывается при запуске до создания окна. `settings_changed` — в
/// настройках отмечена неудачная версия (её нужно сохранить).
pub(super) fn on_startup(
    data_dir: &Path,
    settings: &mut AppSettings,
    catalog: &Catalog,
    settings_changed: &mut bool,
) -> Startup {
    if let Ok(exe) = std::env::current_exe() {
        install::cleanup_leftovers(&exe);
    }
    let state_path = updates::state_path(data_dir);
    match install::on_startup(&state_path, APP_VERSION) {
        StartupAction::Nothing => Startup::Normal,
        StartupAction::Finished => {
            log_info!("обновление подтверждено, загрузки удалены");
            download::clean_dir(&data_dir.join("updates"), None);
            Startup::Normal
        }
        StartupAction::Updated { from, attempt } => {
            log_info!("запуск после обновления с версии {from} (попытка {attempt})");
            Startup::Updated(catalog.tf("update.done", &[("version", APP_VERSION)]))
        }
        StartupAction::RollbackNeeded(state) => {
            log_warn!(
                "версия {} запускалась {} раз без подтверждения — откат",
                state.to,
                install::MAX_ATTEMPTS
            );
            match install::rollback(&state, &state_path, "запуски без подтверждения")
            {
                Ok(()) => {
                    use install::Launcher;
                    if let Err(e) = StdLauncher.launch(&state.exe) {
                        log_error!("прежняя версия не запущена: {e}");
                    }
                    Startup::Exit
                }
                Err(e) => {
                    log_error!("откат не выполнен: {e}");
                    Startup::Normal
                }
            }
        }
        StartupAction::RolledBack { to, reason } => {
            log_warn!("обновление до {to} отменено: {reason}");
            // Не предлагать эту версию автоматически снова.
            settings.updates.skipped_version = Some(to.clone());
            *settings_changed = true;
            Startup::RolledBack(catalog.tf("update.rolled_back", &[("version", &to)]))
        }
    }
}

/// Подтверждение запуска новой версии.
fn confirm(st: &mut AppState) {
    if !st.updates.pending_confirm {
        return;
    }
    st.updates.pending_confirm = false;
    if install::confirm(&updates::state_path(&st.data_dir), APP_VERSION) {
        log_info!("запуск версии {APP_VERSION} подтверждён");
    }
}

/// Подтверждение через [`CONFIRM_AFTER`] работы. Таймер нужно хранить.
pub(super) fn schedule_confirm(state: &Shared) -> Option<slint::Timer> {
    if !state.borrow().updates.pending_confirm {
        return None;
    }
    let timer = slint::Timer::default();
    let state = Rc::clone(state);
    timer.start(slint::TimerMode::SingleShot, CONFIRM_AFTER, move || {
        confirm(&mut state.borrow_mut());
    });
    Some(timer)
}

/// При обычном выходе новая версия тоже считается запустившейся.
pub(super) fn confirm_on_exit(state: &Shared) {
    confirm(&mut state.borrow_mut());
}

/// Тексты вкладки, зависящие от языка и настроек сборки.
pub(super) fn apply_strings(sw: &SettingsWindow, st: &AppState) {
    ui::set_update_privacy(sw, &st.catalog, st.updates.ops.as_ref().map(|o| o.host()));
}

pub(super) fn refresh_view(sw: &SettingsWindow, st: &AppState) {
    ui::set_update_view(
        sw,
        updates::build_view(
            &st.updates.session,
            &st.settings.updates,
            &st.catalog,
            st.utc_offset,
        ),
    );
}

/// Кнопки вкладки, пункт трея, результаты фоновых операций и таймер
/// автоматической проверки. Таймер нужно хранить до выхода.
pub(super) fn wire(
    window: &MainWindow,
    settings_window: &SettingsWindow,
    state: &Shared,
    tray_handle: &TrayHandle,
) -> slint::Timer {
    apply_strings(settings_window, &state.borrow());
    refresh_view(settings_window, &state.borrow());

    {
        let sw_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        let tray_handle = Rc::clone(tray_handle);
        settings_window.on_update_action(move |code| {
            let Some(sw) = sw_weak.upgrade() else {
                return;
            };
            on_action(&state, &tray_handle, code);
            refresh_view(&sw, &state.borrow());
        });
    }

    {
        let weak = window.as_weak();
        let sw_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        let tray_handle = Rc::clone(tray_handle);
        HANDLER.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |request: Request| {
                let (Some(w), Some(sw)) = (weak.upgrade(), sw_weak.upgrade()) else {
                    return;
                };
                match request {
                    Request::Event(e) => on_event(&state, &tray_handle, e),
                    Request::OpenAndCheck => {
                        super::update_settings_view(&sw, &state.borrow());
                        sw.set_current_tab(UPDATES_TAB);
                        if let Err(e) = sw.show() {
                            log_warn!("не удалось показать окно настроек: {e}");
                        }
                        start_check(&state, true);
                    }
                    Request::AutoCheck => auto_check(&state),
                }
                // EXE заменён: окна и значок скрываются сразу, чтобы рядом
                // с новой версией не оставалось застывшего окна или второго
                // значка, пока этот процесс ждёт подтверждения.
                if state.borrow().updates.handoff.is_some() {
                    let _ = sw.hide();
                    let _ = w.hide();
                    hide_tray(&tray_handle);
                    return;
                }
                refresh_view(&sw, &state.borrow());
                // Сообщение об ошибке установки — и в главном окне.
                let st = state.borrow();
                if st.updates.session.phase() == Phase::Ready {
                    if let Some(e) = st.updates.session.error() {
                        ui::set_notice(&w, &updates::error_text(e, &st.catalog));
                    }
                }
            }));
        });
    }

    // Первая проверка через минуту после запуска, затем раз в час
    // проверяется, не прошли ли сутки с последней проверки.
    slint::Timer::single_shot(FIRST_AUTO_CHECK, || post(Request::AutoCheck));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, AUTO_CHECK_TICK, || {
        post(Request::AutoCheck)
    });
    timer
}

/// Включён переключатель автоматической проверки.
pub(super) fn on_auto_toggled() {
    post(Request::AutoCheck);
}

fn auto_check(state: &Shared) {
    let due = {
        let st = state.borrow();
        st.updates.ops.is_some()
            && updates::auto_check_due(&st.settings.updates, Timestamp::now().0)
    };
    if due {
        log_info!("автоматическая проверка обновлений");
        start_check(state, false);
    }
}

fn start_check(state: &Shared, manual: bool) {
    let mut st = state.borrow_mut();
    let st = &mut *st;
    let Some(ops) = &st.updates.ops else {
        return;
    };
    if let Some(op) = st.updates.session.begin_check(manual) {
        if !ops.check(op) {
            st.updates.session.finish_check(
                op,
                Err(UpdateError::Io("поток не запущен".into())),
                None,
            );
        }
    }
}

fn on_action(state: &Shared, tray_handle: &TrayHandle, code: i32) {
    if code == action::CHECK {
        start_check(state, true);
        return;
    }
    let mut st = state.borrow_mut();
    let st = &mut *st;
    let Some(ops) = &st.updates.ops else {
        return;
    };
    let session = &mut st.updates.session;
    match code {
        action::DOWNLOAD => {
            if let Some((op, release)) = session.begin_download() {
                log_info!("загрузка обновления {}", release.version);
                if !ops.download(op, release) {
                    session.finish_download(op, Err(UpdateError::Io("поток не запущен".into())));
                }
            }
        }
        action::CANCEL => {
            if session.cancel() {
                log_info!("загрузка обновления отменена пользователем");
                ops.cancel();
            }
        }
        action::INSTALL => match std::env::current_exe() {
            Ok(exe) => {
                if let Some((op, release)) = session.begin_install() {
                    log_info!("установка обновления {}", release.version);
                    if !ops.install(op, release, exe, APP_VERSION.to_string()) {
                        session.install_failed(op, UpdateError::Io("поток не запущен".into()));
                    }
                }
            }
            Err(e) => log_warn!("путь к программе не определён: {e}"),
        },
        action::SKIP => {
            if let Some(v) = session.skip() {
                log_info!("версия {v} пропущена");
                download::clean_dir(&ops.staging_dir, None);
                st.settings.updates.skipped_version = Some(v);
                set_tray_available(tray_handle, &st.catalog, None);
                if let Some(e) = st.persist() {
                    log_warn!("{e}");
                }
            }
        }
        action::DISCARD => {
            let release = session.release().cloned();
            if session.discard() {
                if let Some(r) = release {
                    ops.staging(&r).discard();
                }
            }
        }
        _ => {}
    }
}

fn on_event(state: &Shared, tray_handle: &TrayHandle, event: UpdateEvent) {
    let mut st = state.borrow_mut();
    let st = &mut *st;
    match event {
        UpdateEvent::Checked { op, result } => {
            match &result {
                Ok(CheckOutcome::UpToDate { latest }) => {
                    log_info!("обновлений нет (последняя версия {latest})");
                }
                Ok(CheckOutcome::Available(r)) => log_info!("доступна версия {}", r.version),
                Err(e) => log_warn!("проверка обновлений не удалась: {e}"),
            }
            if result.is_ok() {
                st.settings.updates.last_check_unix = Some(Timestamp::now().0);
                if let Some(e) = st.persist() {
                    log_warn!("{e}");
                }
            }
            let skipped = st.settings.updates.skipped_version.clone();
            let effect = st
                .updates
                .session
                .finish_check(op, result, skipped.as_deref());
            let found = st.updates.session.release().cloned();
            if let (Some(r), Some(ops)) = (&found, &st.updates.ops) {
                // Ранее загруженный файл или его часть.
                let staging = ops.staging(r);
                let ready = staging.ready_verified(r);
                st.updates
                    .session
                    .restore_download(staging.partial_len(), ready);
            }
            let version = found.as_ref().map(|r| r.version.to_string());
            set_tray_available(tray_handle, &st.catalog, version.as_deref());
            if effect.notify {
                if let Some(v) = &version {
                    show_update_toast(st, v);
                }
            }
        }
        UpdateEvent::Progress { op, done } => st.updates.session.progress(op, done),
        UpdateEvent::Downloaded { op, result } => {
            match &result {
                Ok(()) => log_info!("обновление загружено и проверено"),
                Err(UpdateError::Cancelled) => {}
                Err(e) => log_warn!("загрузка обновления: {e}"),
            }
            st.updates.session.finish_download(op, result);
        }
        UpdateEvent::Installed { op, result } => match result {
            Ok(done) => {
                log_info!("EXE заменён ({} → {}), перезапуск", done.from, done.to);
                st.updates.handoff = Some(done);
                let _ = slint::quit_event_loop();
            }
            Err(e) => {
                log_warn!("установка обновления не удалась: {e}");
                st.updates.session.install_failed(op, e);
            }
        },
    }
}

/// Убирает обработчик запросов (при выходе из программы).
pub(super) fn shutdown() {
    HANDLER.with(|h| h.borrow_mut().take());
}

#[cfg(windows)]
fn hide_tray(tray_handle: &TrayHandle) {
    if let Some(t) = tray_handle.as_ref() {
        t.hide();
    }
}

#[cfg(not(windows))]
fn hide_tray(_tray_handle: &TrayHandle) {}

#[cfg(windows)]
fn set_tray_available(tray_handle: &TrayHandle, catalog: &Catalog, version: Option<&str>) {
    if let Some(t) = tray_handle.as_ref() {
        t.set_update_available(catalog, version);
    }
}

#[cfg(not(windows))]
fn set_tray_available(_tray_handle: &TrayHandle, _catalog: &Catalog, _version: Option<&str>) {}

#[cfg(windows)]
fn show_update_toast(st: &AppState, version: &str) {
    let shown = crate::platform::toast::ensure_registered(&st.data_dir).and_then(|()| {
        crate::platform::toast::show(
            &st.catalog.t("update.toast_title"),
            &st.catalog.tf("update.toast_body", &[("version", version)]),
            "wdbm-update",
        )
    });
    if let Err(e) = shown {
        log_warn!("уведомление об обновлении не показано: {e}");
    }
}

#[cfg(not(windows))]
fn show_update_toast(_st: &AppState, _version: &str) {}

/// Старый процесс после закрытия окна, трея и мьютекса: запускает новую
/// версию и ждёт подтверждения; при неудаче возвращает прежнюю версию.
pub(super) fn run_handoff(data_dir: &Path, state: &install::State, catalog: &Catalog) -> ExitCode {
    let state_path = updates::state_path(data_dir);
    log_info!("запуск версии {} и ожидание подтверждения", state.to);
    match install::handoff(
        &StdLauncher,
        &state_path,
        state,
        Duration::from_millis(250),
        HANDOFF_TIMEOUT,
    ) {
        HandoffOutcome::Confirmed => {
            log_info!("новая версия {} работает", state.to);
            ExitCode::SUCCESS
        }
        HandoffOutcome::RolledBack(reason) => {
            log_warn!("откат к версии {}: {reason}", state.from);
            ExitCode::SUCCESS
        }
        HandoffOutcome::RollbackFailed(reason) => {
            log_error!("откат не удался: {reason}");
            crate::system::show_message(
                &catalog.t("app.title"),
                &catalog.tf("update.rollback_failed", &[("error", &reason)]),
                true,
            );
            ExitCode::FAILURE
        }
    }
}
