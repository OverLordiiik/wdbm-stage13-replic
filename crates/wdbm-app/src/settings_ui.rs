//! Окно настроек: логика без интерфейса (ТЗ, раздел 10).
//!
//! - [`build_view`] — значения элементов окна из настроек;
//! - [`options`] — подписи вариантов выпадающих списков на текущем языке;
//! - [`decode`] + [`apply`] — изменение от окна (пара «ключ, значение»)
//!   превращается в изменение настроек и набор последствий, которые
//!   приложение применяет сразу: тема, язык, прозрачность, интервал опроса и
//!   так далее;
//! - [`move_device`] — пользовательский порядок устройств для трея.
//!
//! Порядок вариантов в списках задан массивами ниже; индексы в окне — это
//! индексы в этих массивах.

use wdbm_core::battery::PollInterval;
use wdbm_core::device::DeviceId;
use wdbm_core::i18n::{Catalog, LanguageSetting};
use wdbm_core::notify::LowBatteryThreshold;
use wdbm_core::priority::TrayPriority;
use wdbm_core::settings::{AppSettings, CardSize, Theme, TrayStyle, MIN_OPACITY};

pub const THEMES: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];
pub const CARD_SIZES: [CardSize; 3] = [CardSize::Compact, CardSize::Normal, CardSize::Large];
pub const TRAY_STYLES: [TrayStyle; 4] = [
    TrayStyle::Capsule,
    TrayStyle::VerticalBar,
    TrayStyle::Percent,
    TrayStyle::Ring,
];
pub const INTERVALS: [PollInterval; 7] = PollInterval::ALL;
pub const THRESHOLDS: [LowBatteryThreshold; 4] = LowBatteryThreshold::ALL;
pub const TRAY_PRIORITIES: [TrayPriority; 5] = [
    TrayPriority::LowestBattery,
    TrayPriority::Mouse,
    TrayPriority::Keyboard,
    TrayPriority::Headphones,
    TrayPriority::Custom,
];
pub const LANGUAGES: [LanguageSetting; 4] = [
    LanguageSetting::Auto,
    LanguageSetting::Ru,
    LanguageSetting::En,
    LanguageSetting::Zh,
];

/// Ключи изменений (совпадают с константами в `ui/settings.slint`).
pub mod key {
    pub const START_MINIMIZED: i32 = 1;
    pub const MINIMIZE_TO_TRAY: i32 = 2;
    pub const AUTO_DISCOVERY: i32 = 3;
    pub const AUTO_SAVE: i32 = 4;
    pub const AUTOSTART: i32 = 5;
    pub const UPDATE_CHECK: i32 = 40;
    pub const THEME: i32 = 10;
    pub const OPACITY: i32 = 11;
    pub const CARD_SIZE: i32 = 12;
    pub const TRAY_STYLE: i32 = 13;
    pub const INTERVAL: i32 = 20;
    pub const THRESHOLD: i32 = 21;
    pub const CAT_BLUETOOTH: i32 = 22;
    pub const CAT_USB_HID: i32 = 23;
    pub const CAT_RECEIVERS: i32 = 24;
    pub const TRAY_PRIORITY: i32 = 25;
    pub const LANGUAGE: i32 = 30;
}

/// Изменение одной настройки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    StartMinimized(bool),
    MinimizeToTray(bool),
    AutoDiscovery(bool),
    AutoSave(bool),
    Autostart(bool),
    /// Автоматическая проверка обновлений.
    UpdateCheck(bool),
    Theme(Theme),
    Opacity(u8),
    CardSize(CardSize),
    TrayStyle(TrayStyle),
    Interval(PollInterval),
    Threshold(LowBatteryThreshold),
    Bluetooth(bool),
    UsbHid(bool),
    Receivers(bool),
    TrayPriority(TrayPriority),
    Language(LanguageSetting),
}

