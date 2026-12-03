//! Диагностический отчёт: модель, скрытие персональных идентификаторов,
//! выгрузка в TXT и JSON.
//!
//! Модуль не зависит от Windows. Данные о HID-интерфейсах передаёт
//! приложение ([`HidDeviceDiag`]), остальное собирается из монитора
//! ([`collect_devices`]).
//!
//! Скрытие ([`Report::hide_identifiers`]) убирает:
//! - серийные номера из идентификаторов экземпляров устройств
//!   (`USB\VID_046D&PID_C52B\<серийный номер>`);
//! - Bluetooth-адреса целиком (в отличие от журнала, где остаются два
//!   последних октета);
//! - внутренние идентификаторы устройств — вместо них порядковые номера.
//!
//! Серийные номера программа у устройств не запрашивает; они могут
//! оказаться только внутри системных идентификаторов.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::battery::BatteryMonitor;
use crate::device::{ChargeState, ConnectionState, DeviceId, DeviceKind, DisplayState, Transport};
use crate::i18n::Catalog;
use crate::logging::format_iso_utc;
use crate::source::BatteryCapability;
use crate::time::Timestamp;

/// Сколько строк журнала попадает в отчёт.
pub const LOG_TAIL_LINES: usize = 150;
/// Подставляется вместо скрытых значений.
pub const HIDDEN: &str = "<hidden>";

/// Формат выгрузки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Txt,
    Json,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Txt => "txt",
            Format::Json => "json",
        }
    }
}

/// Сводка настроек, нужная для разбора проблем.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsDiag {
    pub bluetooth: bool,
    pub usb_hid: bool,
    pub receivers: bool,
    pub interval_secs: u32,
    pub threshold: String,
    pub updates_check: bool,
}

/// Устройство из монитора батарей.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceDiag {
    pub id: String,
    pub name: String,
    pub manufacturer: Option<String>,
    pub transport: Transport,
    pub kind: DeviceKind,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    pub connection: ConnectionState,
    pub display_state: DisplayState,
    pub charge: ChargeState,
    pub capability: CapabilityDiag,
    /// Последнее достоверное показание, %.
    pub level: Option<u8>,
    pub last_success: Option<Timestamp>,
    pub last_attempt: Option<Timestamp>,
    pub last_error: Option<String>,
    pub failures: u32,
    pub events: Vec<(Timestamp, String)>,
}

/// Возможность чтения заряда.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityDiag {
    /// Стабильный код: `readable`, `not_exposed`, `unsupported`, `not_checked`.
    pub code: &'static str,
    /// Ключ локализации названия.
    pub key: &'static str,
    /// Ключ локализации причины (для неподдерживаемых).
    pub reason_key: Option<&'static str>,
    pub detail: Option<String>,
}

impl CapabilityDiag {
    pub fn from(c: Option<&BatteryCapability>) -> CapabilityDiag {
        let code = match c {
            Some(BatteryCapability::Readable) => "readable",
            Some(BatteryCapability::NotExposed) => "not_exposed",
            Some(BatteryCapability::Unsupported { .. }) => "unsupported",
            Some(BatteryCapability::NotChecked) | None => "not_checked",
        };
        let key = c.unwrap_or(&BatteryCapability::NotChecked).i18n_key();
        let (reason_key, detail) = match c {
            Some(BatteryCapability::Unsupported { reason_key, detail }) => {
                (Some(*reason_key), Some(detail.clone()))
            }
            _ => (None, None),
        };
        CapabilityDiag {
            code,
            key,
            reason_key,
            detail,
        }
    }
}

/// Интерфейс HID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidInterfaceDiag {
    pub usage_page: Option<u16>,
    pub usage: Option<u16>,
    pub interface_number: Option<u8>,
    /// Объявлен стандартный уровень заряда HID.
    pub battery_report: bool,
}

