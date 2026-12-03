//! Данные для трея: какое устройство показать и текст подсказки.

use wdbm_core::battery::BatteryMonitor;
use wdbm_core::device::{ChargeState, ConnectionState};
use wdbm_core::i18n::Catalog;
use wdbm_core::priority::{select_tray_device, TrayCandidate};
use wdbm_core::settings::AppSettings;

use super::render::TrayVisual;

/// Ограничение Windows на длину подсказки значка (NOTIFYICONDATAW::szTip —
/// 128 символов UTF-16 вместе с завершающим нулём).
pub const TOOLTIP_MAX_UTF16: usize = 127;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayModel {
    pub visual: TrayVisual,
    pub tooltip: String,
}

/// Собирает модель трея из состояния монитора и настроек.
pub fn build(monitor: &BatteryMonitor, settings: &AppSettings, catalog: &Catalog) -> TrayModel {
    let names: Vec<(String, &wdbm_core::battery::DeviceMonitorState)> = monitor
        .devices()
        .map(|s| {
            let name = settings
                .find_device(&s.info.id)
                .map(|d| d.display_name().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| s.info.system_name.clone());
            (name, s)
        })
        .collect();

    let candidates: Vec<TrayCandidate> = names
        .iter()
        .map(|(_, s)| TrayCandidate {
            id: &s.info.id,
            kind: s.info.kind,
            // Для трея — только свежие показания: устаревшее значение
            // отключённого устройства не должно выглядеть как текущее.
            level: if s.is_stale() {
                None
            } else {
                s.displayed_level()
            },
            connected: s.connection() == ConnectionState::Connected,
            custom_rank: settings
                .find_device(&s.info.id)
                .and_then(|d| d.priority_rank),
        })
        .collect();

    let selected = select_tray_device(&candidates, settings.monitoring.tray_priority);
    let visual = match selected {
        Some(c) => {
            let state = monitor.get(c.id);
            TrayVisual {
                has_device: true,
                level: c.level.map(|p| p.get()),
                charging: state.is_some_and(|s| s.charge() == ChargeState::Charging),
            }
        }
        None => TrayVisual::NONE,
    };

    // Подсказка: подключённые устройства первыми, затем по имени.
    let mut rows: Vec<(bool, &str, String)> = names
        .iter()
        .map(|(name, s)| {
            let connected = s.connection() == ConnectionState::Connected;
            let detail = match (connected, s.displayed_level(), s.is_stale()) {
                (true, Some(level), false) => format!("{}%", level.get()),
                _ => catalog.t(s.display_state().i18n_key()),
            };
            (connected, name.as_str(), detail)
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));

    let mut lines = vec![catalog.t("app.title")];
    if rows.is_empty() {
        lines.push(catalog.t("tray.no_devices"));
    }
    let mut tooltip = lines.join("\n");
    for (i, (_, name, detail)) in rows.iter().enumerate() {
        let line = format!("\n{name}: {detail}");
        let remaining = rows.len() - i;
        let more = format!(
            "\n{}",
            catalog.tf("tray.more", &[("count", &remaining.to_string())])
        );
        // Оставляем место для строки «и ещё N», если не всё поместится.
        let budget = if remaining > 1 {
            TOOLTIP_MAX_UTF16.saturating_sub(utf16_len(&more))
        } else {
            TOOLTIP_MAX_UTF16
        };
        if utf16_len(&tooltip) + utf16_len(&line) <= budget {
            tooltip.push_str(&line);
        } else {
            if utf16_len(&tooltip) + utf16_len(&more) <= TOOLTIP_MAX_UTF16 {
                tooltip.push_str(&more);
            }
            break;
        }
    }
    TrayModel {
        visual,
        tooltip: truncate_utf16(&tooltip, TOOLTIP_MAX_UTF16),
    }
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Обрезает строку до `max` единиц UTF-16 по границе символа.
pub fn truncate_utf16(s: &str, max: usize) -> String {
    if utf16_len(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let n = ch.len_utf16();
        if used + n > max.saturating_sub(1) {
            break;
        }
        out.push(ch);
        used += n;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use wdbm_core::battery::{MonitorConfig, PollOutcome};
    use wdbm_core::device::{BatterySample, DeviceId, DeviceInfo, DeviceKind, Percent, Transport};
    use wdbm_core::i18n::Lang;
    use wdbm_core::priority::TrayPriority;
    use wdbm_core::time::Timestamp;

    fn add(m: &mut BatteryMonitor, key: &str, kind: DeviceKind, name: &str) -> DeviceId {
        let info = DeviceInfo {
            id: DeviceId::from_system_key(Transport::UsbHid, key),
            transport: Transport::UsbHid,
            kind,
            system_name: name.into(),
            manufacturer: None,
            vendor_id: None,
            product_id: None,
        };
        let id = info.id.clone();
        m.upsert_device(info);
        id
    }

    fn sample(m: &mut BatteryMonitor, id: &DeviceId, v: u8, charge: ChargeState) {
        m.apply(
            id,
            PollOutcome::Sample(BatterySample::known(Percent::try_from(v).unwrap(), charge)),
            Timestamp(0),
        );
    }

    #[test]
    fn empty_monitor() {
        let m = BatteryMonitor::new(MonitorConfig::default());
        let model = build(&m, &AppSettings::default(), &Catalog::load(Lang::Ru));
        assert_eq!(model.visual, TrayVisual::NONE);
        assert!(model.tooltip.contains("Нет подключённых устройств"));
    }

    #[test]
    fn selects_by_priority_and_lists_all() {
        let mut m = BatteryMonitor::new(MonitorConfig::default());
        let mouse = add(&mut m, "m", DeviceKind::Mouse, "Mouse");
        let kbd = add(&mut m, "k", DeviceKind::Keyboard, "Keyboard");
        sample(&mut m, &mouse, 80, ChargeState::Discharging);
        sample(&mut m, &kbd, 15, ChargeState::Charging);

        let mut s = AppSettings::default();
        s.monitoring.tray_priority = TrayPriority::Mouse;
        let model = build(&m, &s, &Catalog::load(Lang::En));
        assert_eq!(model.visual.level, Some(80));
        assert!(!model.visual.charging);
        assert!(model.tooltip.contains("Mouse: 80%"));
        assert!(model.tooltip.contains("Keyboard: 15%"));

        s.monitoring.tray_priority = TrayPriority::Keyboard;
        let model = build(&m, &s, &Catalog::load(Lang::En));
        assert_eq!(model.visual.level, Some(15));
        assert!(model.visual.charging);
    }

    #[test]
    fn disconnected_stale_reading_is_not_shown_as_current() {
        let mut m = BatteryMonitor::new(MonitorConfig::default());
        let id = add(&mut m, "m", DeviceKind::Mouse, "Mouse");
        sample(&mut m, &id, 50, ChargeState::Discharging);
        m.apply(&id, PollOutcome::NotPresent, Timestamp(30));
        let model = build(&m, &AppSettings::default(), &Catalog::load(Lang::En));
        assert_eq!(model.visual, TrayVisual::NONE);
        assert!(model.tooltip.contains("Mouse: Disconnected"));
        assert!(!model.tooltip.contains("50%"));
    }

    #[test]
    fn tooltip_respects_windows_limit() {
        let mut m = BatteryMonitor::new(MonitorConfig::default());
        for i in 0..20 {
            let id = add(
                &mut m,
                &format!("d{i}"),
                DeviceKind::Mouse,
                &format!("Очень длинное имя устройства номер {i}"),
            );
            sample(&mut m, &id, 50, ChargeState::Discharging);
        }
        let model = build(&m, &AppSettings::default(), &Catalog::load(Lang::Ru));
        assert!(utf16_len(&model.tooltip) <= TOOLTIP_MAX_UTF16);
        assert!(model.tooltip.contains("ещё"), "{}", model.tooltip);
    }

    #[test]
    fn truncate_keeps_char_boundaries() {
        let s = "😀".repeat(100);
        let t = truncate_utf16(&s, 11);
        assert!(utf16_len(&t) <= 11);
        assert!(t.ends_with('…'));
        assert_eq!(truncate_utf16("short", 127), "short");
    }
}