fn pick<T: Copy>(list: &[T], index: i32) -> Option<T> {
    usize::try_from(index)
        .ok()
        .and_then(|i| list.get(i).copied())
}

fn index_of<T: PartialEq>(list: &[T], value: &T) -> i32 {
    list.iter().position(|v| v == value).unwrap_or(0) as i32
}

/// Изменение от окна. `None` — неизвестный ключ или индекс вне списка
/// (окно и код рассинхронизированы — изменение игнорируется).
pub fn decode(key: i32, value: i32) -> Option<Change> {
    let flag = value != 0;
    Some(match key {
        key::START_MINIMIZED => Change::StartMinimized(flag),
        key::MINIMIZE_TO_TRAY => Change::MinimizeToTray(flag),
        key::AUTO_DISCOVERY => Change::AutoDiscovery(flag),
        key::AUTO_SAVE => Change::AutoSave(flag),
        key::AUTOSTART => Change::Autostart(flag),
        key::UPDATE_CHECK => Change::UpdateCheck(flag),
        key::THEME => Change::Theme(pick(&THEMES, value)?),
        key::OPACITY => Change::Opacity(u8::try_from(value.clamp(0, 100)).ok()?),
        key::CARD_SIZE => Change::CardSize(pick(&CARD_SIZES, value)?),
        key::TRAY_STYLE => Change::TrayStyle(pick(&TRAY_STYLES, value)?),
        key::INTERVAL => Change::Interval(pick(&INTERVALS, value)?),
        key::THRESHOLD => Change::Threshold(pick(&THRESHOLDS, value)?),
        key::CAT_BLUETOOTH => Change::Bluetooth(flag),
        key::CAT_USB_HID => Change::UsbHid(flag),
        key::CAT_RECEIVERS => Change::Receivers(flag),
        key::TRAY_PRIORITY => Change::TrayPriority(pick(&TRAY_PRIORITIES, value)?),
        key::LANGUAGE => Change::Language(pick(&LANGUAGES, value)?),
        _ => return None,
    })
}

/// Что приложению нужно сделать после изменения.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Effects {
    /// Значение действительно изменилось (настройки нужно сохранить).
    pub changed: bool,
    pub theme: bool,
    pub opacity: bool,
    /// Перестроить карточки и значок трея (размер карточек, стиль трея,
    /// приоритет).
    pub refresh: bool,
    pub language: bool,
    pub interval: bool,
    /// Категории устройств: синхронизировать монитор и обновить данные.
    pub categories: bool,
    /// Повторно проверить уведомления (порог).
    pub notifications: bool,
    /// Сохранить сразу, независимо от автосохранения: изменилось само
    /// автосохранение (при включении записываются и отложенные изменения,
    /// при выключении — сам выбор, иначе он потерялся бы при перезапуске).
    pub save_now: bool,
    /// Включить или выключить автозапуск в реестре (при ошибке приложение
    /// возвращает прежнее значение).
    pub autostart: bool,
    /// Включена или выключена автоматическая проверка обновлений.
    pub updates: bool,
}

