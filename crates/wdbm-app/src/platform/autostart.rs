//! Ключ автозапуска в реестре текущего пользователя (HKCU, без прав
//! администратора). Логика — в [`wdbm_core::autostart`].

use std::ptr::{null, null_mut};

use wdbm_core::autostart::{approved_data_disabled, RunKey, APPROVED_KEY, RUN_KEY};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY, REG_EXPAND_SZ, REG_SZ,
};

use crate::system::wide;

/// Открытый ключ реестра.
struct Key(HKEY);

impl Key {
    fn open(path: &str, access: u32) -> Result<Key, u32> {
        let p = wide(path);
        let mut h: HKEY = null_mut();
        // SAFETY: строка завершена нулём, указатель на переменную-результат.
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, p.as_ptr(), 0, access, &mut h) };
        if status == 0 {
            Ok(Key(h))
        } else {
            Err(status)
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: ключ открыт и закрывается один раз.
        unsafe { RegCloseKey(self.0) };
    }
}

fn utf16_bytes_to_string(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// Ключ `HKCU\…\Run`.
pub struct RegistryRunKey;

impl RunKey for RegistryRunKey {
    fn values(&self) -> Result<Vec<(String, String)>, String> {
        let key = match Key::open(RUN_KEY, KEY_QUERY_VALUE) {
            Ok(k) => k,
            // Ключа нет — записей нет.
            Err(ERROR_FILE_NOT_FOUND) => return Ok(Vec::new()),
            Err(code) => return Err(format!("RegOpenKeyExW: код ошибки {code}")),
        };
        let mut out = Vec::new();
        let mut name = vec![0u16; 16_384];
        let mut data = vec![0u8; 4096];
        let mut index = 0u32;
        loop {
            let mut name_len = name.len() as u32;
            let mut data_len = data.len() as u32;
            let mut kind = 0u32;
            // SAFETY: буферы и их размеры корректны; reserved = null.
            let status = unsafe {
                RegEnumValueW(
                    key.0,
                    index,
                    name.as_mut_ptr(),
                    &mut name_len,
                    null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut data_len,
                )
            };
            match status {
                0 => {
                    if kind == REG_SZ || kind == REG_EXPAND_SZ {
                        let n = String::from_utf16_lossy(&name[..name_len as usize]);
                        let d = utf16_bytes_to_string(&data[..data_len as usize]);
                        out.push((n, d));
                    }
                    index += 1;
                }
                ERROR_MORE_DATA => {
                    // Данные длиннее буфера: увеличиваем и читаем то же
                    // значение ещё раз.
                    let need = (data_len as usize).max(data.len() * 2);
                    if need > 1 << 20 {
                        index += 1; // аномально длинное значение — пропускаем
                    } else {
                        data.resize(need, 0);
                    }
                }
                ERROR_NO_MORE_ITEMS => break,
                code => return Err(format!("RegEnumValueW: код ошибки {code}")),
            }
        }
        Ok(out)
    }

    fn set(&mut self, name: &str, data: &str) -> Result<(), String> {
        let key = Key::open(RUN_KEY, KEY_SET_VALUE)
            .map_err(|code| format!("RegOpenKeyExW: код ошибки {code}"))?;
        let n = wide(name);
        let d = wide(data);
        // SAFETY: открытый ключ; данные — UTF-16 с нулём, размер в байтах.
        let status = unsafe {
            RegSetValueExW(
                key.0,
                n.as_ptr(),
                0,
                REG_SZ,
                d.as_ptr().cast(),
                (d.len() * 2) as u32,
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("RegSetValueExW: код ошибки {status}"))
        }
    }

    fn delete(&mut self, name: &str) -> Result<(), String> {
        let key = match Key::open(RUN_KEY, KEY_SET_VALUE) {
            Ok(k) => k,
            Err(ERROR_FILE_NOT_FOUND) => return Ok(()),
            Err(code) => return Err(format!("RegOpenKeyExW: код ошибки {code}")),
        };
        let n = wide(name);
        // SAFETY: открытый ключ, имя завершено нулём.
        let status = unsafe { RegDeleteValueW(key.0, n.as_ptr()) };
        match status {
            0 | ERROR_FILE_NOT_FOUND => Ok(()),
            code => Err(format!("RegDeleteValueW: код ошибки {code}")),
        }
    }
}

/// Отключена ли запись пользователем в «Диспетчер задач → Автозагрузка».
pub fn disabled_in_task_manager(name: &str) -> bool {
    let Ok(key) = Key::open(APPROVED_KEY, KEY_QUERY_VALUE) else {
        return false;
    };
    let n = wide(name);
    let mut kind = 0u32;
    let mut buf = [0u8; 64];
    let mut len = buf.len() as u32;
    // SAFETY: открытый ключ, буфер и размер корректны.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            n.as_ptr(),
            null(),
            &mut kind,
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    status == 0 && kind == REG_BINARY && approved_data_disabled(&buf[..len as usize])
}

/// Путь к работающему EXE.
pub fn current_exe() -> Result<String, String> {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| e.to_string())
}
