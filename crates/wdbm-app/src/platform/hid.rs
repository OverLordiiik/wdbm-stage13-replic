//! Источник USB HID на Windows API.
//!
//! Перечисление:
//! 1. `HidD_GetHidGuid` + `SetupDiGetClassDevsW(DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)`
//!    — все присутствующие HID-интерфейсы;
//! 2. для каждого интерфейса — путь (`SetupDiGetDeviceInterfaceDetailW`) и
//!    узел устройства; ключ физического устройства — ID экземпляра
//!    родительского USB-устройства (`CM_Get_Parent` / `CM_Get_Device_IDW`),
//!    поэтому интерфейсы составного устройства объединяются, а два
//!    одинаковых устройства различаются;
//! 3. интерфейс открывается **с нулевыми правами доступа** — этого достаточно
//!    для `HidD_GetAttributes`, строк и дескриптора, и это работает даже для
//!    мышей и клавиатур, которые Windows держит монопольно;
//! 4. из дескриптора (`HidP_GetCaps`, `HidP_GetSpecificValueCaps`) берутся
//!    Usage Page / Usage и признак стандартного уровня заряда
//!    (Generic Device Controls / Battery Strength) в feature-отчёте.
//!
//! Чтение стандартного заряда — `HidD_GetFeature` (запрос отчёта).
//! Для приёмников с реализованным протоколом производителя (Logitech HID++)
//! устройства за приёмником перечисляются и опрашиваются через адаптер
//! ([`wdbm_protocols::adapters`]) — только запросами чтения.
//! Серийные номера не запрашиваются.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use wdbm_core::battery::{PollOutcome, ReadError, ReadErrorKind};
use wdbm_core::device::{
    BatterySample, ChargeState, ConnectionState, DeviceCategory, DeviceId, DeviceInfo, Percent,
    Transport,
};
use wdbm_core::log_warn;
use wdbm_core::source::{BatteryCapability, DeviceSource, DiscoveredDevice, SourceError};
use wdbm_protocols::hid::{
    battery_percent, classify, group, parse_path, BatteryValueCap, Classification,
    HidInterfaceRecord, PhysicalDevice, PAGE_GENERIC_DEVICE, USAGE_BATTERY_STRENGTH,
};
use wdbm_protocols::{
    adapter_for, adapters, HidInterfaceInfo, ProtocolError, SupportLevel, VendorAdapter,
    VendorDevice, VendorStatus,
};

use super::hid_io::MultiCollection;

use super::cm::{self, is_invalid_set, last_error, DevInfoSet};

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid,
    HidD_GetManufacturerString, HidD_GetPreparsedData, HidD_GetProductString, HidP_Feature,
    HidP_GetCaps, HidP_GetSpecificValueCaps, HidP_GetUsageValue, HIDD_ATTRIBUTES, HIDP_CAPS,
    HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, BOOLEAN, ERROR_DEVICE_NOT_CONNECTED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
    GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

const SOURCE_NAME: &str = "hid";

// ---------------------------------------------------------------------------
// RAII-обёртки
// ---------------------------------------------------------------------------

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: дескриптор получен из CreateFileW и закрывается один раз.
        unsafe { CloseHandle(self.0) };
    }
}

struct Preparsed(PHIDP_PREPARSED_DATA);

impl Preparsed {
    fn get(h: &OwnedHandle) -> Option<Preparsed> {
        // SAFETY: значение-дескриптор, нулевое состояние допустимо до заполнения.
        let mut pp: PHIDP_PREPARSED_DATA = unsafe { zeroed() };
        // SAFETY: открытый дескриптор и указатель на нашу переменную.
        let ok = unsafe { HidD_GetPreparsedData(h.0, &mut pp) } != 0;
        ok.then_some(Preparsed(pp))
    }

    fn caps(&self) -> Option<HIDP_CAPS> {
        // SAFETY: структура из целых чисел.
        let mut caps: HIDP_CAPS = unsafe { zeroed() };
        // SAFETY: действительные preparsed data и указатель на структуру.
        let status = unsafe { HidP_GetCaps(self.0, &mut caps) };
        (status == HIDP_STATUS_SUCCESS).then_some(caps)
    }

