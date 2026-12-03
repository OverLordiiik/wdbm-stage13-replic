//! Связка Rust ↔ интерфейс Slint (модуль ui).

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use wdbm_core::i18n::Catalog;
use wdbm_core::APP_VERSION;

use crate::settings_ui::{Options, SettingsView};
use crate::updates::UpdateView;
use crate::view::{CardView, EMPTY_ICON};

slint::include_modules!();

/// Значок «Изменить» (Segoe Fluent Icons / MDL2 Assets).
const RENAME_ICON: &str = "\u{E70F}";
/// Значок «Удалить».
const REMOVE_ICON: &str = "\u{E74D}";
/// Значок «Уведомления включены» (Ringer).
const NOTIFY_ON_ICON: &str = "\u{EA8F}";
/// Значок «Уведомления выключены» (RingerSilent).
const NOTIFY_OFF_ICON: &str = "\u{E7ED}";
/// Значок «Обновить».
const REFRESH_ICON: &str = "\u{E72C}";
/// Значок «Параметры».
const SETTINGS_ICON: &str = "\u{E713}";
/// Значки «Выше» / «Ниже» (ChevronUp / ChevronDown).
const UP_ICON: &str = "\u{E70E}";
const DOWN_ICON: &str = "\u{E70D}";

/// Заполняет все тексты интерфейса из каталога локализации.
pub fn apply_strings(window: &MainWindow, c: &Catalog) {
    let s = window.global::<Strings>();
    s.set_app_title(c.t("app.title").into());
    s.set_version(c.tf("app.version", &[("version", APP_VERSION)]).into());
    s.set_devices_header(c.t("main.devices").into());
    s.set_empty_title(c.t("main.empty_title").into());
    s.set_empty_hint(c.t("main.empty_hint").into());
    s.set_empty_icon(SharedString::from(EMPTY_ICON));
    s.set_rename_label(c.t("card.rename").into());
    s.set_remove_label(c.t("card.remove").into());
    s.set_rename_icon(SharedString::from(RENAME_ICON));
    s.set_remove_icon(SharedString::from(REMOVE_ICON));
    s.set_notify_on_icon(SharedString::from(NOTIFY_ON_ICON));
    s.set_notify_off_icon(SharedString::from(NOTIFY_OFF_ICON));
    s.set_notify_on_label(c.t("card.notify_on").into());
    s.set_notify_off_label(c.t("card.notify_off").into());
    s.set_refresh_label(c.t("main.refresh").into());
    s.set_refresh_icon(SharedString::from(REFRESH_ICON));
    s.set_settings_label(c.t("main.settings").into());
    s.set_settings_icon(SharedString::from(SETTINGS_ICON));
    s.set_dialog_cancel(c.t("dialog.cancel").into());
    s.set_dialog_save(c.t("dialog.save").into());
    s.set_dialog_remove(c.t("dialog.remove").into());
}

/// Тема, шрифт значков и размер карточек (0 — компактные, 1 — обычные,
/// 2 — крупные).
pub fn apply_theme(window: &MainWindow, dark: bool, icon_font: &str, card_size: i32) {
    let t = window.global::<Tokens>();
    t.set_dark(dark);
    t.set_icon_font(icon_font.into());
    t.set_card_size(card_size);
}

/// Тема окна настроек (у каждого окна Slint свой экземпляр глобальных
/// значений).
pub fn apply_settings_theme(window: &SettingsWindow, dark: bool, icon_font: &str) {
    let t = window.global::<Tokens>();
    t.set_dark(dark);
    t.set_icon_font(icon_font.into());
}

fn string_model(list: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        list.into_iter().map(SharedString::from).collect::<Vec<_>>(),
    ))
}

