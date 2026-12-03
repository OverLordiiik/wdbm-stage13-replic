//! Диагностика в приложении: сбор отчёта, строки вкладки «Диагностика»,
//! сохранение в файл.
//!
//! Файл с отчётом создаёт только пользователь (кнопка «Сохранить отчёт»);
//! папка — `<данные>\reports`. Программа ничего никуда не отправляет.
//!
//! Устройства HID: подробно описываются только те, что связаны с работой
//! программы (стандартный отчёт о заряде или известный приёмник). Прочие
//! устройства учитываются только числом — сведения о посторонних USB-
//! устройствах не собираются.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use wdbm_core::battery::BatteryMonitor;
use wdbm_core::device::DeviceId;
use wdbm_core::diagnostics::{
    self as core_diag, Format, HidDeviceDiag, HidInterfaceDiag, Report, SettingsDiag,
};
use wdbm_core::i18n::Catalog;
use wdbm_core::logging::{format_iso_utc, redact};
use wdbm_core::settings::AppSettings;
use wdbm_core::source::BatteryCapability;
use wdbm_core::time::Timestamp;
use wdbm_core::{fsx, APP_VERSION};
use wdbm_protocols::hid::{classify, group, Classification, HidInterfaceRecord};

/// Подкаталог данных для сохранённых отчётов.
pub const REPORTS_DIR: &str = "reports";
/// Сколько байт с конца журнала читается для отчёта.
const LOG_READ_BYTES: u64 = 64 * 1024;

/// Результат проверки HID.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HidScan {
    pub devices: Vec<HidDeviceDiag>,
    pub other: usize,
}

/// Состояние проверки HID на вкладке.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HidState {
    /// Ещё не запрашивалась.
    NotRun,
    Loading,
    /// Проверка HID на этой системе невозможна (не Windows).
    #[cfg_attr(windows, allow(dead_code))]
    Unavailable,
    Failed(String),
    Ready(HidScan),
}

/// Перечисление HID-интерфейсов (только чтение, Windows).
#[cfg(windows)]
pub fn scan_hid() -> HidState {
    match crate::platform::hid::enumerate() {
        Ok(records) => HidState::Ready(summarize_hid(records)),
        Err(e) => HidState::Failed(e),
    }
}

#[cfg(not(windows))]
pub fn scan_hid() -> HidState {
    HidState::Unavailable
}

/// Группирует интерфейсы в физические устройства и оставляет сведения
/// только о тех, что связаны с работой программы.
pub fn summarize_hid(records: Vec<HidInterfaceRecord>) -> HidScan {
    let mut scan = HidScan::default();
    for dev in group(records) {
        let (class, detail) = match classify(&dev) {
            Classification::StandardBattery => ("standard_battery", None),
            Classification::Vendor(id) => (
                "vendor_protocol",
                Some(format!(
                    "{}, support level: {:?}. {}",
                    id.family.display_name(),
                    id.support,
                    id.note
                )),
            ),
            Classification::NotRelevant => {
                scan.other += 1;
                continue;
            }
        };
        let manufacturer = dev
            .interfaces
            .iter()
            .filter_map(|i| i.info.manufacturer.as_deref())
            .find(|s| !s.trim().is_empty())
            .map(str::to_string);
        scan.devices.push(HidDeviceDiag {
            vendor_id: dev.vendor_id(),
            product_id: dev.product_id(),
            manufacturer,
            product: dev.product().map(str::to_string),
            instance: dev.key.clone(),
            class,
            class_detail: detail,
            interfaces: dev
                .interfaces
                .iter()
                .map(|i| HidInterfaceDiag {
                    usage_page: i.info.usage_page,
                    usage: i.info.usage,
                    interface_number: i.info.interface_number.or(i.path_info.interface_number),
                    battery_report: i.battery.is_some(),
                })
                .collect(),
        });
    }
    scan.devices
        .sort_by_key(|d| (d.vendor_id, d.product_id, d.instance.clone()));
    scan
}