/// Физическое устройство USB с HID-интерфейсами.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidDeviceDiag {
    pub vendor_id: u16,
    pub product_id: u16,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    /// Идентификатор экземпляра в системе (содержит серийный номер, если
    /// он есть у устройства).
    pub instance: String,
    /// Стабильный код результата распознавания: `standard_battery`,
    /// `vendor_protocol`, `not_relevant`.
    pub class: &'static str,
    /// Подробности распознавания (на английском, без персональных данных).
    pub class_detail: Option<String>,
    pub interfaces: Vec<HidInterfaceDiag>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub generated: Timestamp,
    pub app_version: String,
    /// Идентификаторы скрыты.
    pub hidden: bool,
    pub settings: SettingsDiag,
    pub devices: Vec<DeviceDiag>,
    /// Только устройства, связанные с работой программы (стандартный отчёт
    /// о заряде или известный приёмник производителя).
    pub hid_devices: Vec<HidDeviceDiag>,
    /// Сколько прочих HID-устройств найдено. О них не собирается ничего,
    /// кроме количества: они не относятся к работе программы.
    pub hid_other: usize,
    /// Ошибки источников при последнем обнаружении.
    pub source_errors: Vec<String>,
    /// Когда выполнялось последнее обнаружение.
    pub last_scan: Option<Timestamp>,
    pub log_tail: Vec<String>,
}

/// Устройства из монитора, в порядке имён.
pub fn collect_devices(
    monitor: &BatteryMonitor,
    capabilities: &HashMap<DeviceId, BatteryCapability>,
) -> Vec<DeviceDiag> {
    let mut v: Vec<DeviceDiag> = monitor
        .devices()
        .map(|s| DeviceDiag {
            id: s.info.id.as_str().to_string(),
            name: s.info.system_name.clone(),
            manufacturer: s.info.manufacturer.clone(),
            transport: s.info.transport,
            kind: s.info.kind,
            vendor_id: s.info.vendor_id,
            product_id: s.info.product_id,
            connection: s.connection(),
            display_state: s.display_state(),
            charge: s.charge(),
            capability: CapabilityDiag::from(capabilities.get(&s.info.id)),
            level: s.last_valid().map(|r| r.level.get()),
            last_success: s.last_success(),
            last_attempt: s.last_attempt(),
            last_error: s.last_error().map(|e| e.to_string()),
            failures: s.consecutive_failures(),
            events: s.diagnostics().map(|e| (e.at, e.message.clone())).collect(),
        })
        .collect();
    v.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    v
}

// ---------------------------------------------------------------------------
// Скрытие идентификаторов
// ---------------------------------------------------------------------------

/// Скрывает серийный номер в идентификаторе экземпляра устройства.
///
/// `USB\VID_046D&PID_C52B\1A2B3C` → `USB\VID_046D&PID_C52B\<hidden>`.
/// Скрывается последний сегмент, если сегментов не меньше трёх.
pub fn hide_instance_id(id: &str) -> String {
    // Путь интерфейса вида `\\?\hid#vid_046d&pid_c52b&mi_02#7&abc&0&0000#{guid}`.
    if id.starts_with("\\\\?\\") && id.contains('#') {
        let mut p: Vec<String> = id.split('#').map(str::to_string).collect();
        if p.len() >= 3 {
            p[2] = HIDDEN.to_string();
        }
        return hide_text(&p.join("#"));
    }
    if id.contains('\\') {
        let parts: Vec<&str> = id.split('\\').collect();
        if parts.len() >= 3 {
            let mut out = parts[..parts.len() - 1].join("\\");
            out.push('\\');
            out.push_str(HIDDEN);
            return hide_text(&out);
        }
    }
    hide_text(id)
}

