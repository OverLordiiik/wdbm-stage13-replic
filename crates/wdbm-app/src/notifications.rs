//! Уведомления о низком заряде (модуль notifications, ТЗ, раздел 9).
//!
//! Правила — в [`wdbm_core::notify`]: порог, без повтора без изменения
//! уровня, без уведомлений об отключённых, спящих и заряжающихся
//! устройствах, отдельный переключатель для каждого устройства.
//!
//! Этот модуль применяет правила ко всем устройствам монитора после каждого
//! прохода опроса, формирует текст уведомления из каталога локализации и
//! хранит в настройках уровень, о котором уже уведомили, чтобы перезапуск
//! не повторял то же уведомление. Показ уведомления Windows —
//! `platform::toast` (только Windows); XML уведомления строится здесь, чтобы
//! его можно было проверить тестами.

use wdbm_core::battery::BatteryMonitor;
use wdbm_core::device::DeviceId;
use wdbm_core::i18n::Catalog;
use wdbm_core::notify::{LowBatteryNotifier, NotifyInput};
use wdbm_core::settings::AppSettings;

/// Уведомление, готовое к показу.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub id: DeviceId,
    pub title: String,
    pub body: String,
}

/// Результат проверки.
#[derive(Debug, Default)]
pub struct AlertPass {
    pub alerts: Vec<Alert>,
    /// Изменилось сохраняемое состояние (`last_alert_percent`).
    pub settings_changed: bool,
}

/// Состояние уведомлений приложения.
#[derive(Debug, Default)]
pub struct Notifications {
    notifier: LowBatteryNotifier,
}

impl Notifications {
    /// Создаёт состояние и восстанавливает сохранённые уровни.
    pub fn new(settings: &AppSettings) -> Self {
        let mut notifier = LowBatteryNotifier::new();
        for d in &settings.devices {
            if let Some(level) = d.last_alert_percent {
                notifier.restore(&d.id, level);
            }
        }
        Notifications { notifier }
    }

    /// Проверяет все устройства монитора.
    pub fn evaluate(
        &mut self,
        monitor: &BatteryMonitor,
        settings: &mut AppSettings,
        catalog: &Catalog,
    ) -> AlertPass {
        let threshold = settings.monitoring.low_battery_threshold;
        let mut pass = AlertPass::default();
        for state in monitor.devices() {
            let id = &state.info.id;
            let saved = settings.find_device(id);
            // Устройство, которое ещё не сохранено, уведомляет по умолчанию.
            let enabled = saved.map(|d| d.notifications_enabled).unwrap_or(true);
            let input = NotifyInput {
                id,
                connection: state.connection(),
                level: state.last_valid().map(|r| r.level),
                charge: state.charge(),
                stale: state.is_stale(),
                enabled,
            };
            if let Some(alert) = self.notifier.evaluate(input, threshold) {
                let name = saved
                    .map(|d| d.display_name().to_string())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| state.info.system_name.clone());
                pass.alerts.push(Alert {
                    id: alert.id,
                    title: catalog.t("notify.title"),
                    body: catalog.tf(
                        "notify.low_battery",
                        &[("name", &name), ("percent", &alert.level.get().to_string())],
                    ),
                });
            }
            let current = self.notifier.notified_level(id);
            if let Some(d) = settings.find_device_mut(id) {
                if d.last_alert_percent != current {
                    d.last_alert_percent = current;
                    pass.settings_changed = true;
                }
            }
        }
        pass
    }

    /// Уровень, о котором уже уведомили.
    pub fn notified_level(&self, id: &DeviceId) -> Option<u8> {
        self.notifier.notified_level(id)
    }

    /// Забывает устройство (удалено пользователем).
    pub fn forget(&mut self, id: &DeviceId) {
        self.notifier.forget(id);
    }
}

/// Экранирование текста для XML уведомления (имя устройства задаёт
/// пользователь).
pub fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Управляющие символы недопустимы в XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// XML уведомления Windows (шаблон ToastGeneric: заголовок и текст).
pub fn toast_xml(title: &str, body: &str) -> String {
    format!(
        "<toast><visual><binding template=\"ToastGeneric\">\
         <text>{}</text><text>{}</text>\
         </binding></visual></toast>",
        escape_xml(title),
        escape_xml(body)
    )
}