/// Последние строки журнала (журнал уже не содержит личных данных; здесь
/// маскирование применяется ещё раз).
pub fn read_log_tail(log_file: &Path, lines: usize) -> Vec<String> {
    let Ok(mut f) = fs::File::open(log_file) else {
        return Vec::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(LOG_READ_BYTES);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if f.take(LOG_READ_BYTES).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0 {
        // Первая строка могла быть обрезана посередине.
        if let Some(pos) = text.find('\n') {
            text.drain(..=pos);
        }
    }
    core_diag::tail_lines(&text, lines)
        .into_iter()
        .map(|l| redact(&l))
        .collect()
}

/// Всё, что нужно для отчёта.
pub struct Inputs<'a> {
    pub monitor: &'a BatteryMonitor,
    pub capabilities: &'a HashMap<DeviceId, BatteryCapability>,
    pub settings: &'a AppSettings,
    pub hid: &'a HidState,
    pub scan_errors: &'a [String],
    pub last_scan: Option<Timestamp>,
    pub log_tail: Vec<String>,
    pub now: Timestamp,
}

/// Собирает отчёт. Идентификаторы не скрыты — скрытие выполняет
/// [`Report::hide_identifiers`] перед сохранением.
pub fn build_report(i: Inputs<'_>) -> Report {
    let m = &i.settings.monitoring;
    let (hid_devices, hid_other) = match i.hid {
        HidState::Ready(s) => (s.devices.clone(), s.other),
        _ => (Vec::new(), 0),
    };
    Report {
        generated: i.now,
        app_version: APP_VERSION.to_string(),
        hidden: false,
        settings: SettingsDiag {
            bluetooth: m.categories.bluetooth,
            usb_hid: m.categories.usb_hid,
            receivers: m.categories.receivers,
            interval_secs: m.interval_secs.secs(),
            threshold: match m.low_battery_threshold.percent() {
                Some(p) => format!("{p}%"),
                None => "off".to_string(),
            },
            updates_check: i.settings.updates.check_enabled,
        },
        devices: core_diag::collect_devices(i.monitor, i.capabilities),
        hid_devices,
        hid_other,
        source_errors: i.scan_errors.to_vec(),
        last_scan: i.last_scan,
        log_tail: i.log_tail,
    }
}

// ---------------------------------------------------------------------------
// Строки вкладки
// ---------------------------------------------------------------------------

/// Вид строки на экране.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Section = 0,
    Item = 1,
    Detail = 2,
    Problem = 3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: RowKind,
    pub text: String,
}

fn row(kind: RowKind, text: impl Into<String>) -> Row {
    Row {
        kind,
        text: text.into(),
    }
}

/// Строки для экрана. Идентификаторы экземпляров и серийные номера на
/// экране не показываются.
pub fn rows(r: &Report, hid: &HidState, c: &Catalog) -> Vec<Row> {
    let mut v = Vec::new();
    let time = r
        .last_scan
        .map(format_iso_utc)
        .unwrap_or_else(|| c.t("diag.never"));
    let hid_count = match hid {
        HidState::Ready(s) => s.devices.len().to_string(),
        _ => "—".to_string(),
    };
    v.push(row(
        RowKind::Detail,
        c.tf(
            "diag.row.summary",
            &[
                ("devices", &r.devices.len().to_string()),
                ("hid", &hid_count),
                ("time", &time),
            ],
        ),
    ));

    v.push(row(RowKind::Section, c.t("diag.section_devices_short")));
    if r.devices.is_empty() {
        v.push(row(RowKind::Detail, c.t("diag.row.no_devices")));
    }
    for d in &r.devices {
        v.push(row(
            RowKind::Item,
            c.tf(
                "diag.row.device",
                &[
                    ("name", &d.name),
                    ("state", &c.t(d.display_state.i18n_key())),
                ],
            ),
        ));
        let level = match d.level {
            Some(l) => format!("{l}%"),
            None => c.t("diag.level_unknown"),
        };
        v.push(row(
            RowKind::Detail,
            c.tf(
                "diag.row.device_detail",
                &[
                    ("transport", &c.t(d.transport.i18n_key())),
                    ("capability", &core_diag::capability_text(&d.capability, c)),
                    ("level", &level),
                ],
            ),
        ));
        if let Some(e) = &d.last_error {
            v.push(row(
                RowKind::Problem,
                c.tf("diag.row.error", &[("error", e)]),
            ));
        }
    }

    v.push(row(RowKind::Section, c.t("diag.section_hid_short")));
    match hid {
        HidState::NotRun | HidState::Loading => {
            v.push(row(RowKind::Detail, c.t("diag.row.hid_loading")));
        }
        HidState::Unavailable => v.push(row(RowKind::Detail, c.t("diag.row.hid_unavailable"))),
        HidState::Failed(e) => v.push(row(
            RowKind::Problem,
            c.tf("diag.row.hid_failed", &[("error", e)]),
        )),
        HidState::Ready(s) => {
            if s.devices.is_empty() {
                v.push(row(RowKind::Detail, c.t("diag.none")));
            }
            for h in &s.devices {
                let name = h.product.as_deref().unwrap_or("—");
                let vidpid = format!("{:04X}:{:04X}", h.vendor_id, h.product_id);
                v.push(row(
                    RowKind::Item,
                    c.tf("diag.row.hid", &[("name", name), ("vidpid", &vidpid)]),
                ));
                let mut detail = c.t(&format!("diag.class.{}", h.class));
                if let Some(d) = &h.class_detail {
                    detail.push_str(" — ");
                    detail.push_str(d);
                }
                v.push(row(RowKind::Detail, detail));
            }
            v.push(row(
                RowKind::Detail,
                c.tf("diag.hid_other", &[("n", &s.other.to_string())]),
            ));
        }
    }

    if !r.source_errors.is_empty() {
        v.push(row(RowKind::Section, c.t("diag.section_errors_short")));
        for e in &r.source_errors {
            v.push(row(
                RowKind::Problem,
                c.tf("diag.row.scan_error", &[("error", e)]),
            ));
        }
    }
    v
}