/// Скрывает в тексте Bluetooth-адреса: `AA:BB:CC:DD:EE:FF`,
/// `AA-BB-CC-DD-EE-FF` и 12 цифр после `DEV_`.
pub fn hide_text(input: &str) -> String {
    let b = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if let Some(sep) = mac_sep(b, i) {
            for k in 0..6 {
                out.extend_from_slice(b"XX");
                if k < 5 {
                    out.push(sep);
                }
            }
            i += 17;
            continue;
        }
        if b.len() >= i + 16
            && b[i..i + 4].eq_ignore_ascii_case(b"dev_")
            && b[i + 4..i + 16].iter().all(|c| is_hexx(*c))
            && !b.get(i + 16).is_some_and(|c| is_hexx(*c))
        {
            out.extend_from_slice(&b[i..i + 4]);
            out.extend_from_slice(b"XXXXXXXXXXXX");
            i += 16;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Шестнадцатеричная цифра или уже поставленная маска `X`.
fn is_hexx(c: u8) -> bool {
    c.is_ascii_hexdigit() || c == b'X' || c == b'x'
}

/// Разделитель, если в позиции `i` начинается MAC-адрес (17 символов),
/// не являющийся частью более длинной шестнадцатеричной записи.
fn mac_sep(b: &[u8], i: usize) -> Option<u8> {
    if b.len() < i + 17 {
        return None;
    }
    if i > 0 && is_hexx(b[i - 1]) {
        return None;
    }
    let sep = b[i + 2];
    if sep != b':' && sep != b'-' {
        return None;
    }
    // Продолжение более длинной цепочки (`AA:BB:CC:DD:EE:FF:00`): не адрес.
    if i >= 3 && b[i - 1] == sep && is_hexx(b[i - 2]) && is_hexx(b[i - 3]) {
        return None;
    }
    for k in 0..6 {
        let p = i + k * 3;
        if !is_hexx(b[p]) || !is_hexx(b[p + 1]) {
            return None;
        }
        if k < 5 && b[p + 2] != sep {
            return None;
        }
    }
    if b.get(i + 17).is_some_and(|c| is_hexx(*c) || *c == sep) {
        return None;
    }
    Some(sep)
}

impl Report {
    /// Скрывает серийные номера, Bluetooth-адреса и внутренние
    /// идентификаторы. Повторный вызов безопасен.
    pub fn hide_identifiers(&mut self) {
        self.hidden = true;
        for (n, d) in self.devices.iter_mut().enumerate() {
            d.id = format!("device-{}", n + 1);
            d.name = hide_text(&d.name);
            d.manufacturer = d.manufacturer.as_deref().map(hide_text);
            d.last_error = d.last_error.as_deref().map(hide_text);
            d.capability.detail = d.capability.detail.as_deref().map(hide_text);
            for e in &mut d.events {
                e.1 = hide_text(&e.1);
            }
        }
        for h in &mut self.hid_devices {
            h.instance = hide_instance_id(&h.instance);
            h.manufacturer = h.manufacturer.as_deref().map(hide_text);
            h.product = h.product.as_deref().map(hide_text);
            h.class_detail = h.class_detail.as_deref().map(hide_text);
        }
        self.source_errors = self.source_errors.iter().map(|e| hide_text(e)).collect();
        self.log_tail = self.log_tail.iter().map(|l| hide_text(l)).collect();
    }
}

// ---------------------------------------------------------------------------
// TXT
// ---------------------------------------------------------------------------

fn yes_no(c: &Catalog, v: bool) -> String {
    c.t(if v { "diag.yes" } else { "diag.no" })
}

fn vid_pid(v: Option<u16>, p: Option<u16>) -> String {
    match (v, p) {
        (Some(v), Some(p)) => format!("{v:04X}:{p:04X}"),
        _ => "—".to_string(),
    }
}

fn time_or_never(c: &Catalog, t: Option<Timestamp>) -> String {
    t.map(format_iso_utc).unwrap_or_else(|| c.t("diag.never"))
}

fn hex_opt(v: Option<u16>) -> String {
    v.map(|v| format!("{v:04X}")).unwrap_or_else(|| "—".into())
}

/// Текстовый отчёт на языке интерфейса.
pub fn to_txt(r: &Report, c: &Catalog) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{}", c.t("diag.report_title"));
    let _ = writeln!(
        s,
        "{}: {}",
        c.t("diag.created"),
        format_iso_utc(r.generated)
    );
    let _ = writeln!(s, "{}: {}", c.t("diag.app_version"), r.app_version);
    let _ = writeln!(s, "{}: {}", c.t("diag.ids_hidden"), yes_no(c, r.hidden));
    let _ = writeln!(s, "{}", c.t("diag.privacy_note"));

    let st = &r.settings;
    let _ = writeln!(s, "\n== {} ==", c.t("diag.section_settings"));
    let _ = writeln!(
        s,
        "{}: Bluetooth {}, USB HID {}, {} {}",
        c.t("diag.categories"),
        yes_no(c, st.bluetooth),
        yes_no(c, st.usb_hid),
        c.t("transport.receiver"),
        yes_no(c, st.receivers)
    );
    let _ = writeln!(s, "{}: {} s", c.t("diag.interval"), st.interval_secs);
    let _ = writeln!(s, "{}: {}", c.t("diag.threshold"), st.threshold);
    let _ = writeln!(
        s,
        "{}: {}",
        c.t("diag.updates_check"),
        yes_no(c, st.updates_check)
    );

    let _ = writeln!(
        s,
        "\n== {} ({}) ==",
        c.t("diag.section_devices"),
        r.devices.len()
    );
    let _ = writeln!(
        s,
        "{}: {}",
        c.t("diag.last_scan"),
        time_or_never(c, r.last_scan)
    );
    if r.devices.is_empty() {
        let _ = writeln!(s, "{}", c.t("diag.none"));
    }
    for (n, d) in r.devices.iter().enumerate() {
        let _ = writeln!(s, "\n[{}] {}", n + 1, d.name);
        let _ = writeln!(s, "  ID: {}", d.id);
        let _ = writeln!(
            s,
            "  {}: {}, {}",
            c.t("diag.type"),
            c.t(d.transport.i18n_key()),
            c.t(d.kind.i18n_key())
        );
        let _ = writeln!(
            s,
            "  {}: {}",
            c.t("diag.manufacturer"),
            d.manufacturer.as_deref().unwrap_or("—")
        );
        let _ = writeln!(s, "  VID:PID: {}", vid_pid(d.vendor_id, d.product_id));
        let _ = writeln!(
            s,
            "  {}: {}",
            c.t("diag.state"),
            c.t(d.display_state.i18n_key())
        );
        let _ = writeln!(
            s,
            "  {}: {}",
            c.t("diag.battery_read"),
            capability_text(&d.capability, c)
        );
        let level = match d.level {
            Some(l) => format!("{l}%"),
            None => c.t("diag.level_unknown"),
        };
        let _ = writeln!(s, "  {}: {level}", c.t("diag.last_level"));
        let _ = writeln!(
            s,
            "  {}: {}",
            c.t("diag.last_success"),
            time_or_never(c, d.last_success)
        );
        let _ = writeln!(
            s,
            "  {}: {}",
            c.t("diag.last_attempt"),
            time_or_never(c, d.last_attempt)
        );
        let _ = writeln!(s, "  {}: {}", c.t("diag.failures"), d.failures);
        let _ = writeln!(
            s,
            "  {}: {}",
            c.t("diag.last_error"),
            d.last_error.as_deref().unwrap_or(&c.t("diag.none"))
        );
        if !d.events.is_empty() {
            let _ = writeln!(s, "  {}:", c.t("diag.events"));
            for (at, m) in &d.events {
                let _ = writeln!(s, "    {} {}", format_iso_utc(*at), m);
            }
        }
    }

    let _ = writeln!(
        s,
        "\n== {} ({}) ==",
        c.t("diag.section_hid"),
        r.hid_devices.len()
    );
    if r.hid_devices.is_empty() {
        let _ = writeln!(s, "{}", c.t("diag.none"));
    }
    let _ = writeln!(
        s,
        "{}",
        c.tf("diag.hid_other", &[("n", &r.hid_other.to_string())])
    );
    for (n, h) in r.hid_devices.iter().enumerate() {
        let name = h.product.as_deref().unwrap_or("—");
        let _ = writeln!(s, "\n[{}] {}", n + 1, name);
        let _ = writeln!(s, "  VID:PID: {:04X}:{:04X}", h.vendor_id, h.product_id);
        let _ = writeln!(
            s,
            "  {}: {}",
            c.t("diag.manufacturer"),
            h.manufacturer.as_deref().unwrap_or("—")
        );
        let _ = writeln!(s, "  {}: {}", c.t("diag.instance"), h.instance);
        let _ = writeln!(
            s,
            "  {}: {}",
            c.t("diag.recognition"),
            c.t(&format!("diag.class.{}", h.class))
        );
        if let Some(d) = &h.class_detail {
            let _ = writeln!(s, "  {}: {d}", c.t("diag.details"));
        }
        for i in &h.interfaces {
            let mi = i
                .interface_number
                .map(|n| format!("MI_{n:02}"))
                .unwrap_or_else(|| "—".into());
            let _ = writeln!(
                s,
                "  {} {}: Usage Page {}, Usage {}, {} {}",
                c.t("diag.interface"),
                mi,
                hex_opt(i.usage_page),
                hex_opt(i.usage),
                c.t("diag.hid_battery"),
                yes_no(c, i.battery_report)
            );
        }
    }

    let _ = writeln!(s, "\n== {} ==", c.t("diag.section_errors"));
    if r.source_errors.is_empty() {
        let _ = writeln!(s, "{}", c.t("diag.none"));
    }
    for e in &r.source_errors {
        let _ = writeln!(s, "{e}");
    }

    let _ = writeln!(s, "\n== {} ==", c.t("diag.section_log"));
    if r.log_tail.is_empty() {
        let _ = writeln!(s, "{}", c.t("diag.none"));
    }
    for l in &r.log_tail {
        let _ = writeln!(s, "{l}");
    }
    s
}

/// Название возможности чтения заряда с причиной.
pub fn capability_text(c: &CapabilityDiag, cat: &Catalog) -> String {
    let mut t = cat.t(c.key);
    if let Some(r) = c.reason_key {
        let _ = write!(t, " ({})", cat.t(r));
    }
    t
}

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

/// Минимальный построитель JSON: ключи и значения выводятся в порядке
/// добавления, строки экранируются.
struct Json {
    out: String,
    /// На каждом уровне: нужна ли запятая перед следующим элементом.
    comma: Vec<bool>,
}

impl Json {
    fn new() -> Json {
        Json {
            out: String::new(),
            comma: vec![false],
        }
    }

    fn sep(&mut self) {
        if let Some(c) = self.comma.last_mut() {
            if *c {
                self.out.push(',');
            }
            *c = true;
        }
    }

    fn key(&mut self, k: &str) {
        self.sep();
        escape_into(&mut self.out, k);
        self.out.push(':');
        // Значение сразу после ключа — без запятой.
        if let Some(c) = self.comma.last_mut() {
            *c = false;
        }
    }

    fn done_value(&mut self) {
        if let Some(c) = self.comma.last_mut() {
            *c = true;
        }
    }

    fn begin_obj(&mut self) {
        self.sep_if_needed();
        self.out.push('{');
        self.comma.push(false);
    }

    fn end_obj(&mut self) {
        self.comma.pop();
        self.out.push('}');
        self.done_value();
    }

    fn begin_arr(&mut self) {
        self.sep_if_needed();
        self.out.push('[');
        self.comma.push(false);
    }

    fn end_arr(&mut self) {
        self.comma.pop();
        self.out.push(']');
        self.done_value();
    }

    /// Запятая нужна перед элементом массива, но не сразу после ключа.
    fn sep_if_needed(&mut self) {
        if let Some(c) = self.comma.last() {
            if *c {
                self.out.push(',');
            }
        }
    }

    fn str(&mut self, v: &str) {
        self.sep_if_needed();
        escape_into(&mut self.out, v);
        self.done_value();
    }

    fn raw(&mut self, v: &str) {
        self.sep_if_needed();
        self.out.push_str(v);
        self.done_value();
    }

    fn opt_str(&mut self, v: Option<&str>) {
        match v {
            Some(v) => self.str(v),
            None => self.raw("null"),
        }
    }

    fn field_str(&mut self, k: &str, v: &str) {
        self.key(k);
        self.str(v);
    }

    fn field_opt_str(&mut self, k: &str, v: Option<&str>) {
        self.key(k);
        self.opt_str(v);
    }

    fn field_raw(&mut self, k: &str, v: &str) {
        self.key(k);
        self.raw(v);
    }

    fn field_bool(&mut self, k: &str, v: bool) {
        self.field_raw(k, if v { "true" } else { "false" });
    }

    fn field_time(&mut self, k: &str, t: Option<Timestamp>) {
        let s = t.map(format_iso_utc);
        self.field_opt_str(k, s.as_deref());
    }
}

fn escape_into(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `MouseKind` → `mouse_kind`; для кодов в JSON.
fn snake(debug: &str) -> String {
    let mut s = String::new();
    for (i, ch) in debug.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                s.push('_');
            }
            s.push(ch.to_ascii_lowercase());
        } else {
            s.push(ch);
        }
    }
    s
}

