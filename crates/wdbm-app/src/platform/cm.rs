//! Общие помощники для диспетчера устройств (SetupAPI и CfgMgr32).

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_IDW, CM_Get_Parent, CM_Locate_DevNodeW,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS, DIGCF_ALLCLASSES, DIGCF_PRESENT, HDEVINFO,
    SP_DEVINFO_DATA,
};
use windows_sys::Win32::Devices::Properties::{
    DEVPROPKEY, DEVPROPTYPE, DEVPROP_TYPE_BOOLEAN, DEVPROP_TYPE_BYTE, DEVPROP_TYPE_STRING,
};
use windows_sys::Win32::Foundation::GetLastError;

/// Код последней ошибки Windows.
pub fn last_error() -> u32 {
    // SAFETY: вызов без аргументов.
    unsafe { GetLastError() }
}

/// Набор сведений об устройствах SetupAPI с автоматическим освобождением.
pub struct DevInfoSet(pub HDEVINFO);

impl Drop for DevInfoSet {
    fn drop(&mut self) {
        // SAFETY: набор получен из SetupDiGetClassDevsW и освобождается один раз.
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

/// `true`, если SetupDiGetClassDevsW вернула INVALID_HANDLE_VALUE.
pub fn is_invalid_set(set: HDEVINFO) -> bool {
    set as isize == -1
}

/// Узлы присутствующих устройств перечислителя (например, `BTHENUM`).
pub fn devnodes_of_enumerator(enumerator: &str) -> Result<Vec<u32>, u32> {
    let wide = crate::system::wide(enumerator);
    // SAFETY: строка перечислителя завершена нулём; класс не задан
    // (DIGCF_ALLCLASSES), окно-владелец не нужно.
    let set = unsafe {
        SetupDiGetClassDevsW(
            std::ptr::null(),
            wide.as_ptr(),
            null_mut(),
            DIGCF_ALLCLASSES | DIGCF_PRESENT,
        )
    };
    if is_invalid_set(set) {
        return Err(last_error());
    }
    let set = DevInfoSet(set);
    let mut nodes = Vec::new();
    // Предел защищает от бесконечного цикла при сбое SetupAPI.
    for index in 0..4096u32 {
        // SAFETY: структура из целых чисел; cbSize задаётся ниже.
        let mut data: SP_DEVINFO_DATA = unsafe { zeroed() };
        data.cbSize = size_of::<SP_DEVINFO_DATA>() as u32;
        // SAFETY: действительный набор и структура.
        if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut data) } == 0 {
            break; // ERROR_NO_MORE_ITEMS
        }
        nodes.push(data.DevInst);
    }
    Ok(nodes)
}

/// ID экземпляра устройства по узлу.
pub fn device_id(devinst: u32) -> Option<String> {
    let mut buf = [0u16; 512];
    // SAFETY: буфер указанной длины в символах.
    let r = unsafe { CM_Get_Device_IDW(devinst, buf.as_mut_ptr(), buf.len() as u32, 0) };
    if r != CR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Родительский узел.
pub fn parent(devinst: u32) -> Option<u32> {
    let mut parent = 0u32;
    // SAFETY: указатель на нашу переменную.
    let r = unsafe { CM_Get_Parent(&mut parent, devinst, 0) };
    (r == CR_SUCCESS).then_some(parent)
}

/// Узел по ID экземпляра; `None`, если устройства больше нет.
pub fn locate(instance_id: &str) -> Option<u32> {
    let wide = crate::system::wide(instance_id);
    let mut devinst = 0u32;
    // SAFETY: строка завершена нулём, указатель на нашу переменную.
    let r = unsafe { CM_Locate_DevNodeW(&mut devinst, wide.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
    (r == CR_SUCCESS).then_some(devinst)
}

/// Ключ свойства устройства.
pub const fn prop_key(guid: u128, pid: u32) -> DEVPROPKEY {
    DEVPROPKEY {
        fmtid: GUID::from_u128(guid),
        pid,
    }
}

/// Сырые данные свойства узла и их тип.
fn property(devinst: u32, key: &DEVPROPKEY) -> Option<(DEVPROPTYPE, Vec<u8>)> {
    let mut ty: DEVPROPTYPE = 0;
    let mut size = 0u32;
    // Первый вызов — узнать размер (ожидаемо CR_BUFFER_SMALL).
    // SAFETY: нулевой буфер с нулевым размером допустим.
    unsafe { CM_Get_DevNode_PropertyW(devinst, key, &mut ty, null_mut(), &mut size, 0) };
    if size == 0 || size > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: буфер размера `size`.
    let r =
        unsafe { CM_Get_DevNode_PropertyW(devinst, key, &mut ty, buf.as_mut_ptr(), &mut size, 0) };
    if r != CR_SUCCESS {
        return None;
    }
    buf.truncate(size as usize);
    Some((ty, buf))
}

/// Свойство типа «байт».
pub fn property_u8(devinst: u32, key: &DEVPROPKEY) -> Option<u8> {
    match property(devinst, key)? {
        (DEVPROP_TYPE_BYTE, b) if b.len() == 1 => Some(b[0]),
        _ => None,
    }
}

/// Логическое свойство (DEVPROP_BOOLEAN: 0 — ложь, иначе истина).
pub fn property_bool(devinst: u32, key: &DEVPROPKEY) -> Option<bool> {
    match property(devinst, key)? {
        (DEVPROP_TYPE_BOOLEAN, b) if b.len() == 1 => Some(b[0] != 0),
        _ => None,
    }
}

/// Строковое свойство (UTF-16, завершено нулём).
pub fn property_string(devinst: u32, key: &DEVPROPKEY) -> Option<String> {
    match property(devinst, key)? {
        (DEVPROP_TYPE_STRING, b) => {
            let wide: Vec<u16> = b
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&c| c != 0)
                .collect();
            let s = String::from_utf16_lossy(&wide).trim().to_string();
            (!s.is_empty()).then_some(s)
        }
        _ => None,
    }
}