/// Тексты окна настроек и подписи вариантов списков.
pub fn apply_settings_strings(
    window: &SettingsWindow,
    c: &Catalog,
    options: Options,
    data_path: &str,
) {
    let s = window.global::<SettingsStrings>();
    s.set_title(c.t("settings.title").into());
    s.set_tab_general(c.t("settings.tab.general").into());
    s.set_tab_appearance(c.t("settings.tab.appearance").into());
    s.set_tab_monitoring(c.t("settings.tab.monitoring").into());
    s.set_tab_language(c.t("settings.tab.language").into());
    s.set_tab_about(c.t("settings.tab.about").into());
    s.set_tab_updates(c.t("settings.tab_updates").into());
    s.set_tab_diagnostics(c.t("settings.tab_diagnostics").into());
    s.set_diag_hint(c.t("diag.hint").into());
    s.set_diag_refresh(c.t("diag.btn_refresh").into());
    s.set_diag_export(c.t("diag.btn_export").into());
    s.set_diag_format(c.t("diag.format").into());
    s.set_diag_hide(c.t("diag.hide").into());
    s.set_diag_hide_off(c.t("diag.hide_off_warning").into());
    s.set_update_auto(c.t("update.auto").into());
    s.set_update_current(c.tf("update.current", &[("version", APP_VERSION)]).into());
    s.set_update_notes(c.t("update.notes").into());
    s.set_update_check(c.t("update.btn_check").into());
    s.set_update_download(c.t("update.btn_download").into());
    s.set_update_resume(c.t("update.btn_resume").into());
    s.set_update_cancel(c.t("update.btn_cancel").into());
    s.set_update_install(c.t("update.btn_install").into());
    s.set_update_skip(c.t("update.btn_skip").into());
    s.set_update_discard(c.t("update.btn_discard").into());
    s.set_autostart(c.t("settings.autostart").into());
    s.set_start_minimized(c.t("settings.start_minimized").into());
    s.set_minimize_to_tray(c.t("settings.minimize_to_tray").into());
    s.set_auto_discovery(c.t("settings.auto_discovery").into());
    s.set_auto_save(c.t("settings.auto_save").into());
    s.set_save(c.t("settings.save").into());
    s.set_unsaved(c.t("settings.unsaved").into());
    s.set_theme(c.t("settings.theme").into());
    s.set_opacity_label(c.t("settings.opacity").into());
    s.set_cards(c.t("settings.cards").into());
    s.set_tray_style(c.t("settings.tray_style").into());
    s.set_interval(c.t("settings.interval").into());
    s.set_interval_hint(c.t("settings.interval_hint").into());
    s.set_threshold(c.t("settings.threshold").into());
    s.set_categories(c.t("settings.categories").into());
    s.set_cat_bluetooth(c.t("settings.cat.bluetooth").into());
    s.set_cat_usb(c.t("settings.cat.usb").into());
    s.set_cat_receivers(c.t("settings.cat.receivers").into());
    s.set_priority(c.t("settings.priority").into());
    s.set_priority_hint(c.t("settings.priority_hint").into());
    s.set_priority_empty(c.t("settings.priority_empty").into());
    s.set_move_up(c.t("settings.move_up").into());
    s.set_move_down(c.t("settings.move_down").into());
    s.set_up_icon(SharedString::from(UP_ICON));
    s.set_down_icon(SharedString::from(DOWN_ICON));
    s.set_language(c.t("settings.language").into());
    s.set_language_hint(c.t("settings.language_hint").into());
    s.set_about_name(c.t("app.title").into());
    s.set_about_version(c.tf("app.version", &[("version", APP_VERSION)]).into());
    s.set_about_license(c.t("settings.about.license").into());
    s.set_about_data(c.t("settings.about.data").into());
    s.set_open_data(c.t("settings.about.open_data").into());
    s.set_egg(c.t("settings.egg").into());
    s.set_legal_open(c.t("about.legal").into());
    s.set_licenses_open(c.t("about.licenses").into());

    window.set_theme_options(string_model(options.themes));
    window.set_card_size_options(string_model(options.card_sizes));
    window.set_tray_style_options(string_model(options.tray_styles));
    window.set_interval_options(string_model(options.intervals));
    window.set_threshold_options(string_model(options.thresholds));
    window.set_priority_options(string_model(options.tray_priorities));
    window.set_language_options(string_model(options.languages));
    window.set_data_path(data_path.into());
}

/// Пояснение на вкладке «Обновления»: к какому серверу обращается
/// программа, или что обновления в этой сборке не настроены.
pub fn set_update_privacy(window: &SettingsWindow, c: &Catalog, host: Option<&str>) {
    let text = match host {
        Some(h) => c.tf("update.privacy", &[("host", h)]),
        None => c.t("update.not_configured"),
    };
    window
        .global::<SettingsStrings>()
        .set_update_privacy(text.into());
    window.set_updates_configured(host.is_some());
}

/// Строки вкладки «Диагностика».
pub fn set_diagnostics_rows(window: &SettingsWindow, rows: Vec<crate::diagnostics::Row>) {
    let rows: Vec<DiagRow> = rows
        .into_iter()
        .map(|r| DiagRow {
            kind: r.kind as i32,
            text: r.text.into(),
        })
        .collect();
    window.set_diag_rows(ModelRc::new(VecModel::from(rows)));
}

/// Состояние вкладки «Обновления».
pub fn set_update_view(window: &SettingsWindow, v: UpdateView) {
    window.set_update_phase(v.phase);
    window.set_update_has_release(v.has_release);
    window.set_update_status(v.status.into());
    window.set_update_last_check(v.last_check.into());
    window.set_update_new(v.new_version.into());
    window.set_update_info(v.release_info.into());
    window.set_update_notes(v.notes.into());
    window.set_update_progress(v.progress);
    window.set_update_progress_text(v.progress_text.into());
    window.set_update_cancelling(v.cancelling);
}