/// Отчёт в JSON: ключи и коды не зависят от языка интерфейса.
pub fn to_json(r: &Report) -> String {
    let mut j = Json::new();
    j.begin_obj();
    j.field_raw("schema", "1");
    j.field_str("generated", &format_iso_utc(r.generated));
    j.field_str("app_version", &r.app_version);
    j.field_bool("identifiers_hidden", r.hidden);

    j.key("settings");
    j.begin_obj();
    j.field_bool("bluetooth", r.settings.bluetooth);
    j.field_bool("usb_hid", r.settings.usb_hid);
    j.field_bool("receivers", r.settings.receivers);
    j.field_raw("interval_secs", &r.settings.interval_secs.to_string());
    j.field_str("threshold", &r.settings.threshold);
    j.field_bool("updates_check", r.settings.updates_check);
    j.end_obj();

    j.field_time("last_scan", r.last_scan);

    j.key("devices");
    j.begin_arr();
    for d in &r.devices {
        j.begin_obj();
        j.field_str("id", &d.id);
        j.field_str("name", &d.name);
        j.field_opt_str("manufacturer", d.manufacturer.as_deref());
        j.field_str("transport", &snake(&format!("{:?}", d.transport)));
        j.field_str("kind", &snake(&format!("{:?}", d.kind)));
        j.field_opt_str(
            "vendor_id",
            d.vendor_id.map(|v| format!("{v:04X}")).as_deref(),
        );
        j.field_opt_str(
            "product_id",
            d.product_id.map(|v| format!("{v:04X}")).as_deref(),
        );
        j.field_str("connection", &snake(&format!("{:?}", d.connection)));
        j.field_str("state", &snake(&format!("{:?}", d.display_state)));
        j.field_str("charge", &snake(&format!("{:?}", d.charge)));
        j.key("battery_read");
        j.begin_obj();
        j.field_str("status", d.capability.code);
        j.field_opt_str("detail", d.capability.detail.as_deref());
        j.end_obj();
        j.field_raw(
            "level_percent",
            &d.level
                .map(|l| l.to_string())
                .unwrap_or_else(|| "null".into()),
        );
        j.field_time("last_success", d.last_success);
        j.field_time("last_attempt", d.last_attempt);
        j.field_raw("failures", &d.failures.to_string());
        j.field_opt_str("last_error", d.last_error.as_deref());
        j.key("events");
        j.begin_arr();
        for (at, m) in &d.events {
            j.begin_obj();
            j.field_str("at", &format_iso_utc(*at));
            j.field_str("message", m);
            j.end_obj();
        }
        j.end_arr();
        j.end_obj();
    }
    j.end_arr();

    j.key("hid_devices");
    j.begin_arr();
    for h in &r.hid_devices {
        j.begin_obj();
        j.field_str("vendor_id", &format!("{:04X}", h.vendor_id));
        j.field_str("product_id", &format!("{:04X}", h.product_id));
        j.field_opt_str("manufacturer", h.manufacturer.as_deref());
        j.field_opt_str("product", h.product.as_deref());
        j.field_str("instance", &h.instance);
        j.field_str("recognition", h.class);
        j.field_opt_str("recognition_detail", h.class_detail.as_deref());
        j.key("interfaces");
        j.begin_arr();
        for i in &h.interfaces {
            j.begin_obj();
            j.field_opt_str(
                "usage_page",
                i.usage_page.map(|v| format!("{v:04X}")).as_deref(),
            );
            j.field_opt_str("usage", i.usage.map(|v| format!("{v:04X}")).as_deref());
            j.field_raw(
                "interface_number",
                &i.interface_number
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "null".into()),
            );
            j.field_bool("hid_battery_report", i.battery_report);
            j.end_obj();
        }
        j.end_arr();
        j.end_obj();
    }
    j.end_arr();

    j.field_raw("hid_other_count", &r.hid_other.to_string());

    j.key("source_errors");
    j.begin_arr();
    for e in &r.source_errors {
        j.str(e);
    }
    j.end_arr();

    j.key("log_tail");
    j.begin_arr();
    for l in &r.log_tail {
        j.str(l);
    }
    j.end_arr();

    j.end_obj();
    j.out.push('\n');
    j.out
}

