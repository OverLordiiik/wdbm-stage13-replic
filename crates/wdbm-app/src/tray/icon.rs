//! Значок в области уведомлений Windows.
//!
//! Используется библиотека `tray-icon` (Shell_NotifyIconW + скрытое окно
//! сообщений). Значок создаётся в главном потоке; его сообщения
//! обрабатывает цикл событий Slint/winit этого же потока.
//!
//! - левый клик — открыть окно устройств;
//! - правый клик — контекстное меню;
//! - наведение — подсказка со списком устройств.
//!
//! Меню: «Открыть устройства», «Обновить данные», «Порог уведомлений»
//! (10% / 20% / 30% / выключены), «Настройки», «Проверить обновления»,
//! «Выход». Если обновления в сборке не настроены, пункт «Проверить
//! обновления» недоступен и подписан «(не настроено)». Когда найдена новая
//! версия, пункт называется «Доступно обновление X». При смене языка тексты
//! меню меняются без пересоздания значка ([`Tray::retranslate`]).

use std::cell::RefCell;

use std::sync::Arc;

use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use wdbm_core::i18n::Catalog;
use wdbm_core::notify::LowBatteryThreshold;
use wdbm_core::settings::TrayStyle;

use super::model::TrayModel;
use super::render;

/// Команда от значка трея.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Open,
    /// Повторный поиск устройств и чтение заряда.
    Refresh,
    /// Выбран порог уведомлений о низком заряде.
    SetThreshold(LowBatteryThreshold),
    /// Открыть окно настроек.
    Settings,
    /// Открыть вкладку «Обновления» и проверить обновления.
    CheckUpdates,
    Exit,
}

pub struct Tray {
    icon: TrayIcon,
    size: u32,
    open: MenuItem,
    refresh: MenuItem,
    threshold_menu: Submenu,
    settings: MenuItem,
    check_updates: MenuItem,
    updates_configured: bool,
    /// Найденная новая версия (для подписи пункта).
    available: RefCell<Option<String>>,
    exit: MenuItem,
    /// Пункты порога (отметка ставится только на выбранный).
    thresholds: Vec<(LowBatteryThreshold, CheckMenuItem)>,
}

fn threshold_label(catalog: &Catalog, t: LowBatteryThreshold) -> String {
    match t.percent() {
        Some(p) => format!("{p}%"),
        None => catalog.t("tray.threshold_off"),
    }
}

impl Tray {
    /// Создаёт значок. `on_command` вызывается из обработчика сообщений
    /// окна и должен быть быстрым (например, передать задачу в цикл Slint).
    pub fn create(
        catalog: &Catalog,
        model: &TrayModel,
        style: TrayStyle,
        threshold: LowBatteryThreshold,
        updates_configured: bool,
        on_command: impl Fn(TrayCommand) + Send + Sync + 'static,
    ) -> Result<Tray, String> {
        let menu = Menu::new();
        let open = MenuItem::new(catalog.t("tray.open"), true, None);
        let refresh = MenuItem::new(catalog.t("tray.refresh"), true, None);
        let threshold_menu = Submenu::new(catalog.t("tray.threshold"), true);
        let mut thresholds = Vec::new();
        for t in LowBatteryThreshold::ALL {
            let item = CheckMenuItem::new(threshold_label(catalog, t), true, t == threshold, None);
            threshold_menu.append(&item).map_err(|e| e.to_string())?;
            thresholds.push((t, item));
        }
        let settings = MenuItem::new(catalog.t("tray.settings"), true, None);
        let check_updates = MenuItem::new(
            check_updates_label(catalog, updates_configured, None),
            updates_configured,
            None,
        );
        let exit = MenuItem::new(catalog.t("tray.exit"), true, None);
        menu.append(&open).map_err(|e| e.to_string())?;
        menu.append(&refresh).map_err(|e| e.to_string())?;
        menu.append(&threshold_menu).map_err(|e| e.to_string())?;
        menu.append(&settings).map_err(|e| e.to_string())?;
        menu.append(&check_updates).map_err(|e| e.to_string())?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|e| e.to_string())?;
        menu.append(&exit).map_err(|e| e.to_string())?;