/// Применяет изменение. Если значение не изменилось, все последствия
/// ложны.
pub fn apply(settings: &mut AppSettings, change: Change) -> Effects {
    let before = settings.clone();
    let mut fx = Effects::default();
    let g = &mut settings.general;
    let a = &mut settings.appearance;
    let m = &mut settings.monitoring;
    match change {
        Change::StartMinimized(v) => g.start_minimized = v,
        Change::MinimizeToTray(v) => g.minimize_to_tray_on_close = v,
        Change::AutoDiscovery(v) => {
            g.auto_discovery = v;
            fx.categories = true;
        }
        Change::AutoSave(v) => {
            g.auto_save = v;
            fx.save_now = true;
        }
        Change::UpdateCheck(v) => {
            settings.updates.check_enabled = v;
            fx.updates = true;
        }
        Change::Autostart(v) => {
            g.autostart = v;
            fx.autostart = true;
        }
        Change::Theme(v) => {
            a.theme = v;
            fx.theme = true;
        }
        Change::Opacity(v) => {
            a.opacity_percent = v.clamp(MIN_OPACITY, 100);
            fx.opacity = true;
        }
        Change::CardSize(v) => {
            a.card_size = v;
            fx.refresh = true;
        }
        Change::TrayStyle(v) => {
            a.tray_style = v;
            fx.refresh = true;
        }
        Change::Interval(v) => {
            m.interval_secs = v;
            fx.interval = true;
        }
        Change::Threshold(v) => {
            m.low_battery_threshold = v;
            fx.notifications = true;
        }
        Change::Bluetooth(v) => {
            m.categories.bluetooth = v;
            fx.categories = true;
        }
        Change::UsbHid(v) => {
            m.categories.usb_hid = v;
            fx.categories = true;
        }
        Change::Receivers(v) => {
            m.categories.receivers = v;
            fx.categories = true;
        }
        Change::TrayPriority(v) => {
            m.tray_priority = v;
            fx.refresh = true;
        }
        Change::Language(v) => {
            settings.language = v;
            fx.language = true;
        }
    }
    if *settings == before {
        return Effects::default();
    }
    fx.changed = true;
    fx
}

/// Строка списка устройств для пользовательского порядка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorityRow {
    pub id: String,
    pub name: String,
    pub can_up: bool,
    pub can_down: bool,
}

/// Значения элементов окна.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsView {
    pub autostart: bool,
    pub update_check: bool,
    pub start_minimized: bool,
    pub minimize_to_tray: bool,
    pub auto_discovery: bool,
    pub auto_save: bool,
    pub theme: i32,
    pub opacity: i32,
    pub card_size: i32,
    pub tray_style: i32,
    pub interval: i32,
    pub threshold: i32,
    pub bluetooth: bool,
    pub usb_hid: bool,
    pub receivers: bool,
    pub tray_priority: i32,
    pub language: i32,
    /// Показывать список порядка (выбран «Мой порядок»).
    pub custom_order: bool,
    pub priority_rows: Vec<PriorityRow>,
}

pub fn build_view(s: &AppSettings) -> SettingsView {
    let order = custom_order(s);
    let n = order.len();
    SettingsView {
        autostart: s.general.autostart,
        update_check: s.updates.check_enabled,
        start_minimized: s.general.start_minimized,
        minimize_to_tray: s.general.minimize_to_tray_on_close,
        auto_discovery: s.general.auto_discovery,
        auto_save: s.general.auto_save,
        theme: index_of(&THEMES, &s.appearance.theme),
        opacity: i32::from(s.appearance.opacity_percent),
        card_size: index_of(&CARD_SIZES, &s.appearance.card_size),
        tray_style: index_of(&TRAY_STYLES, &s.appearance.tray_style),
        interval: index_of(&INTERVALS, &s.monitoring.interval_secs),
        threshold: index_of(&THRESHOLDS, &s.monitoring.low_battery_threshold),
        bluetooth: s.monitoring.categories.bluetooth,
        usb_hid: s.monitoring.categories.usb_hid,
        receivers: s.monitoring.categories.receivers,
        tray_priority: index_of(&TRAY_PRIORITIES, &s.monitoring.tray_priority),
        language: index_of(&LANGUAGES, &s.language),
        custom_order: s.monitoring.tray_priority == TrayPriority::Custom,
        priority_rows: order
            .iter()
            .enumerate()
            .map(|(i, &di)| {
                let d = &s.devices[di];
                PriorityRow {
                    id: d.id.to_string(),
                    name: d.display_name().to_string(),
                    can_up: i > 0,
                    can_down: i + 1 < n,
                }
            })
            .collect(),
    }
}