/// Метка уведомления: новое уведомление о том же устройстве заменяет
/// старое в центре уведомлений. Метка — идентификатор устройства (хеш, без
/// адресов и серийных номеров), не длиннее 64 символов.
pub fn toast_tag(id: &DeviceId) -> String {
    id.as_str().chars().take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wdbm_core::battery::{MonitorConfig, PollOutcome};
    use wdbm_core::device::{
        BatterySample, ChargeState, DeviceInfo, DeviceKind, Percent, Transport,
    };
    use wdbm_core::i18n::Lang;
    use wdbm_core::notify::LowBatteryThreshold;
    use wdbm_core::settings::SavedDevice;
    use wdbm_core::time::Timestamp;

    fn info(key: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId::from_system_key(Transport::BluetoothLe, key),
            transport: Transport::BluetoothLe,
            kind: DeviceKind::Mouse,
            system_name: name.into(),
            manufacturer: None,
            vendor_id: None,
            product_id: None,
        }
    }

    fn saved(i: &DeviceInfo) -> SavedDevice {
        SavedDevice {
            id: i.id.clone(),
            transport: i.transport,
            kind: i.kind,
            system_name: i.system_name.clone(),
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

    fn sample(level: u8, charge: ChargeState) -> PollOutcome {
        PollOutcome::Sample(BatterySample::known(
            Percent::try_from(level).unwrap(),
            charge,
        ))
    }

    struct Fixture {
        monitor: BatteryMonitor,
        settings: AppSettings,
        catalog: Catalog,
        id: DeviceId,
        now: u64,
    }

    impl Fixture {
        fn new() -> Self {
            let i = info("mouse", "MX Master 3");
            let mut settings = AppSettings::default();
            settings.monitoring.low_battery_threshold = LowBatteryThreshold::P20;
            settings.devices.push(saved(&i));
            let mut monitor = BatteryMonitor::new(MonitorConfig::default());
            let id = i.id.clone();
            monitor.upsert_device(i);
            Fixture {
                monitor,
                settings,
                catalog: Catalog::load(Lang::Ru),
                id,
                now: 1_000,
            }
        }

        /// Опрос с постепенным изменением уровня (без скачков, которые
        /// монитор проверяет повторным чтением).
        fn poll(&mut self, outcome: PollOutcome) {
            self.now += 60;
            self.monitor.apply(&self.id, outcome, Timestamp(self.now));
        }

        fn run(&mut self, n: &mut Notifications) -> AlertPass {
            n.evaluate(&self.monitor, &mut self.settings, &self.catalog)
        }
    }

    #[test]
    fn low_battery_text_matches_spec() {
        let mut f = Fixture::new();
        let mut n = Notifications::new(&f.settings);
        f.poll(sample(30, ChargeState::Discharging));
        assert!(f.run(&mut n).alerts.is_empty());
        f.poll(sample(20, ChargeState::Discharging));
        let pass = f.run(&mut n);
        assert_eq!(pass.alerts.len(), 1);
        assert_eq!(
            pass.alerts[0].body,
            "Низкий заряд аккумулятора: MX Master 3 — 20%"
        );
        assert_eq!(pass.alerts[0].title, "Wireless Device Battery Monitor");
        assert!(pass.settings_changed);
        assert_eq!(f.settings.devices[0].last_alert_percent, Some(20));
        // Тот же уровень — без повтора и без записи настроек.
        f.poll(sample(20, ChargeState::Discharging));
        let pass = f.run(&mut n);
        assert!(pass.alerts.is_empty());
        assert!(!pass.settings_changed);
    }

    #[test]
    fn custom_name_is_used() {
        let mut f = Fixture::new();
        f.settings.devices[0].custom_name = Some("Офисная мышь".into());
        let mut n = Notifications::new(&f.settings);
        f.poll(sample(10, ChargeState::Discharging));
        let pass = f.run(&mut n);
        assert_eq!(
            pass.alerts[0].body,
            "Низкий заряд аккумулятора: Офисная мышь — 10%"
        );
    }

    #[test]
    fn no_alert_after_restart_at_same_level() {
        let mut f = Fixture::new();
        f.settings.devices[0].last_alert_percent = Some(15);
        let mut n = Notifications::new(&f.settings);
        f.poll(sample(15, ChargeState::Discharging));
        assert!(f.run(&mut n).alerts.is_empty());
        f.poll(sample(10, ChargeState::Discharging));
        assert_eq!(f.run(&mut n).alerts.len(), 1);
    }

    #[test]
    fn restored_stale_reading_does_not_alert() {
        let mut f = Fixture::new();
        let mut n = Notifications::new(&f.settings);
        f.monitor.restore_last_valid(
            &f.id,
            wdbm_core::device::ValidReading {
                level: Percent::try_from(5).unwrap(),
                charge: ChargeState::Discharging,
                at: Timestamp(10),
            },
        );
        assert!(
            f.run(&mut n).alerts.is_empty(),
            "последнее показание из файла"
        );
    }

    #[test]
    fn disconnected_and_charging_devices_do_not_alert() {
        let mut f = Fixture::new();
        let mut n = Notifications::new(&f.settings);
        f.poll(sample(10, ChargeState::Charging));
        assert!(f.run(&mut n).alerts.is_empty(), "заряжается");
        f.poll(PollOutcome::NotPresent);
        f.poll(PollOutcome::NotPresent);
        f.poll(PollOutcome::NotPresent);
        assert!(f.run(&mut n).alerts.is_empty(), "отключено");
        f.poll(PollOutcome::Asleep);
        assert!(f.run(&mut n).alerts.is_empty(), "спит");
    }

    #[test]
    fn charging_rearms_and_clears_saved_level() {
        let mut f = Fixture::new();
        let mut n = Notifications::new(&f.settings);
        f.poll(sample(10, ChargeState::Discharging));
        assert_eq!(f.run(&mut n).alerts.len(), 1);
        f.poll(sample(10, ChargeState::Charging));
        let pass = f.run(&mut n);
        assert!(pass.alerts.is_empty());
        assert!(pass.settings_changed);
        assert_eq!(f.settings.devices[0].last_alert_percent, None);
        f.poll(sample(10, ChargeState::Discharging));
        assert_eq!(f.run(&mut n).alerts.len(), 1, "снято с зарядки");
    }

    #[test]
    fn per_device_switch_and_threshold_off() {
        let mut f = Fixture::new();
        f.settings.devices[0].notifications_enabled = false;
        let mut n = Notifications::new(&f.settings);
        f.poll(sample(5, ChargeState::Discharging));
        assert!(f.run(&mut n).alerts.is_empty(), "выключено для устройства");
        f.settings.devices[0].notifications_enabled = true;
        f.settings.monitoring.low_battery_threshold = LowBatteryThreshold::Off;
        assert!(f.run(&mut n).alerts.is_empty(), "порог «отключено»");
        f.settings.monitoring.low_battery_threshold = LowBatteryThreshold::P10;
        assert_eq!(f.run(&mut n).alerts.len(), 1);
    }

    #[test]
    fn unknown_level_never_alerts() {
        let mut f = Fixture::new();
        let mut n = Notifications::new(&f.settings);
        f.poll(PollOutcome::Sample(BatterySample::unknown_level(
            ChargeState::Discharging,
        )));
        assert!(f.run(&mut n).alerts.is_empty());
    }

    #[test]
    fn unsaved_device_alerts_without_touching_settings() {
        let mut f = Fixture::new();
        f.settings.devices.clear();
        let mut n = Notifications::new(&f.settings);
        f.poll(sample(10, ChargeState::Discharging));
        let pass = f.run(&mut n);
        assert_eq!(pass.alerts.len(), 1);
        assert!(!pass.settings_changed);
        assert!(f.settings.devices.is_empty());
    }

    #[test]
    fn forget_rearms() {
        let mut f = Fixture::new();
        let mut n = Notifications::new(&f.settings);
        f.poll(sample(10, ChargeState::Discharging));
        assert_eq!(f.run(&mut n).alerts.len(), 1);
        n.forget(&f.id);
        assert_eq!(f.run(&mut n).alerts.len(), 1);
    }

    #[test]
    fn xml_is_escaped() {
        let x = toast_xml("T", "Мышь <\"A&B\"> 'x'\u{0007}");
        assert_eq!(
            x,
            "<toast><visual><binding template=\"ToastGeneric\">\
             <text>T</text><text>Мышь &lt;&quot;A&amp;B&quot;&gt; &apos;x&apos;</text>\
             </binding></visual></toast>"
        );
    }

    #[test]
    fn tag_is_device_hash() {
        let id = DeviceId::from_system_key(Transport::BluetoothLe, "AA:BB:CC:DD:EE:FF");
        let tag = toast_tag(&id);
        assert!(tag.len() <= 64);
        assert!(!tag.to_lowercase().contains("aa:bb"));
        assert!(tag.starts_with("ble:"));
    }
}