    /// Описание Battery Strength в feature-отчёте, если есть.
    fn battery_value_cap(&self) -> Option<(BatteryValueCap, u16)> {
        // SAFETY: массив структур из целых чисел и объединений целых.
        let mut caps: [HIDP_VALUE_CAPS; 4] = unsafe { zeroed() };
        let mut count: u16 = caps.len() as u16;
        // SAFETY: буфер на `count` элементов, действительные preparsed data.
        let status = unsafe {
            HidP_GetSpecificValueCaps(
                HidP_Feature,
                PAGE_GENERIC_DEVICE,
                0,
                USAGE_BATTERY_STRENGTH,
                caps.as_mut_ptr(),
                &mut count,
                self.0,
            )
        };
        if status != HIDP_STATUS_SUCCESS || count == 0 {
            return None;
        }
        let c = &caps[0];
        Some((
            BatteryValueCap {
                report_id: c.ReportID,
                logical_min: c.LogicalMin,
                logical_max: c.LogicalMax,
            },
            c.LinkCollection,
        ))
    }
}

impl Drop for Preparsed {
    fn drop(&mut self) {
        // SAFETY: данные получены из HidD_GetPreparsedData и освобождаются один раз.
        unsafe { HidD_FreePreparsedData(self.0) };
    }
}

// ---------------------------------------------------------------------------
// Низкоуровневые помощники
// ---------------------------------------------------------------------------

/// Устройство отсутствует (отключено), а не «ошибка чтения».
fn is_gone(code: u32) -> bool {
    code == ERROR_FILE_NOT_FOUND
        || code == ERROR_PATH_NOT_FOUND
        || code == ERROR_DEVICE_NOT_CONNECTED
}

fn open(path: &str, access: u32) -> Result<OwnedHandle, u32> {
    let wide = crate::system::wide(path);
    // SAFETY: путь завершён нулём; остальные аргументы — значения по умолчанию.
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        Err(last_error())
    } else {
        Ok(OwnedHandle(h))
    }
}

type HidStringFn = unsafe extern "system" fn(HANDLE, *mut c_void, u32) -> BOOLEAN;