// ---------------------------------------------------------------------------
// Сохранение
// ---------------------------------------------------------------------------

/// Сохраняет отчёт в `<dir>\reports\wdbm-diagnostics-….txt|json`.
/// Если `hide` — серийные номера и Bluetooth-адреса скрываются.
/// Возвращает путь к файлу.
pub fn export(
    mut report: Report,
    hide: bool,
    format: Format,
    c: &Catalog,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    if hide {
        report.hide_identifiers();
    }
    let text = match format {
        Format::Txt => core_diag::to_txt(&report, c),
        Format::Json => core_diag::to_json(&report),
    };
    let dir = data_dir.join(REPORTS_DIR);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(core_diag::file_name(report.generated, format));
    fsx::atomic_write(&path, text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Имя файла без пути — его показывают в сообщении (путь содержит имя
/// пользователя).
pub fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wdbm_core::battery::{MonitorConfig, PollOutcome};
    use wdbm_core::device::{
        BatterySample, ChargeState, DeviceInfo, DeviceKind, Percent, Transport,
    };
    use wdbm_core::i18n::Lang;
    use wdbm_protocols::hid::PathInfo;
    use wdbm_protocols::HidInterfaceInfo;

    const SERIAL: &str = "SN9876543210";

    fn record(
        vid: u16,
        pid: u16,
        page: u16,
        usage: u16,
        mi: u8,
        product: &str,
        key: &str,
    ) -> HidInterfaceRecord {
        HidInterfaceRecord {
            path: format!("\\\\?\\hid#vid_{vid:04x}&pid_{pid:04x}&mi_{mi:02x}#7&1&0&0000#{{guid}}"),
            info: HidInterfaceInfo {
                vendor_id: vid,
                product_id: pid,
                usage_page: Some(page),
                usage: Some(usage),
                interface_number: Some(mi),
                product: Some(product.to_string()),
                manufacturer: Some("Vendor".to_string()),
            },
            path_info: PathInfo {
                vendor_id: Some(vid),
                product_id: Some(pid),
                interface_number: Some(mi),
                collection: None,
                bluetooth: false,
            },
            physical_key: key.to_string(),
            battery: None,
        }
    }

    fn records() -> Vec<HidInterfaceRecord> {
        let rx = format!("USB\\VID_046D&PID_C52B\\{SERIAL}");
        vec![
            // Приёмник Logitech Unifying (известное семейство).
            record(0x046D, 0xC52B, 0xFF00, 1, 2, "USB Receiver", &rx),
            // Посторонняя проводная клавиатура: не должна попасть в отчёт.
            record(
                0x1234,
                0x5678,
                0x01,
                6,
                0,
                "Secret Office Keyboard",
                "USB\\VID_1234&PID_5678\\OFFICE-123",
            ),
            record(
                0x1234,
                0x9999,
                0x01,
                2,
                0,
                "Private Mouse",
                "USB\\VID_1234&PID_9999\\PRIV-1",
            ),
        ]
    }

    #[test]
    fn hid_report_lists_only_relevant_devices() {
        let scan = summarize_hid(records());
        assert_eq!(scan.devices.len(), 1);
        assert_eq!(scan.other, 2);
        let d = &scan.devices[0];
        assert_eq!((d.vendor_id, d.product_id), (0x046D, 0xC52B));
        assert_eq!(d.class, "vendor_protocol");
        assert!(d.class_detail.as_deref().unwrap_or("").contains("Logitech"));
        assert_eq!(d.interfaces[0].interface_number, Some(2));
        // Сведений о прочих устройствах нет нигде.
        let dump = format!("{scan:?}");
        for secret in [
            "Secret Office Keyboard",
            "Private Mouse",
            "OFFICE-123",
            "PRIV-1",
        ] {
            assert!(!dump.contains(secret), "{secret}");
        }
    }

    fn inputs<'a>(
        monitor: &'a BatteryMonitor,
        caps: &'a HashMap<DeviceId, BatteryCapability>,
        settings: &'a AppSettings,
        hid: &'a HidState,
    ) -> Inputs<'a> {
        Inputs {
            monitor,
            capabilities: caps,
            settings,
            hid,
            scan_errors: &[],
            last_scan: Some(Timestamp(1_796_019_000)),
            log_tail: vec!["INFO started".into()],
            now: Timestamp(1_796_019_600),
        }
    }

    fn monitor_with_device() -> (BatteryMonitor, HashMap<DeviceId, BatteryCapability>) {
        let mut m = BatteryMonitor::new(MonitorConfig::default());
        let id = DeviceId::from_system_key(Transport::BluetoothLe, "AA:BB:CC:DD:EE:FF");
        m.upsert_device(DeviceInfo {
            id: id.clone(),
            transport: Transport::BluetoothLe,
            kind: DeviceKind::Keyboard,
            system_name: "Keys".into(),
            manufacturer: None,
            vendor_id: None,
            product_id: None,
        });
        m.apply(
            &id,
            PollOutcome::Sample(BatterySample::known(
                Percent::new(80).unwrap(),
                ChargeState::Discharging,
            )),
            Timestamp(1_796_018_000),
        );
        let mut caps = HashMap::new();
        caps.insert(id, BatteryCapability::Readable);
        (m, caps)
    }

    #[test]
    fn rows_show_state_without_instance_ids() {
        let (m, caps) = monitor_with_device();
        let settings = AppSettings::default();
        let hid = HidState::Ready(summarize_hid(records()));
        let r = build_report(inputs(&m, &caps, &settings, &hid));
        for lang in [Lang::Ru, Lang::En, Lang::Zh] {
            let c = Catalog::load(lang);
            let rows = rows(&r, &hid, &c);
            let all: String = rows.iter().map(|r| r.text.clone() + "\n").collect();
            assert!(all.contains("Keys") && all.contains("80%"), "{all}");
            assert!(all.contains("046D:C52B"));
            assert!(!all.contains(SERIAL), "серийный номер на экране");
            assert!(!all.contains("diag."), "нет перевода: {all}");
            assert!(rows.iter().any(|r| r.kind == RowKind::Section));
        }
    }

    #[test]
    fn rows_for_hid_states() {
        let (m, caps) = monitor_with_device();
        let settings = AppSettings::default();
        let c = Catalog::load(Lang::En);
        for (state, needle) in [
            (HidState::Loading, "Checking"),
            (HidState::NotRun, "Checking"),
            (HidState::Unavailable, "only on Windows"),
            (HidState::Failed("code 5".into()), "code 5"),
        ] {
            let r = build_report(inputs(&m, &caps, &settings, &state));
            let text: String = rows(&r, &state, &c)
                .iter()
                .map(|r| r.text.clone())
                .collect();
            assert!(text.contains(needle), "{needle}: {text}");
            assert!(r.hid_devices.is_empty());
        }
    }

    #[test]
    fn empty_monitor_says_so() {
        let m = BatteryMonitor::new(MonitorConfig::default());
        let caps = HashMap::new();
        let settings = AppSettings::default();
        let hid = HidState::Unavailable;
        let r = build_report(inputs(&m, &caps, &settings, &hid));
        let c = Catalog::load(Lang::En);
        let text: String = rows(&r, &hid, &c).iter().map(|r| r.text.clone()).collect();
        assert!(text.contains("No devices found yet"));
    }

    #[test]
    fn scan_errors_are_listed() {
        let (m, caps) = monitor_with_device();
        let settings = AppSettings::default();
        let hid = HidState::Unavailable;
        let mut i = inputs(&m, &caps, &settings, &hid);
        let errs = vec!["bluetooth: radio is off".to_string()];
        i.scan_errors = &errs;
        let r = build_report(i);
        let c = Catalog::load(Lang::En);
        let rs = rows(&r, &hid, &c);
        assert!(rs
            .iter()
            .any(|r| r.kind == RowKind::Problem && r.text.contains("radio is off")));
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let p = std::env::temp_dir().join(format!("wdbm-diag-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn export_writes_file_and_hides_identifiers() {
        let (m, caps) = monitor_with_device();
        let settings = AppSettings::default();
        let hid = HidState::Ready(summarize_hid(records()));
        let report = build_report(inputs(&m, &caps, &settings, &hid));
        let tmp = TempDir::new("export");
        let c = Catalog::load(Lang::En);

        let hidden = export(report.clone(), true, Format::Txt, &c, &tmp.0).unwrap();
        assert!(hidden.starts_with(tmp.0.join(REPORTS_DIR)));
        let text = fs::read_to_string(&hidden).unwrap();
        assert!(!text.contains(SERIAL) && text.contains("<hidden>"));
        assert!(text.contains("Keys") && text.contains("046D:C52B"));

        let json_path = export(report.clone(), true, Format::Json, &c, &tmp.0).unwrap();
        assert_eq!(json_path.extension().unwrap(), "json");
        let json = fs::read_to_string(&json_path).unwrap();
        assert!(!json.contains(SERIAL));
        assert!(json.contains("\"identifiers_hidden\":true"));

        // Без скрытия идентификатор экземпляра сохраняется.
        let open = export(report, false, Format::Txt, &c, &tmp.0).unwrap();
        assert!(fs::read_to_string(&open).unwrap().contains(SERIAL));
        // Лишних временных файлов нет.
        for e in fs::read_dir(tmp.0.join(REPORTS_DIR)).unwrap() {
            let n = e.unwrap().file_name().to_string_lossy().into_owned();
            assert!(n.starts_with("wdbm-diagnostics-"), "{n}");
        }
    }

    #[test]
    fn export_fails_with_message_when_folder_is_a_file() {
        let tmp = TempDir::new("fail");
        fs::write(tmp.0.join(REPORTS_DIR), b"x").unwrap();
        let c = Catalog::load(Lang::En);
        let err = export(Report::default(), true, Format::Txt, &c, &tmp.0).unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn log_tail_is_limited_and_redacted() {
        let tmp = TempDir::new("log");
        let path = tmp.0.join("wdbm.log");
        let mut text = String::new();
        for n in 0..400 {
            text.push_str(&format!("2026-12-02T09:14:00Z INFO line {n}\n"));
        }
        text.push_str("2026-12-02T09:14:01Z WARN C:\\Users\\alice\\AppData\\x AA:BB:CC:DD:EE:FF\n");
        fs::write(&path, text).unwrap();
        let tail = read_log_tail(&path, 150);
        assert_eq!(tail.len(), 150);
        let last = tail.last().unwrap();
        assert!(!last.contains("alice"), "{last}");
        assert!(!last.contains("AA:BB:CC:DD"), "{last}");
        assert!(read_log_tail(&tmp.0.join("missing.log"), 10).is_empty());
    }

    #[test]
    fn log_tail_of_a_big_file_skips_the_cut_line() {
        let tmp = TempDir::new("bigLog");
        let path = tmp.0.join("wdbm.log");
        let mut text = String::new();
        let mut n = 0;
        while text.len() < 200_000 {
            text.push_str(&format!("2026-12-02T09:14:00Z INFO line number {n}\n"));
            n += 1;
        }
        fs::write(&path, &text).unwrap();
        let tail = read_log_tail(&path, 100_000);
        assert!(tail.len() > 100);
        // Каждая строка целая.
        assert!(tail
            .iter()
            .all(|l| l.starts_with("2026-12-02T09:14:00Z INFO line number ")));
        assert!(tail.last().unwrap().ends_with(&format!("{}", n - 1)));
    }

    #[test]
    fn file_label_has_no_directories() {
        assert_eq!(file_label(Path::new("/a/b/c.txt")), "c.txt");
    }
}