/// Последние `n` строк текста журнала.
pub fn tail_lines(text: &str, n: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(n);
    lines[from..].iter().map(|l| l.to_string()).collect()
}

/// Имя файла отчёта: `wdbm-diagnostics-20261202-091400.txt` (UTC).
pub fn file_name(at: Timestamp, format: Format) -> String {
    let iso = format_iso_utc(at); // 2026-12-02T09:14:00Z
    let compact: String = iso
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'T')
        .collect();
    let (d, t) = compact.split_once('T').unwrap_or((&compact, ""));
    format!("wdbm-diagnostics-{d}-{t}.{}", format.extension())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battery::{MonitorConfig, PollOutcome};
    use crate::device::{BatterySample, DeviceInfo, Percent};
    use crate::i18n::Lang;

    const MAC: &str = "AA:BB:CC:DD:EE:FF";
    const SERIAL: &str = "SN1234567890";

    fn sample_report() -> Report {
        let mut monitor = BatteryMonitor::new(MonitorConfig::default());
        let id = DeviceId::from_system_key(Transport::BluetoothClassic, MAC);
        monitor.upsert_device(DeviceInfo {
            id: id.clone(),
            transport: Transport::BluetoothClassic,
            kind: DeviceKind::Mouse,
            system_name: format!("Mouse {MAC}"),
            manufacturer: Some("Acme \"Quote\"".into()),
            vendor_id: Some(0x046D),
            product_id: Some(0xB023),
        });
        monitor.apply(
            &id,
            PollOutcome::Sample(BatterySample::known(
                Percent::new(64).unwrap(),
                ChargeState::Discharging,
            )),
            Timestamp(1_796_000_000),
        );
        let mut caps = HashMap::new();
        caps.insert(id, BatteryCapability::Readable);
        Report {
            generated: Timestamp(1_796_019_600),
            app_version: "0.11.0".into(),
            hidden: false,
            settings: SettingsDiag {
                bluetooth: true,
                usb_hid: true,
                receivers: false,
                interval_secs: 30,
                threshold: "20%".into(),
                updates_check: false,
            },
            devices: collect_devices(&monitor, &caps),
            hid_other: 3,
            hid_devices: vec![HidDeviceDiag {
                vendor_id: 0x046D,
                product_id: 0xC52B,
                manufacturer: Some("Logitech".into()),
                product: Some("USB Receiver".into()),
                instance: format!("USB\\VID_046D&PID_C52B\\{SERIAL}"),
                class: "vendor_protocol",
                class_detail: Some("Unifying receiver".into()),
                interfaces: vec![HidInterfaceDiag {
                    usage_page: Some(0xFF00),
                    usage: Some(1),
                    interface_number: Some(2),
                    battery_report: false,
                }],
            }],
            source_errors: vec![format!("bluetooth: no radio {MAC}")],
            last_scan: Some(Timestamp(1_796_019_000)),
            log_tail: vec![format!("INFO  connected {MAC}")],
        }
    }

    #[test]
    fn collects_device_state() {
        let r = sample_report();
        let d = &r.devices[0];
        assert_eq!(d.level, Some(64));
        assert_eq!(d.connection, ConnectionState::Connected);
        assert_eq!(d.capability.code, "readable");
        assert_eq!((d.vendor_id, d.product_id), (Some(0x046D), Some(0xB023)));
        assert!(d.last_success.is_some());
    }

    #[test]
    fn hides_serials_addresses_and_ids() {
        let mut r = sample_report();
        let raw_id = r.devices[0].id.clone();
        r.hide_identifiers();
        r.hide_identifiers(); // повторно безопасно
        assert!(r.hidden);
        assert_eq!(r.devices[0].id, "device-1");
        for text in [
            to_txt(&r, &Catalog::load(Lang::En)),
            to_txt(&r, &Catalog::load(Lang::Ru)),
            to_json(&r),
        ] {
            assert!(!text.contains(SERIAL), "серийный номер остался");
            assert!(!text.contains(MAC), "адрес остался");
            assert!(!text.contains("DD:EE:FF"), "часть адреса осталась");
            assert!(!text.contains(&raw_id), "внутренний ID остался");
            assert!(text.contains(HIDDEN));
            assert!(text.contains("XX:XX:XX:XX:XX:XX"));
        }
    }

    #[test]
    fn unhidden_report_keeps_details() {
        let r = sample_report();
        let txt = to_txt(&r, &Catalog::load(Lang::En));
        assert!(txt.contains(SERIAL) && txt.contains(MAC));
        assert!(txt.contains("046D:C52B") && txt.contains("046D:B023"));
    }

    #[test]
    fn hide_text_patterns() {
        assert_eq!(hide_text("a AA-BB-CC-DD-EE-FF b"), "a XX-XX-XX-XX-XX-XX b");
        assert_eq!(
            hide_text("BTHENUM\\DEV_AABBCCDDEEFF\\7&1&0"),
            "BTHENUM\\DEV_XXXXXXXXXXXX\\7&1&0"
        );
        // Не адрес: слишком длинная запись и обычные числа.
        let s = "AA:BB:CC:DD:EE:FF:00 10:20 version 1.2.3";
        assert_eq!(hide_text(s), s);
        assert_eq!(
            hide_text("привет AA:BB:CC:DD:EE:FF"),
            "привет XX:XX:XX:XX:XX:XX"
        );
        // Адрес, уже частично замаскированный журналом, скрывается целиком.
        assert_eq!(
            hide_text("connected XX:XX:XX:XX:EE:FF ok"),
            "connected XX:XX:XX:XX:XX:XX ok"
        );
        assert_eq!(hide_text("DEV_XXXXXXXX1234"), "DEV_XXXXXXXXXXXX");
    }

    #[test]
    fn hide_instance_id_forms() {
        assert_eq!(
            hide_instance_id("USB\\VID_046D&PID_C52B\\1A2B3C"),
            "USB\\VID_046D&PID_C52B\\<hidden>"
        );
        assert_eq!(
            hide_instance_id("\\\\?\\hid#vid_046d&pid_c52b&mi_02#7&abc&0&0000#{guid}"),
            "\\\\?\\hid#vid_046d&pid_c52b&mi_02#<hidden>#{guid}"
        );
        assert_eq!(hide_instance_id("plain"), "plain");
    }

    #[test]
    fn json_is_valid_and_escaped() {
        let r = sample_report();
        let json = to_json(&r);
        assert!(json.contains("\"manufacturer\":\"Acme \\\"Quote\\\"\""));
        assert!(json.contains("\"transport\":\"bluetooth_classic\""));
        assert!(json.contains("\"level_percent\":64"));
        assert!(json.contains("\"recognition\":\"vendor_protocol\""));
        assert!(json.contains("\"hid_other_count\":3"));
        assert_eq!(balanced(&json), Ok(()), "{json}");
        // Все строки экранированы: управляющие символы не попали внутрь.
        let mut r2 = r;
        r2.log_tail = vec!["tab\there\nnewline \u{1}".into()];
        let json = to_json(&r2);
        assert!(json.contains("tab\\there\\nnewline \\u0001"));
        assert_eq!(balanced(&json), Ok(()));
    }

    /// Простейший разбор: скобки и кавычки согласованы, запятые стоят
    /// только между элементами.
    fn balanced(s: &str) -> Result<(), String> {
        let mut stack = Vec::new();
        let mut in_str = false;
        let mut esc = false;
        let mut prev = ' ';
        for ch in s.chars() {
            if in_str {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    in_str = false;
                } else if (ch as u32) < 0x20 {
                    return Err("управляющий символ в строке".into());
                }
            } else {
                match ch {
                    '"' => in_str = true,
                    '{' | '[' => stack.push(ch),
                    '}' => {
                        if stack.pop() != Some('{') || prev == ',' {
                            return Err(format!("лишняя }} после {prev:?}"));
                        }
                    }
                    ']' => {
                        if stack.pop() != Some('[') || prev == ',' {
                            return Err(format!("лишняя ] после {prev:?}"));
                        }
                    }
                    ',' if matches!(prev, '{' | '[' | ',' | ':') => {
                        return Err("запятая не на месте".into());
                    }
                    _ => {}
                }
                if !ch.is_whitespace() {
                    prev = ch;
                }
            }
        }
        if in_str || !stack.is_empty() {
            return Err("незакрытая конструкция".into());
        }
        Ok(())
    }

    #[test]
    fn empty_report_renders() {
        let r = Report::default();
        assert_eq!(balanced(&to_json(&r)), Ok(()));
        let txt = to_txt(&r, &Catalog::load(Lang::Ru));
        assert!(!txt.contains("diag."), "нет ключей без перевода: {txt}");
    }

    #[test]
    fn txt_has_no_missing_translations_in_any_language() {
        let r = sample_report();
        for lang in [Lang::Ru, Lang::En, Lang::Zh] {
            let txt = to_txt(&r, &Catalog::load(lang));
            for bad in ["diag.", "kind.", "state.", "transport.", "capability."] {
                assert!(!txt.contains(bad), "{lang:?}: {bad}\n{txt}");
            }
        }
    }

    #[test]
    fn unsupported_capability_shows_reason() {
        let c = CapabilityDiag::from(Some(&BatteryCapability::Unsupported {
            reason_key: "reason.no_documentation",
            detail: "no docs".into(),
        }));
        assert_eq!(c.code, "unsupported");
        let text = capability_text(&c, &Catalog::load(Lang::En));
        assert!(
            text.contains("Not supported") || text.contains("not supported"),
            "{text}"
        );
        assert!(!text.contains("reason."));
        assert_eq!(CapabilityDiag::from(None).code, "not_checked");
    }

    #[test]
    fn tail_and_file_name() {
        assert_eq!(tail_lines("a\nb\nc\nd", 2), vec!["c", "d"]);
        assert_eq!(tail_lines("a", 5), vec!["a"]);
        assert!(tail_lines("", 5).is_empty());
        assert_eq!(
            file_name(Timestamp(1_796_019_600), Format::Json),
            "wdbm-diagnostics-20261130-062000.json"
        );
    }
}