        let on_command = Arc::new(on_command);
        let open_id: MenuId = open.id().clone();
        let refresh_id: MenuId = refresh.id().clone();
        let settings_id: MenuId = settings.id().clone();
        let check_updates_id: MenuId = check_updates.id().clone();
        let exit_id: MenuId = exit.id().clone();
        let threshold_ids: Vec<(MenuId, LowBatteryThreshold)> = thresholds
            .iter()
            .map(|(t, item)| (item.id().clone(), *t))
            .collect();
        {
            let on_command = Arc::clone(&on_command);
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                if event.id == open_id {
                    on_command(TrayCommand::Open);
                } else if event.id == refresh_id {
                    on_command(TrayCommand::Refresh);
                } else if event.id == settings_id {
                    on_command(TrayCommand::Settings);
                } else if event.id == check_updates_id {
                    on_command(TrayCommand::CheckUpdates);
                } else if event.id == exit_id {
                    on_command(TrayCommand::Exit);
                } else if let Some((_, t)) = threshold_ids.iter().find(|(id, _)| *id == event.id) {
                    on_command(TrayCommand::SetThreshold(*t));
                }
            }));
        }
        {
            let on_command = Arc::clone(&on_command);
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    on_command(TrayCommand::Open);
                }
            }));
        }

        let size = icon_size();
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(&model.tooltip)
            .with_icon(make_icon(model, style, size)?)
            .build()
            .map_err(|e| e.to_string())?;

        Ok(Tray {
            icon,
            size,
            open,
            refresh,
            threshold_menu,
            settings,
            check_updates,
            updates_configured,
            available: RefCell::new(None),
            exit,
            thresholds,
        })
    }

    /// Тексты меню на новом языке.
    pub fn retranslate(&self, catalog: &Catalog) {
        self.open.set_text(catalog.t("tray.open"));
        self.refresh.set_text(catalog.t("tray.refresh"));
        self.threshold_menu.set_text(catalog.t("tray.threshold"));
        self.settings.set_text(catalog.t("tray.settings"));
        self.check_updates.set_text(check_updates_label(
            catalog,
            self.updates_configured,
            self.available.borrow().as_deref(),
        ));
        self.exit.set_text(catalog.t("tray.exit"));
        for (t, item) in &self.thresholds {
            item.set_text(threshold_label(catalog, *t));
        }
    }

    /// Убирает значок из области уведомлений (перед перезапуском после
    /// обновления).
    pub fn hide(&self) {
        if let Err(e) = self.icon.set_visible(false) {
            wdbm_core::log_warn!("не удалось скрыть значок трея: {e}");
        }
    }

    /// Подпись пункта обновлений: найдена новая версия или нет.
    pub fn set_update_available(&self, catalog: &Catalog, version: Option<&str>) {
        *self.available.borrow_mut() = version.map(str::to_string);
        self.check_updates.set_text(check_updates_label(
            catalog,
            self.updates_configured,
            version,
        ));
    }

    /// Отмечает выбранный порог. Вызывается и после щелчка: меню само
    /// переключает отметку на пункте, поэтому остальные снимаются здесь.
    pub fn set_threshold(&self, threshold: LowBatteryThreshold) {
        for (t, item) in &self.thresholds {
            item.set_checked(*t == threshold);
        }
    }

    /// Обновляет картинку и подсказку.
    pub fn update(&self, model: &TrayModel, style: TrayStyle) {
        match make_icon(model, style, self.size) {
            Ok(icon) => {
                if let Err(e) = self.icon.set_icon(Some(icon)) {
                    wdbm_core::log_warn!("не удалось обновить значок трея: {e}");
                }
            }
            Err(e) => wdbm_core::log_warn!("не удалось нарисовать значок трея: {e}"),
        }
        if let Err(e) = self.icon.set_tooltip(Some(&model.tooltip)) {
            wdbm_core::log_warn!("не удалось обновить подсказку трея: {e}");
        }
    }
}

fn check_updates_label(catalog: &Catalog, configured: bool, available: Option<&str>) -> String {
    match (configured, available) {
        (false, _) => catalog.t("tray.check_updates_off"),
        (true, Some(v)) => catalog.tf("tray.update_available", &[("version", v)]),
        (true, None) => catalog.t("tray.check_updates"),
    }
}

fn make_icon(model: &TrayModel, style: TrayStyle, size: u32) -> Result<Icon, String> {
    let light = crate::system::taskbar_is_light();
    let rgba = render::render(style, model.visual, size, light);
    Icon::from_rgba(rgba, size, size).map_err(|e| e.to_string())
}

/// Размер маленького значка с учётом масштаба экрана (16 px при 100%).
fn icon_size() -> u32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    // SAFETY: вызов без указателей.
    let px = unsafe { GetSystemMetrics(SM_CXSMICON) };
    if px >= 16 {
        px as u32
    } else {
        16
    }
}