/// Подписи вариантов списков на текущем языке.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub themes: Vec<String>,
    pub card_sizes: Vec<String>,
    pub tray_styles: Vec<String>,
    pub intervals: Vec<String>,
    pub thresholds: Vec<String>,
    pub tray_priorities: Vec<String>,
    pub languages: Vec<String>,
}

pub fn options(c: &Catalog) -> Options {
    Options {
        themes: [
            "settings.theme.system",
            "settings.theme.light",
            "settings.theme.dark",
        ]
        .iter()
        .map(|k| c.t(k))
        .collect(),
        card_sizes: [
            "settings.cards.compact",
            "settings.cards.normal",
            "settings.cards.large",
        ]
        .iter()
        .map(|k| c.t(k))
        .collect(),
        tray_styles: [
            "settings.tray.capsule",
            "settings.tray.bar",
            "settings.tray.percent",
            "settings.tray.ring",
        ]
        .iter()
        .map(|k| c.t(k))
        .collect(),
        intervals: INTERVALS
            .iter()
            .map(|i| {
                let secs = i.secs();
                if secs >= 60 && secs % 60 == 0 {
                    c.tf("settings.minutes", &[("n", &(secs / 60).to_string())])
                } else {
                    c.tf("settings.seconds", &[("n", &secs.to_string())])
                }
            })
            .collect(),
        thresholds: THRESHOLDS
            .iter()
            .map(|t| match t.percent() {
                Some(p) => format!("{p}%"),
                None => c.t("tray.threshold_off"),
            })
            .collect(),
        tray_priorities: [
            "settings.priority.lowest",
            "settings.priority.mouse",
            "settings.priority.keyboard",
            "settings.priority.headphones",
            "settings.priority.custom",
        ]
        .iter()
        .map(|k| c.t(k))
        .collect(),
        // Названия языков — на самих языках, чтобы их можно было найти,
        // даже если интерфейс на незнакомом языке.
        languages: vec![
            c.t("settings.language.auto"),
            "Русский".to_string(),
            "English".to_string(),
            "中文".to_string(),
        ],
    }
}

/// Индексы сохранённых устройств в пользовательском порядке: сначала по
/// `priority_rank`, устройства без него — в конце по имени.
fn custom_order(s: &AppSettings) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..s.devices.len()).collect();
    idx.sort_by(|&a, &b| {
        let (da, db) = (&s.devices[a], &s.devices[b]);
        da.priority_rank
            .unwrap_or(u32::MAX)
            .cmp(&db.priority_rank.unwrap_or(u32::MAX))
            .then_with(|| {
                da.display_name()
                    .to_lowercase()
                    .cmp(&db.display_name().to_lowercase())
            })
            .then_with(|| da.id.cmp(&db.id))
    });
    idx
}