/// Значения элементов окна настроек.
pub fn set_settings_view(
    window: &SettingsWindow,
    v: SettingsView,
    unsaved: bool,
    autostart_note: &str,
) {
    window.set_autostart(v.autostart);
    window.set_update_check(v.update_check);
    window.set_autostart_note(autostart_note.into());
    window.set_start_minimized(v.start_minimized);
    window.set_minimize_to_tray(v.minimize_to_tray);
    window.set_auto_discovery(v.auto_discovery);
    window.set_auto_save(v.auto_save);
    window.set_unsaved(unsaved);
    window.set_theme(v.theme);
    window.set_window_opacity(v.opacity as f32);
    window.set_card_size(v.card_size);
    window.set_tray_style(v.tray_style);
    window.set_interval(v.interval);
    window.set_threshold(v.threshold);
    window.set_cat_bluetooth(v.bluetooth);
    window.set_cat_usb(v.usb_hid);
    window.set_cat_receivers(v.receivers);
    window.set_tray_priority(v.tray_priority);
    window.set_language(v.language);
    window.set_custom_order(v.custom_order);
    let rows: Vec<PriorityRow> = v
        .priority_rows
        .into_iter()
        .map(|r| PriorityRow {
            id: r.id.into(),
            name: r.name.into(),
            can_up: r.can_up,
            can_down: r.can_down,
        })
        .collect();
    window.set_priority_rows(ModelRc::new(VecModel::from(rows)));
}

/// Строка состояния мониторинга и цвет индикатора.
pub fn set_status(window: &MainWindow, text: &str, active: bool) {
    window.global::<Strings>().set_monitor_status(text.into());
    window.set_monitoring_active(active);
}

/// Показывать ли кнопку «Обновить».
pub fn set_can_refresh(window: &MainWindow, can: bool) {
    window.set_can_refresh(can);
}

/// Сообщение над списком устройств (пустая строка — скрыть).
pub fn set_notice(window: &MainWindow, text: &str) {
    window.global::<Strings>().set_notice(text.into());
}

/// Заменяет список карточек.
pub fn set_cards(window: &MainWindow, cards: Vec<CardView>) {
    let cards: Vec<DeviceCard> = cards.into_iter().map(to_slint).collect();
    window.set_devices(ModelRc::new(VecModel::from(cards)));
}

/// Открывает диалог.
pub fn open_dialog(
    window: &MainWindow,
    mode: DialogMode,
    id: &str,
    title: &str,
    text: &str,
    input: &str,
) {
    window.set_dialog_id(id.into());
    window.set_dialog_title(title.into());
    window.set_dialog_text(text.into());
    window.set_dialog_input(input.into());
    window.set_dialog_mode(mode as i32);
}

pub fn close_dialog(window: &MainWindow) {
    window.set_dialog_mode(0);
}

/// Вид диалога (значения совпадают с `dialog-mode` в app.slint).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogMode {
    Rename = 1,
    Remove = 2,
}

impl DialogMode {
    pub fn from_i32(v: i32) -> Option<DialogMode> {
        match v {
            1 => Some(DialogMode::Rename),
            2 => Some(DialogMode::Remove),
            _ => None,
        }
    }
}

fn to_slint(c: CardView) -> DeviceCard {
    DeviceCard {
        id: c.id.into(),
        name: c.name.into(),
        subtitle: c.subtitle.into(),
        icon: c.icon.into(),
        level: c.level.map(i32::from).unwrap_or(0),
        level_known: c.level.is_some(),
        level_text: c.level_text.into(),
        state_text: c.state_text.into(),
        state_code: c.state_code,
        updated_text: c.updated_text.into(),
        stale: c.stale,
        notify_available: c.notify_available,
        notify_on: c.notify_on,
    }
}

/// Тема окна соглашения.
pub fn apply_agreement_theme(window: &AgreementWindow, dark: bool, icon_font: &str) {
    let t = window.global::<Tokens>();
    t.set_dark(dark);
    t.set_icon_font(icon_font.into());
}

/// Тексты окна соглашения.
pub fn apply_agreement_strings(window: &AgreementWindow, c: &Catalog, read_only: bool) {
    let body = wdbm_core::legal::paragraph_keys()
        .iter()
        .map(|k| c.t(k))
        .collect::<Vec<_>>()
        .join("\n\n");
    window.set_heading(c.t("legal.title").into());
    window.set_body(body.into());
    window.set_note(c.t("legal.note").into());
    window.set_accept_text(c.t("legal.accept").into());
    window.set_decline_text(c.t("legal.decline").into());
    window.set_close_text(c.t("legal.close").into());
    window.set_read_only(read_only);
}

/// Окно «только чтение» с произвольным заголовком и текстом (список
/// лицензий библиотек).
pub fn apply_text_window(window: &AgreementWindow, heading: &str, body: &str, close: &str) {
    window.set_heading(heading.into());
    window.set_body(body.into());
    window.set_close_text(close.into());
    window.set_read_only(true);
}

/// Список лицензий библиотек, собранный при сборке программы
/// (`build_licenses.rs`).
const THIRD_PARTY: &str = include_str!(concat!(env!("OUT_DIR"), "/third_party_licenses.txt"));

/// Полный текст окна «Лицензии библиотек».
pub fn licenses_body(c: &Catalog) -> String {
    [
        c.t("licenses.own"),
        c.t("licenses.slint"),
        c.t("licenses.intro"),
        THIRD_PARTY.to_string(),
        c.t("licenses.note"),
    ]
    .join("\n\n")
}