fn hid_string(h: &OwnedHandle, f: HidStringFn) -> Option<String> {
    // Документированный предел строки HID — 126 символов + ноль.
    let mut buf = [0u16; 128];
    // SAFETY: буфер указанного размера в байтах.
    let ok = unsafe { f(h.0, buf.as_mut_ptr().cast(), (buf.len() * 2) as u32) } != 0;
    if !ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Ключ физического устройства: ID экземпляра родительского USB-устройства
/// (без `&MI_xx` — то есть всё составное устройство целиком).
fn physical_key(devinst: u32, path: &str) -> String {
    let mut node = devinst;
    for _ in 0..4 {
        let Some(parent) = cm::parent(node) else {
            break;
        };
        let Some(id) = cm::device_id(parent) else {
            break;
        };
        let upper = id.to_ascii_uppercase();
        if upper.starts_with("USB\\") && !upper.contains("&MI_") {
            return id;
        }
        if !(upper.starts_with("USB\\") || upper.starts_with("HID\\")) {
            break;
        }
        node = parent;
    }
    path.to_string()
}

// ---------------------------------------------------------------------------
// Перечисление
// ---------------------------------------------------------------------------

/// Перечисляет присутствующие HID-интерфейсы.
pub fn enumerate() -> Result<Vec<HidInterfaceRecord>, String> {
    // SAFETY: GUID — структура из целых чисел.
    let mut guid: GUID = unsafe { zeroed() };
    // SAFETY: указатель на нашу структуру.
    unsafe { HidD_GetHidGuid(&mut guid) };

    // SAFETY: GUID действителен, остальные аргументы — по умолчанию.
    let set = unsafe {
        SetupDiGetClassDevsW(
            &guid,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if is_invalid_set(set) {
        return Err(format!("SetupDiGetClassDevsW: код ошибки {}", last_error()));
    }
    let set = DevInfoSet(set);

    let mut records = Vec::new();
    // Защита от бесконечного цикла при неожиданном поведении SetupAPI.
    for index in 0..4096u32 {
        // SAFETY: структура из целых чисел; cbSize задаётся ниже.
        let mut iface: SP_DEVICE_INTERFACE_DATA = unsafe { zeroed() };
        iface.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        // SAFETY: действительный набор, GUID и структура.
        let ok = unsafe { SetupDiEnumDeviceInterfaces(set.0, null(), &guid, index, &mut iface) };
        if ok == 0 {
            break; // ERROR_NO_MORE_ITEMS
        }
        let Some((path, devinst)) = interface_detail(&set, &iface) else {
            continue;
        };
        if let Some(rec) = describe(&path, devinst) {
            records.push(rec);
        }
    }
    Ok(records)
}

fn interface_detail(set: &DevInfoSet, iface: &SP_DEVICE_INTERFACE_DATA) -> Option<(String, u32)> {
    let mut required = 0u32;
    // Первый вызов — узнать размер (ожидаемо завершается ошибкой).
    // SAFETY: нулевой буфер с нулевым размером допустим.
    unsafe {
        SetupDiGetDeviceInterfaceDetailW(set.0, iface, null_mut(), 0, &mut required, null_mut())
    };
    if required < 8 || required > 64 * 1024 {
        return None;
    }
    // Буфер u64 обеспечивает выравнивание структуры.
    let mut buf = vec![0u64; (required as usize).div_ceil(8)];
    let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
    // SAFETY: буфер не меньше `required` байт и выровнен.
    unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
    // SAFETY: структура из целых чисел; cbSize задаётся ниже.
    let mut devinfo: SP_DEVINFO_DATA = unsafe { zeroed() };
    devinfo.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
    // SAFETY: буфер размера `required`, указатели на наши структуры.
    let ok = unsafe {
        SetupDiGetDeviceInterfaceDetailW(set.0, iface, detail, required, null_mut(), &mut devinfo)
    };
    if ok == 0 {
        return None;
    }
    // DevicePath начинается сразу после cbSize (смещение 4 байта).
    let max_chars = (required as usize - 4) / 2;
    // SAFETY: строка лежит внутри буфера длиной `required` байт.
    let chars = unsafe {
        let ptr = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
        std::slice::from_raw_parts(ptr, max_chars)
    };
    let len = chars.iter().position(|&c| c == 0).unwrap_or(max_chars);
    Some((String::from_utf16_lossy(&chars[..len]), devinfo.DevInst))
}

/// Описание одного интерфейса. `None` — интерфейс не открывается
/// (например, удалён во время перечисления).
fn describe(path: &str, devinst: u32) -> Option<HidInterfaceRecord> {
    let path_info = parse_path(path);
    if path_info.bluetooth {
        // Bluetooth-устройства обрабатывает отдельный источник; лишние
        // сведения о них здесь не собираем.
        return None;
    }
    let h = open(path, 0).ok()?;

    // SAFETY: структура из целых чисел; Size задаётся ниже.
    let mut attr: HIDD_ATTRIBUTES = unsafe { zeroed() };
    attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    // SAFETY: открытый дескриптор и указатель на структуру.
    if unsafe { HidD_GetAttributes(h.0, &mut attr) } == 0 {
        return None;
    }

    let (usage_page, usage, battery) = match Preparsed::get(&h) {
        Some(pp) => {
            let caps = pp.caps();
            (
                caps.map(|c| c.UsagePage),
                caps.map(|c| c.Usage),
                pp.battery_value_cap().map(|(cap, _)| cap),
            )
        }
        None => (None, None, None),
    };

    Some(HidInterfaceRecord {
        path: path.to_string(),
        info: HidInterfaceInfo {
            vendor_id: attr.VendorID,
            product_id: attr.ProductID,
            usage_page,
            usage,
            interface_number: path_info.interface_number,
            product: hid_string(&h, HidD_GetProductString),
            manufacturer: hid_string(&h, HidD_GetManufacturerString),
        },
        path_info,
        physical_key: physical_key(devinst, path),
        battery,
    })
}

// ---------------------------------------------------------------------------
// Чтение заряда
// ---------------------------------------------------------------------------

enum ReadFailure {
    Gone,
    Error(ReadError),
}

/// Читает стандартный уровень заряда из feature-отчёта.
fn read_standard_battery(path: &str) -> Result<Percent, ReadFailure> {
    // Для HidD_GetFeature нужен дескриптор с доступом; если Windows не
    // даёт доступ на чтение/запись, пробуем без прав.
    let h = match open(path, GENERIC_READ | GENERIC_WRITE) {
        Ok(h) => h,
        Err(code) if is_gone(code) => return Err(ReadFailure::Gone),
        Err(_) => open(path, 0).map_err(|code| {
            if is_gone(code) {
                ReadFailure::Gone
            } else {
                ReadFailure::Error(ReadError::new(
                    ReadErrorKind::AccessDenied,
                    format!("CreateFileW: код ошибки {code}"),
                ))
            }
        })?,
    };
    let protocol = |m: &str| ReadFailure::Error(ReadError::new(ReadErrorKind::Protocol, m));
    let pp = Preparsed::get(&h).ok_or_else(|| protocol("HidD_GetPreparsedData failed"))?;
    let caps = pp.caps().ok_or_else(|| protocol("HidP_GetCaps failed"))?;
    let (cap, link) = pp
        .battery_value_cap()
        .ok_or_else(|| protocol("battery strength usage not found"))?;

    let len = usize::from(caps.FeatureReportByteLength);
    if len == 0 || len > 4096 {
        return Err(protocol("invalid feature report length"));
    }
    let mut report = vec![0u8; len];
    report[0] = cap.report_id;
    // SAFETY: буфер длиной `len` байт; первый байт — Report ID.
    if unsafe { HidD_GetFeature(h.0, report.as_mut_ptr().cast(), len as u32) } == 0 {
        let code = last_error();
        if is_gone(code) {
            return Err(ReadFailure::Gone);
        }
        return Err(ReadFailure::Error(ReadError::new(
            ReadErrorKind::Io,
            format!("HidD_GetFeature: код ошибки {code}"),
        )));
    }

    let mut value: u32 = 0;
    // SAFETY: отчёт длиной `len`, действительные preparsed data.
    let status = unsafe {
        HidP_GetUsageValue(
            HidP_Feature,
            PAGE_GENERIC_DEVICE,
            link,
            USAGE_BATTERY_STRENGTH,
            &mut value,
            pp.0,
            report.as_mut_ptr(),
            len as u32,
        )
    };
    if status != HIDP_STATUS_SUCCESS {
        return Err(protocol("HidP_GetUsageValue failed"));
    }
    battery_percent(value, cap).ok_or_else(|| {
        ReadFailure::Error(ReadError::new(
            ReadErrorKind::Protocol,
            format!(
                "battery value {value} outside logical range {}..={}",
                cap.logical_min, cap.logical_max
            ),
        ))
    })
}

// ---------------------------------------------------------------------------
// Источник
// ---------------------------------------------------------------------------

enum EntryKind {
    /// Стандартный уровень заряда HID.
    Standard,
    /// Приёмник без рабочего адаптера: показывается как неподдерживаемый.
    Vendor,
    /// Устройство за приёмником, опрашиваемое адаптером.
    VendorSlot {
        adapter: usize,
        /// Пути HID-коллекций протокола.
        paths: Vec<String>,
        device: VendorDevice,
    },
}

struct Entry {
    kind: EntryKind,
    /// Путь интерфейса для проверки присутствия (для стандартного заряда —
    /// интерфейс с Battery Strength).
    path: String,
}

/// Источник USB HID.
pub struct HidSource {
    entries: HashMap<DeviceId, Entry>,
    adapters: Vec<Box<dyn VendorAdapter>>,
}

impl Default for HidSource {
    fn default() -> Self {
        Self::new()
    }
}

impl HidSource {
    pub fn new() -> Self {
        HidSource {
            entries: HashMap::new(),
            adapters: adapters(),
        }
    }
}

/// Пути коллекций устройства, нужных адаптеру.
fn collection_paths(dev: &PhysicalDevice, wanted: &[(u16, u16)]) -> Vec<String> {
    dev.interfaces
        .iter()
        .filter(|i| match (i.info.usage_page, i.info.usage) {
            (Some(page), Some(usage)) => wanted.contains(&(page, usage)),
            _ => false,
        })
        .map(|i| i.path.clone())
        .collect()
}

fn read_error(e: &ProtocolError) -> ReadError {
    let kind = match e {
        ProtocolError::Timeout => ReadErrorKind::Timeout,
        ProtocolError::Busy => ReadErrorKind::Busy,
        ProtocolError::Io(_) => ReadErrorKind::Io,
        _ => ReadErrorKind::Protocol,
    };
    ReadError::new(kind, e.to_string())
}

/// Устройства за приёмником через адаптер.
fn vendor_slot_devices(
    adapter: &dyn VendorAdapter,
    adapter_index: usize,
    dev: &PhysicalDevice,
    family_name: &str,
    paths: &[String],
    entries: &mut HashMap<DeviceId, Entry>,
) -> Result<Vec<DiscoveredDevice>, ProtocolError> {
    let mut transport = MultiCollection::open(paths)?;
    let list = adapter.list_devices(&mut transport)?;
    let mut found = Vec::new();
    for vd in list {
        // Ключ — приёмник и номер устройства на нём: тот же слот на том же
        // приёмнике остаётся той же карточкой.
        let id =
            DeviceId::from_system_key(Transport::Receiver24, &format!("{}#{}", dev.key, vd.slot));
        let (connection, capability) = match &vd.status {
            VendorStatus::Readable(_) => (ConnectionState::Connected, BatteryCapability::Readable),
            &VendorStatus::NotReadable { reason_key } => (
                ConnectionState::Connected,
                BatteryCapability::Unsupported {
                    reason_key,
                    detail: format!("{family_name}, slot {}", vd.slot),
                },
            ),
            VendorStatus::Offline => (ConnectionState::Asleep, BatteryCapability::NotChecked),
        };
        found.push(DiscoveredDevice {
            info: DeviceInfo {
                id: id.clone(),
                transport: Transport::Receiver24,
                kind: vd.kind,
                system_name: vd
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("{family_name} #{}", vd.slot)),
                manufacturer: Some("Logitech".to_string())
                    .filter(|_| family_name.starts_with("Logitech")),
                vendor_id: Some(dev.vendor_id()),
                product_id: Some(dev.product_id()),
            },
            connection,
            capability,
        });
        entries.insert(
            id,
            Entry {
                kind: EntryKind::VendorSlot {
                    adapter: adapter_index,
                    paths: paths.to_vec(),
                    device: vd,
                },
                path: paths[0].clone(),
            },
        );
    }
    Ok(found)
}

fn device_name(dev: &PhysicalDevice, fallback: &str) -> String {
    dev.product()
        .map(str::to_string)
        .unwrap_or_else(|| fallback.to_string())
}

impl DeviceSource for HidSource {
    fn name(&self) -> &'static str {
        SOURCE_NAME
    }

    fn category(&self) -> DeviceCategory {
        DeviceCategory::UsbHid
    }

    fn discover(&mut self) -> Result<Vec<DiscoveredDevice>, SourceError> {
        let records = enumerate().map_err(|message| SourceError {
            source_name: SOURCE_NAME,
            message,
        })?;
        let mut entries = HashMap::new();
        let mut found = Vec::new();

        for dev in group(records) {
            match classify(&dev) {
                Classification::StandardBattery => {
                    let Some(iface) = dev.battery_interface() else {
                        continue;
                    };
                    let id = DeviceId::from_system_key(Transport::UsbHid, &dev.key);
                    let capability = match read_standard_battery(&iface.path) {
                        Ok(_) => BatteryCapability::Readable,
                        Err(_) => BatteryCapability::NotChecked,
                    };
                    entries.insert(
                        id.clone(),
                        Entry {
                            kind: EntryKind::Standard,
                            path: iface.path.clone(),
                        },
                    );
                    found.push(DiscoveredDevice {
                        info: DeviceInfo {
                            id,
                            transport: Transport::UsbHid,
                            kind: dev.guess_kind(),
                            system_name: device_name(&dev, "USB HID"),
                            manufacturer: dev.manufacturer().map(str::to_string),
                            vendor_id: Some(dev.vendor_id()),
                            product_id: Some(dev.product_id()),
                        },
                        connection: ConnectionState::Connected,
                        capability,
                    });
                }
                Classification::Vendor(ident) => {
                    let Some(first) = dev.interfaces.first() else {
                        continue;
                    };
                    let family_name = ident.family.display_name();
                    let mut adapter_failed = None;
                    if let Some(ai) = adapter_for(&self.adapters, ident.family) {
                        let adapter = self.adapters[ai].as_ref();
                        let paths = collection_paths(&dev, adapter.collections());
                        if !paths.is_empty() {
                            match vendor_slot_devices(
                                adapter,
                                ai,
                                &dev,
                                family_name,
                                &paths,
                                &mut entries,
                            ) {
                                Ok(list) => {
                                    found.extend(list);
                                    continue;
                                }
                                Err(e) => {
                                    log_warn!("{family_name}: обмен с приёмником не удался: {e}");
                                    adapter_failed = Some(e);
                                }
                            }
                        }
                    }
                    let id = DeviceId::from_system_key(Transport::Receiver24, &dev.key);
                    let reason_key = if adapter_failed.is_some() {
                        "reason.protocol_error"
                    } else if ident.support >= SupportLevel::Planned {
                        "reason.protocol_planned"
                    } else {
                        "reason.no_documentation"
                    };
                    entries.insert(
                        id.clone(),
                        Entry {
                            kind: EntryKind::Vendor,
                            path: first.path.clone(),
                        },
                    );
                    found.push(DiscoveredDevice {
                        info: DeviceInfo {
                            id,
                            transport: Transport::Receiver24,
                            kind: dev.guess_kind(),
                            system_name: device_name(&dev, ident.family.display_name()),
                            manufacturer: dev
                                .manufacturer()
                                .map(str::to_string)
                                .or_else(|| Some(ident.family.display_name().to_string())),
                            vendor_id: Some(dev.vendor_id()),
                            product_id: Some(dev.product_id()),
                        },
                        connection: ConnectionState::Connected,
                        capability: BatteryCapability::Unsupported {
                            reason_key,
                            detail: match &adapter_failed {
                                Some(e) => format!(
                                    "{} ({:04x}:{:04x}): {e}",
                                    family_name,
                                    dev.vendor_id(),
                                    dev.product_id()
                                ),
                                None => format!(
                                    "{} ({:04x}:{:04x}): {}",
                                    family_name,
                                    dev.vendor_id(),
                                    dev.product_id(),
                                    ident.note
                                ),
                            },
                        },
                    });
                }
                Classification::NotRelevant => {}
            }
        }

        self.entries = entries;
        Ok(found)
    }

    fn poll(&mut self, id: &DeviceId) -> PollOutcome {
        let Some(entry) = self.entries.get(id) else {
            return PollOutcome::NotPresent;
        };
        match &entry.kind {
            EntryKind::Standard => match read_standard_battery(&entry.path) {
                // Стандарт Battery Strength не сообщает о зарядке.
                Ok(level) => PollOutcome::Sample(BatterySample::known(level, ChargeState::Unknown)),
                Err(ReadFailure::Gone) => PollOutcome::NotPresent,
                Err(ReadFailure::Error(e)) => PollOutcome::Error(e),
            },
            EntryKind::Vendor => match open(&entry.path, 0) {
                // Устройство на месте, но протокол не поддерживается:
                // заряд честно неизвестен.
                Ok(_) => PollOutcome::Sample(BatterySample::unknown_level(ChargeState::Unknown)),
                Err(code) if is_gone(code) => PollOutcome::NotPresent,
                Err(code) => PollOutcome::Error(ReadError::new(
                    ReadErrorKind::Io,
                    format!("CreateFileW: код ошибки {code}"),
                )),
            },
            EntryKind::VendorSlot {
                adapter,
                paths,
                device,
            } => {
                // Приёмник вынут — устройство отсутствует.
                if let Err(code) = open(&entry.path, 0) {
                    return if is_gone(code) {
                        PollOutcome::NotPresent
                    } else {
                        PollOutcome::Error(ReadError::new(
                            ReadErrorKind::Io,
                            format!("CreateFileW: код ошибки {code}"),
                        ))
                    };
                }
                if let VendorStatus::NotReadable { .. } = device.status {
                    // На связи, но протокол заряд не сообщает.
                    return PollOutcome::Sample(BatterySample::unknown_level(ChargeState::Unknown));
                }
                let mut transport = match MultiCollection::open(paths) {
                    Ok(t) => t,
                    Err(e) => return PollOutcome::Error(read_error(&e)),
                };
                match self.adapters[*adapter].read_battery(&mut transport, device) {
                    Ok(sample) => PollOutcome::Sample(sample),
                    // Выключено или спит. Устройство, которое было выключено
                    // при поиске и снова на связи, тоже пока «спит»: способ
                    // чтения заряда станет известен при следующем поиске.
                    Err(ProtocolError::DeviceOffline | ProtocolError::FeatureNotSupported) => {
                        PollOutcome::Asleep
                    }
                    Err(e) => PollOutcome::Error(read_error(&e)),
                }
            }
        }
    }
}