/// Перемещает устройство на одну позицию вверх или вниз в пользовательском
/// порядке. Всем устройствам назначаются ранги 0..n по новому порядку.
/// `false` — устройство не найдено или уже крайнее.
pub fn move_device(s: &mut AppSettings, id: &DeviceId, up: bool) -> bool {
    let mut order = custom_order(s);
    let Some(pos) = order.iter().position(|&i| &s.devices[i].id == id) else {
        return false;
    };
    let target = if up {
        match pos.checked_sub(1) {
            Some(t) => t,
            None => return false,
        }
    } else if pos + 1 < order.len() {
        pos + 1
    } else {
        return false;
    };
    order.swap(pos, target);
    for (rank, &i) in order.iter().enumerate() {
        s.devices[i].priority_rank = Some(rank as u32);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use wdbm_core::device::{DeviceKind, Transport};
    use wdbm_core::i18n::Lang;
    use wdbm_core::settings::SavedDevice;

    fn dev(key: &str, name: &str) -> SavedDevice {
        SavedDevice {
            id: DeviceId::from_system_key(Transport::UsbHid, key),
            transport: Transport::UsbHid,
            kind: DeviceKind::Mouse,
            system_name: name.into(),
            custom_name: None,
            manufacturer: None,
            vendor_id: None,
            product_id: None,
            manual: false,
            notifications_enabled: true,
            priority_rank: None,
            last_reading: None,
            last_alert_percent: None,
        }
    }

    #[test]
    fn view_reflects_defaults() {
        let v = build_view(&AppSettings::default());
        assert_eq!(v.theme, 0, "системная тема");
        assert_eq!(v.opacity, 100);
        assert_eq!(v.card_size, 1);
        assert_eq!(v.interval, 3, "30 с");
        assert_eq!(v.threshold, 1, "20%");
        assert_eq!(v.tray_priority, 0, "самый низкий заряд");
        assert_eq!(v.language, 0, "язык Windows");
        assert!(v.auto_save && v.auto_discovery && v.minimize_to_tray);
        assert!(!v.custom_order);
    }

    #[test]
    fn every_option_round_trips() {
        let mut s = AppSettings::default();
        for (i, t) in THEMES.iter().enumerate() {
            apply(&mut s, decode(key::THEME, i as i32).unwrap());
            assert_eq!(s.appearance.theme, *t);
            assert_eq!(build_view(&s).theme, i as i32);
        }
        for (i, v) in INTERVALS.iter().enumerate() {
            apply(&mut s, decode(key::INTERVAL, i as i32).unwrap());
            assert_eq!(s.monitoring.interval_secs, *v);
            assert_eq!(build_view(&s).interval, i as i32);
        }
        for (i, v) in TRAY_STYLES.iter().enumerate() {
            apply(&mut s, decode(key::TRAY_STYLE, i as i32).unwrap());
            assert_eq!(s.appearance.tray_style, *v);
        }
        for (i, v) in LANGUAGES.iter().enumerate() {
            apply(&mut s, decode(key::LANGUAGE, i as i32).unwrap());
            assert_eq!(s.language, *v);
            assert_eq!(build_view(&s).language, i as i32);
        }
    }

    #[test]
    fn bad_input_is_ignored() {
        assert_eq!(decode(key::THEME, 3), None);
        assert_eq!(decode(key::INTERVAL, -1), None);
        assert_eq!(decode(999, 1), None);
    }

    #[test]
    fn effects_match_change() {
        let mut s = AppSettings::default();
        let fx = apply(&mut s, Change::Interval(PollInterval::S5));
        assert!(fx.changed && fx.interval && !fx.theme);
        let fx = apply(&mut s, Change::Bluetooth(false));
        assert!(fx.categories);
        let fx = apply(&mut s, Change::Threshold(LowBatteryThreshold::P30));
        assert!(fx.notifications);
        let fx = apply(&mut s, Change::Language(LanguageSetting::En));
        assert!(fx.language);
        let fx = apply(&mut s, Change::CardSize(CardSize::Large));
        assert!(fx.refresh);
    }

    #[test]
    fn unchanged_value_has_no_effects() {
        let mut s = AppSettings::default();
        assert_eq!(
            apply(&mut s, Change::Theme(Theme::System)),
            Effects::default()
        );
        assert_eq!(apply(&mut s, Change::AutoSave(true)), Effects::default());
    }

    #[test]
    fn update_check_switch() {
        let mut s = AppSettings::default();
        assert!(!build_view(&s).update_check, "сеть выключена по умолчанию");
        let fx = apply(&mut s, decode(key::UPDATE_CHECK, 1).unwrap());
        assert!(fx.changed && fx.updates);
        assert!(s.updates.check_enabled && build_view(&s).update_check);
        assert_eq!(apply(&mut s, Change::UpdateCheck(true)), Effects::default());
    }

    #[test]
    fn autostart_switch() {
        let mut s = AppSettings::default();
        assert!(!build_view(&s).autostart);
        let fx = apply(&mut s, decode(key::AUTOSTART, 1).unwrap());
        assert!(fx.changed && fx.autostart);
        assert!(s.general.autostart && build_view(&s).autostart);
        assert_eq!(apply(&mut s, Change::Autostart(true)), Effects::default());
    }

    #[test]
    fn opacity_is_clamped() {
        let mut s = AppSettings::default();
        apply(&mut s, decode(key::OPACITY, 10).unwrap());
        assert_eq!(s.appearance.opacity_percent, MIN_OPACITY);
        apply(&mut s, decode(key::OPACITY, 500).unwrap());
        assert_eq!(s.appearance.opacity_percent, 100);
        apply(&mut s, decode(key::OPACITY, 85).unwrap());
        assert_eq!(s.appearance.opacity_percent, 85);
    }

    #[test]
    fn auto_save_switch_is_saved_immediately() {
        let mut s = AppSettings::default();
        s.general.auto_save = false;
        assert!(apply(&mut s, Change::AutoSave(true)).save_now);
        assert!(apply(&mut s, Change::AutoSave(false)).save_now);
        assert!(!apply(&mut s, Change::StartMinimized(true)).save_now);
    }

    #[test]
    fn custom_order_moves_and_normalizes_ranks() {
        let mut s = AppSettings {
            devices: vec![
                dev("c", "Наушники"),
                dev("a", "Клавиатура"),
                dev("b", "Мышь"),
            ],
            ..AppSettings::default()
        };
        s.monitoring.tray_priority = TrayPriority::Custom;
        let names = |s: &AppSettings| -> Vec<String> {
            build_view(s)
                .priority_rows
                .into_iter()
                .map(|r| r.name)
                .collect()
        };
        // Без рангов — по имени.
        assert_eq!(names(&s), ["Клавиатура", "Мышь", "Наушники"]);
        let mouse = s.devices[2].id.clone();
        assert!(move_device(&mut s, &mouse, true));
        assert_eq!(names(&s), ["Мышь", "Клавиатура", "Наушники"]);
        assert!(!move_device(&mut s, &mouse, true), "уже первое");
        let ranks: Vec<_> = s.devices.iter().map(|d| d.priority_rank).collect();
        assert!(ranks.iter().all(Option::is_some));
        let rows = build_view(&s).priority_rows;
        assert!(!rows[0].can_up && rows[0].can_down);
        assert!(rows[2].can_up && !rows[2].can_down);
        assert!(build_view(&s).custom_order);
        let phones = s.devices[0].id.clone();
        assert!(!move_device(&mut s, &phones, false), "уже последнее");
        assert!(!move_device(
            &mut s,
            &DeviceId::from_system_key(Transport::UsbHid, "zzz"),
            true
        ));
    }

    #[test]
    fn options_have_labels_for_every_value() {
        for lang in [Lang::Ru, Lang::En, Lang::Zh] {
            let o = options(&Catalog::load(lang));
            assert_eq!(o.themes.len(), THEMES.len());
            assert_eq!(o.card_sizes.len(), CARD_SIZES.len());
            assert_eq!(o.tray_styles.len(), TRAY_STYLES.len());
            assert_eq!(o.intervals.len(), INTERVALS.len());
            assert_eq!(o.thresholds.len(), THRESHOLDS.len());
            assert_eq!(o.tray_priorities.len(), TRAY_PRIORITIES.len());
            assert_eq!(o.languages.len(), LANGUAGES.len());
            for label in o
                .themes
                .iter()
                .chain(&o.tray_priorities)
                .chain(&o.card_sizes)
            {
                assert!(
                    !label.starts_with("settings."),
                    "{lang:?}: нет перевода {label}"
                );
            }
        }
        let ru = options(&Catalog::load(Lang::Ru));
        assert_eq!(ru.intervals[0], "5 с");
        assert_eq!(ru.intervals[4], "1 мин");
        assert_eq!(ru.thresholds[3], "Выключены");
    }
}
