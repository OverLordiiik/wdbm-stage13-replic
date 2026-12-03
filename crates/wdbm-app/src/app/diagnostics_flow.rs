//! Вкладка «Диагностика» в работающей программе: обновление сведений,
//! проверка HID в отдельном потоке, сохранение отчёта.
//!
//! Проверка HID только читает список устройств (дескрипторы открываются
//! без доступа к данным). Отчёт сохраняется в файл только по кнопке
//! «Сохранить отчёт»; в сеть ничего не отправляется.

use std::cell::RefCell;
use std::rc::Rc;

use slint::ComponentHandle;
use wdbm_core::diagnostics::{Format, Report, LOG_TAIL_LINES};
use wdbm_core::time::Timestamp;
use wdbm_core::{log_info, log_warn};

use super::{AppState, Shared};
use crate::diagnostics::{self, HidState, Inputs};
use crate::system;
use crate::ui::{self, SettingsWindow};

/// Коды кнопок вкладки (`diagnostics-action` в app.slint).
const ACTION_REFRESH: i32 = 1;
const ACTION_EXPORT: i32 = 2;

/// Состояние вкладки в [`AppState`].
pub(super) struct DiagState {
    hid: HidState,
    /// Номер последнего запроса: ответы прежних запросов игнорируются.
    generation: u32,
    /// Результат последнего сохранения (текст под кнопкой).
    status: String,
}

impl DiagState {
    pub fn new() -> DiagState {
        DiagState {
            hid: HidState::NotRun,
            generation: 0,
            status: String::new(),
        }
    }
}

enum Request {
    HidDone(u32, HidState),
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

fn report(st: &AppState, log_tail: Vec<String>) -> Report {
    diagnostics::build_report(Inputs {
        monitor: &st.monitor,
        capabilities: &st.capabilities,
        settings: &st.settings,
        hid: &st.diag.hid,
        scan_errors: &st.last_scan_errors,
        last_scan: st.last_scan_at,
        log_tail,
        now: Timestamp::now(),
    })
}

/// Перерисовывает строки и состояние кнопок.
pub(super) fn show(sw: &SettingsWindow, st: &AppState) {
    let r = report(st, Vec::new());
    ui::set_diagnostics_rows(sw, diagnostics::rows(&r, &st.diag.hid, &st.catalog));
    sw.set_diag_busy(st.diag.hid == HidState::Loading);
    sw.set_diag_status(st.diag.status.clone().into());
}

/// Кнопки вкладки и приём результата проверки HID.
pub(super) fn wire(settings_window: &SettingsWindow, state: &Shared) {
    {
        let sw_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        settings_window.on_diagnostics_action(move |code| {
            let Some(sw) = sw_weak.upgrade() else {
                return;
            };
            match code {
                ACTION_REFRESH => refresh(&state, &sw),
                ACTION_EXPORT => export(&state, &sw),
                _ => {}
            }
        });
    }
    {
        let sw_weak = settings_window.as_weak();
        let state = Rc::clone(state);
        HANDLER.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |request: Request| {
                let Some(sw) = sw_weak.upgrade() else {
                    return;
                };
                let Request::HidDone(generation, hid) = request;
                {
                    let mut st = state.borrow_mut();
                    if st.diag.generation != generation {
                        return;
                    }
                    st.diag.hid = hid;
                }
                show(&sw, &state.borrow());
            }));
        });
    }
}

/// Убирает обработчик (при выходе из программы).
pub(super) fn shutdown() {
    HANDLER.with(|h| h.borrow_mut().take());
}

fn refresh(state: &Shared, sw: &SettingsWindow) {
    let generation = {
        let mut st = state.borrow_mut();
        if st.diag.hid == HidState::Loading {
            // Проверка уже идёт; результат придёт сам.
            show(sw, &st);
            return;
        }
        st.diag.generation = st.diag.generation.wrapping_add(1);
        st.diag.hid = HidState::Loading;
        st.diag.status.clear();
        st.diag.generation
    };
    show(sw, &state.borrow());
    let spawned = std::thread::Builder::new()
        .name("diagnostics-hid".into())
        .spawn(move || post(Request::HidDone(generation, diagnostics::scan_hid())));
    if let Err(e) = spawned {
        log_warn!("не удалось запустить проверку HID: {e}");
        state.borrow_mut().diag.hid = HidState::Failed(e.to_string());
        show(sw, &state.borrow());
    }
}

fn export(state: &Shared, sw: &SettingsWindow) {
    let format = if sw.get_diag_format() == 1 {
        Format::Json
    } else {
        Format::Txt
    };
    let hide = sw.get_diag_hide();
    let status = {
        let st = state.borrow();
        let log_file = st.data_dir.join("logs").join("wdbm.log");
        let r = report(&st, diagnostics::read_log_tail(&log_file, LOG_TAIL_LINES));
        match diagnostics::export(r, hide, format, &st.catalog, &st.data_dir) {
            Ok(path) => {
                log_info!("диагностический отчёт сохранён (скрытие: {hide})");
                if let Some(dir) = path.parent() {
                    if let Err(e) = system::open_folder(dir) {
                        log_warn!("не удалось открыть папку отчётов: {e}");
                    }
                }
                st.catalog.tf(
                    "diag.exported",
                    &[("file", &diagnostics::file_label(&path))],
                )
            }
            Err(e) => {
                log_warn!("не удалось сохранить диагностический отчёт: {e}");
                st.catalog.tf("diag.export_failed", &[("error", &e)])
            }
        }
    };
    state.borrow_mut().diag.status = status;
    show(sw, &state.borrow());
}
