//! Подготовка данных карточек устройств для интерфейса.
//!
//! Чистые функции без зависимости от Slint: преобразуют состояние монитора и
//! сохранённые настройки в готовые строки и флаги. Благодаря этому логика
//! отображения (неизвестный заряд — «—», а не 0%; устаревшие показания;
//! пользовательские имена) проверяется обычными тестами.

use wdbm_core::battery::DeviceMonitorState;
use wdbm_core::device::{DeviceKind, DisplayState};
use wdbm_core::i18n::Catalog;
use wdbm_core::settings::SavedDevice;
use wdbm_core::source::BatteryCapability;

/// Данные одной карточки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardView {
    pub id: String,
    pub name: String,
    pub subtitle: String,
    /// Значок (символ шрифта Segoe Fluent Icons / MDL2 Assets).
    pub icon: String,
    /// Уровень 0..=100, если известен.
    pub level: Option<u8>,
    pub level_text: String,
    pub state_text: String,
    /// Код состояния для цвета в интерфейсе (см. `state_code`).
    pub state_code: i32,
    pub updated_text: String,
    /// Показание не отражает текущее состояние.
    pub stale: bool,
    /// Показывать переключатель уведомлений: у устройства есть или может
    /// быть процент заряда. Для неподдерживаемых устройств переключатель
    /// скрыт — он бы ничего не делал.
    pub notify_available: bool,
    /// Уведомления о низком заряде включены для устройства.
    pub notify_on: bool,
}

/// Код состояния для интерфейса (совпадает с `app.slint`).
pub fn state_code(s: DisplayState) -> i32 {
    match s {
        DisplayState::Connected => 0,
        DisplayState::Disconnected => 1,
        DisplayState::Asleep => 2,
        DisplayState::Charging => 3,
        DisplayState::Full => 4,
        DisplayState::UnknownLevel => 5,
        DisplayState::ReadError => 6,
    }
}

/// Значок типа устройства (коды общие для Segoe Fluent Icons и MDL2 Assets).
pub fn kind_icon(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Mouse => "\u{E962}",
        DeviceKind::Keyboard => "\u{E765}",
        DeviceKind::Headset | DeviceKind::Headphones => "\u{E7F6}",
        DeviceKind::Gamepad => "\u{E7FC}",
        DeviceKind::Other => "\u{E772}",
    }
}

/// Значок пустого списка.
pub const EMPTY_ICON: &str = "\u{E772}";

/// Текст состояния «уровень неизвестен» с учётом причины: устройство не
/// поддерживается или Windows не сообщает заряд.
fn unknown_level_text(capability: Option<&BatteryCapability>, catalog: &Catalog) -> String {
    match capability {
        Some(cap @ BatteryCapability::Unsupported { reason_key, .. }) => {
            format!("{} · {}", catalog.t(cap.i18n_key()), catalog.t(reason_key))
        }
        Some(cap @ BatteryCapability::NotExposed) => catalog.t(cap.i18n_key()),
        _ => catalog.t(DisplayState::UnknownLevel.i18n_key()),
    }
}

