//! Пользовательское соглашение: показ при первом запуске и чтение из
//! «Настройки → О программе».
//!
//! При запуске окно показывается до создания остальных окон, значка в трее
//! и фонового потока: пока соглашение не принято, программа ничего не
//! делает с устройствами. Для этого окна используется отдельный цикл
//! событий, который завершается после ответа; основной цикл запускается
//! позже (Slint поддерживает повторный запуск цикла).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::ComponentHandle;
use wdbm_core::i18n::Catalog;
use wdbm_core::time::Timestamp;

use super::{is_dark, AppState, SettingsWindow};
use crate::system;
use crate::ui::{self, AgreementWindow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Accepted,
    Declined,
}

/// Окно соглашения при запуске. Возвращает ответ; закрытие окна крестиком
/// считается отказом.
pub(super) fn ask(c: &Catalog, dark: bool) -> Result<Answer, String> {
    let w = AgreementWindow::new().map_err(|e| e.to_string())?;
    ui::apply_agreement_theme(&w, dark, system::icon_font());
    ui::apply_agreement_strings(&w, c, false);

    let answer = Rc::new(Cell::new(Answer::Declined));
    {
        let answer = Rc::clone(&answer);
        w.on_accepted(move || {
            answer.set(Answer::Accepted);
            let _ = slint::quit_event_loop();
        });
    }
    w.on_declined(|| {
        let _ = slint::quit_event_loop();
    });
    w.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });

    w.show().map_err(|e| e.to_string())?;
    let result = slint::run_event_loop_until_quit();
    let _ = w.hide();
    result.map_err(|e| e.to_string())?;
    Ok(answer.get())
}

thread_local! {
    /// Окно «только чтение» должно жить, пока оно открыто.
    static READER: RefCell<Option<AgreementWindow>> = const { RefCell::new(None) };
}

/// Открывает окно «только чтение» с заданным текстом.
fn show_text(dark: bool, fill: impl FnOnce(&AgreementWindow)) -> Result<(), String> {
    let w = AgreementWindow::new().map_err(|e| e.to_string())?;
    ui::apply_agreement_theme(&w, dark, system::icon_font());
    fill(&w);
    {
        let weak = w.as_weak();
        w.on_closed(move || {
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
            }
        });
    }
    w.show().map_err(|e| e.to_string())?;
    READER.with(|r| *r.borrow_mut() = Some(w));
    Ok(())
}

/// Открывает текст соглашения для чтения (из «О программе»).
pub(super) fn show_read_only(c: &Catalog, dark: bool) -> Result<(), String> {
    show_text(dark, |w| ui::apply_agreement_strings(w, c, true))
}

/// Открывает список лицензий библиотек (из «О программе»).
pub(super) fn show_licenses(c: &Catalog, dark: bool) -> Result<(), String> {
    show_text(dark, |w| {
        ui::apply_text_window(
            w,
            &c.t("licenses.title"),
            &ui::licenses_body(c),
            &c.t("legal.close"),
        )
    })
}

/// Подключает кнопку «Пользовательское соглашение» в «О программе».
pub(super) fn wire(settings_window: &SettingsWindow, state: &super::Shared) {
    let state = Rc::clone(state);
    settings_window.on_legal_clicked(move || {
        let st = state.borrow();
        if let Err(e) = show_read_only(&st.catalog, is_dark(&st.settings)) {
            wdbm_core::log_warn!("не удалось показать соглашение: {e}");
        }
    });
}

/// Подключает кнопку «Лицензии библиотек» в «О программе».
pub(super) fn wire_licenses(settings_window: &SettingsWindow, state: &super::Shared) {
    let state = Rc::clone(state);
    settings_window.on_licenses_clicked(move || {
        let st = state.borrow();
        if let Err(e) = show_licenses(&st.catalog, is_dark(&st.settings)) {
            wdbm_core::log_warn!("не удалось показать лицензии: {e}");
        }
    });
}

/// Закрывает окно чтения при выходе.
pub(super) fn shutdown() {
    READER.with(|r| r.borrow_mut().take());
}

/// «Принято: 2026-12-02 09:14» для вкладки «О программе» (пусто, если
/// даты нет).
pub(super) fn accepted_text(st: &AppState) -> String {
    match st.settings.legal.accepted_at_unix {
        Some(at) => st.catalog.tf(
            "about.legal_accepted",
            &[("date", &Timestamp(at).format_date_hm(st.utc_offset))],
        ),
        None => String::new(),
    }
}