/// Строит карточку устройства.
///
/// `capability` — результат последнего обнаружения (если устройство
/// обнаруживалось в этом сеансе).
pub fn build_card(
    state: &DeviceMonitorState,
    saved: Option<&SavedDevice>,
    capability: Option<&BatteryCapability>,
    catalog: &Catalog,
    utc_offset_secs: i64,
) -> CardView {
    let info = &state.info;
    let name = saved
        .map(|s| s.display_name().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| info.system_name.clone());

    let mut parts = vec![catalog.t(info.kind.i18n_key())];
    if let Some(m) = info.manufacturer.as_deref().filter(|m| !m.is_empty()) {
        parts.push(m.to_string());
    }
    parts.push(catalog.t(info.transport.i18n_key()));
    let subtitle = parts.join(" · ");

    let display = state.display_state();
    let level = state.displayed_level().map(|p| p.get());
    let level_text = match level {
        Some(v) => format!("{v}%"),
        None => catalog.t("card.unknown_level"),
    };

    let stale = state.is_stale() && level.is_some();
    let updated_text = match (state.last_success(), state.last_valid()) {
        (Some(t), _) if !stale => catalog.tf(
            "card.last_update",
            &[("time", &t.format_hms(utc_offset_secs))],
        ),
        (_, Some(r)) => format!(
            "{} · {}",
            catalog.tf(
                "card.last_update",
                &[("time", &r.at.format_hms(utc_offset_secs))]
            ),
            catalog.t("card.stale")
        ),
        (Some(t), None) => catalog.tf(
            "card.last_update",
            &[("time", &t.format_hms(utc_offset_secs))],
        ),
        (None, None) => catalog.t("card.never_updated"),
    };

    CardView {
        id: info.id.to_string(),
        name,
        subtitle,
        icon: kind_icon(info.kind).to_string(),
        level,
        level_text,
        state_text: match display {
            DisplayState::UnknownLevel => unknown_level_text(capability, catalog),
            other => catalog.t(other.i18n_key()),
        },
        state_code: state_code(display),
        updated_text,
        stale,
        notify_available: level.is_some()
            || matches!(capability, Some(BatteryCapability::Readable)),
        notify_on: saved.map(|d| d.notifications_enabled).unwrap_or(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wdbm_core::battery::{
        BatteryMonitor, MonitorConfig, PollOutcome, ReadError, ReadErrorKind,
    };
    use wdbm_core::device::{
        BatterySample, ChargeState, DeviceId, DeviceInfo, Percent, Transport, ValidReading,
    };
    use wdbm_core::i18n::Lang;
    use wdbm_core::time::Timestamp;

    fn setup() -> (BatteryMonitor, DeviceId) {
        let info = DeviceInfo {
            id: DeviceId::from_system_key(Transport::BluetoothLe, "x"),
            transport: Transport::BluetoothLe,
            kind: DeviceKind::Mouse,
            system_name: "MX Master 3".into(),
            manufacturer: Some("Logitech".into()),
            vendor_id: None,
            product_id: None,
        };
        let id = info.id.clone();
        let mut m = BatteryMonitor::new(MonitorConfig::default());
        m.upsert_device(info);
        (m, id)
    }

    #[test]
    fn unknown_level_shows_dash_not_zero() {
        let (m, id) = setup();
        let c = build_card(m.get(&id).unwrap(), None, None, &Catalog::load(Lang::Ru), 0);
        assert_eq!(c.level, None);
        assert_eq!(c.level_text, "—");
        assert!(!c.level_text.contains('0'));
        assert_eq!(c.updated_text, "Ещё не обновлялось");
        assert!(!c.notify_available, "без процента переключатель не нужен");
    }

    #[test]
    fn connected_card() {
        let (mut m, id) = setup();
        m.apply(
            &id,
            PollOutcome::Sample(BatterySample::known(
                Percent::try_from(64).unwrap(),
                ChargeState::Discharging,
            )),
            Timestamp(3600),
        );
        let c = build_card(m.get(&id).unwrap(), None, None, &Catalog::load(Lang::Ru), 0);
        assert_eq!(c.level, Some(64));
        assert_eq!(c.level_text, "64%");
        assert_eq!(c.state_text, "Подключено");
        assert_eq!(c.subtitle, "Мышь · Logitech · Bluetooth LE");
        assert_eq!(c.updated_text, "Обновлено: 01:00:00");
        assert!(!c.stale);
        assert!(c.notify_available);
        assert!(
            c.notify_on,
            "несохранённое устройство уведомляет по умолчанию"
        );
    }

    #[test]
    fn restored_reading_is_marked_stale() {
        let (mut m, id) = setup();
        m.restore_last_valid(
            &id,
            ValidReading {
                level: Percent::try_from(40).unwrap(),
                charge: ChargeState::Discharging,
                at: Timestamp(0),
            },
        );
        let c = build_card(m.get(&id).unwrap(), None, None, &Catalog::load(Lang::En), 0);
        assert!(c.stale);
        assert_eq!(c.state_code, state_code(DisplayState::Disconnected));
        assert!(c.updated_text.contains("last reading"));
    }

    #[test]
    fn read_error_card_keeps_level() {
        let (mut m, id) = setup();
        m.apply(
            &id,
            PollOutcome::Sample(BatterySample::known(
                Percent::try_from(50).unwrap(),
                ChargeState::Discharging,
            )),
            Timestamp(0),
        );
        for t in 1..=3 {
            m.apply(
                &id,
                PollOutcome::Error(ReadError::new(ReadErrorKind::Timeout, "t")),
                Timestamp(t * 30),
            );
        }
        let c = build_card(m.get(&id).unwrap(), None, None, &Catalog::load(Lang::En), 0);
        assert_eq!(c.state_code, state_code(DisplayState::ReadError));
        assert_eq!(c.level, Some(50));
        assert!(c.stale);
    }

    #[test]
    fn custom_name_wins() {
        let (m, id) = setup();
        let saved = SavedDevice {
            id: id.clone(),
            transport: Transport::BluetoothLe,
            kind: DeviceKind::Mouse,
            system_name: "MX Master 3".into(),
            custom_name: Some("Домашняя мышь".into()),
            manufacturer: None,
            vendor_id: None,
            product_id: None,
            manual: false,
            notifications_enabled: true,
            priority_rank: None,
            last_reading: None,
            last_alert_percent: None,
        };
        let c = build_card(
            m.get(&id).unwrap(),
            Some(&saved),
            None,
            &Catalog::load(Lang::Ru),
            0,
        );
        assert_eq!(c.name, "Домашняя мышь");
    }

    #[test]
    fn unsupported_device_explains_reason_and_shows_no_level() {
        let (mut m, id) = setup();
        m.apply(
            &id,
            PollOutcome::Sample(BatterySample::unknown_level(ChargeState::Unknown)),
            Timestamp(1000),
        );
        let cap = BatteryCapability::Unsupported {
            reason_key: "reason.no_documentation",
            detail: "Razer".into(),
        };
        let c = build_card(
            m.get(&id).unwrap(),
            None,
            Some(&cap),
            &Catalog::load(Lang::Ru),
            0,
        );
        assert_eq!(c.level, None);
        assert_eq!(c.level_text, "—");
        assert_eq!(
            c.state_text,
            "Не поддерживается · протокол производителя не документирован"
        );
        assert_eq!(c.state_code, state_code(DisplayState::UnknownLevel));
    }

    #[test]
    fn notify_switch_reflects_settings_and_capability() {
        let (m, id) = setup();
        let state = m.get(&id).unwrap();
        let c = build_card(
            state,
            None,
            Some(&BatteryCapability::Readable),
            &Catalog::load(Lang::Ru),
            0,
        );
        assert!(c.notify_available, "процент ещё не прочитан, но читается");
        let mut saved = SavedDevice {
            id: id.clone(),
            transport: Transport::BluetoothLe,
            kind: DeviceKind::Mouse,
            system_name: "MX Master 3".into(),
            custom_name: None,
            manufacturer: None,
            vendor_id: None,
            product_id: None,
            manual: false,
            notifications_enabled: false,
            priority_rank: None,
            last_reading: None,
            last_alert_percent: None,
        };
        let c = build_card(state, Some(&saved), None, &Catalog::load(Lang::Ru), 0);
        assert!(!c.notify_on);
        saved.notifications_enabled = true;
        let c = build_card(state, Some(&saved), None, &Catalog::load(Lang::Ru), 0);
        assert!(c.notify_on);
    }
}
