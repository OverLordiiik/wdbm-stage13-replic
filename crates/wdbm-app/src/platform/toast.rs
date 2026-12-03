//! Показ уведомлений Windows (всплывающие уведомления и центр уведомлений).
//!
//! Используется WinRT `Windows.UI.Notifications`. Программа без пакета MSIX
//! должна сообщить Windows свой идентификатор приложения (AUMID), иначе
//! уведомления не показываются. Регистрация выполняется без прав
//! администратора двумя способами:
//! - установщик создаёт ярлык в меню «Пуск» с этим AUMID;
//! - программа при первом уведомлении записывает
//!   `HKCU\Software\Classes\AppUserModelId\<AUMID>` (имя и значок) — это
//!   нужно для переносной версии. Деинсталлятор удаляет этот ключ.
//!
//! Других записей в систему нет. Уведомление содержит только имя
//! устройства и процент; щелчок по нему ничего не запускает (обработчик
//! активации COM не регистрируется).

use std::path::Path;
use std::sync::OnceLock;

use windows::core::HSTRING;
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};

use crate::notifications::toast_xml;
use crate::system::wide;

/// Идентификатор приложения для уведомлений. Совпадает с `AppUserModelID`
/// ярлыка в `installer/wdbm.iss`.
pub const AUMID: &str = "WDBM.WirelessDeviceBatteryMonitor";

/// Значок уведомления (тот же, что у окна).
const ICON_PNG: &[u8] = include_bytes!("../../../../assets/icon.png");
const ICON_FILE: &str = "notification-icon.png";

static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();

/// Регистрирует AUMID (один раз за запуск). `data_dir` — каталог данных
/// программы, куда кладётся значок уведомления.
pub fn ensure_registered(data_dir: &Path) -> Result<(), String> {
    REGISTERED.get_or_init(|| register(data_dir)).clone()
}

fn register(data_dir: &Path) -> Result<(), String> {
    let icon = data_dir.join(ICON_FILE);
    let current = std::fs::read(&icon).ok();
    if current.as_deref() != Some(ICON_PNG) {
        // Без значка уведомление всё равно показывается — не ошибка.
        if let Err(e) = std::fs::write(&icon, ICON_PNG) {
            wdbm_core::log_warn!("значок уведомлений не записан: {e}");
        }
    }

    let subkey = wide(&format!("Software\\Classes\\AppUserModelId\\{AUMID}"));
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: строка завершена нулём, указатель на переменную-результат.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(format!("RegCreateKeyExW: код ошибки {status}"));
    }
    let result = set_string(key, "DisplayName", wdbm_core::APP_NAME)
        .and_then(|()| set_string(key, "IconUri", &icon.to_string_lossy()));
    // SAFETY: ключ открыт выше и закрывается один раз.
    unsafe { RegCloseKey(key) };
    result
}

fn set_string(key: HKEY, name: &str, value: &str) -> Result<(), String> {
    let name_w = wide(name);
    let data = wide(value);
    let bytes = (data.len() * 2) as u32;
    // SAFETY: открытый ключ; данные — строка UTF-16 с нулём, размер в байтах.
    let status =
        unsafe { RegSetValueExW(key, name_w.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), bytes) };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("RegSetValueExW({name}): код ошибки {status}"))
    }
}

/// Показывает уведомление. `tag` — метка: новое уведомление с той же меткой
/// заменяет прежнее в центре уведомлений.
///
/// Если пользователь отключил уведомления в параметрах Windows или включён
/// режим «Не беспокоить», Windows не показывает уведомление, но вызов
/// завершается успешно — это решение пользователя.
pub fn show(title: &str, body: &str, tag: &str) -> Result<(), String> {
    let err = |what: &str, e: windows::core::Error| format!("{what}: {e}");
    let xml = XmlDocument::new().map_err(|e| err("XmlDocument", e))?;
    xml.LoadXml(&HSTRING::from(toast_xml(title, body)))
        .map_err(|e| err("LoadXml", e))?;
    let toast = ToastNotification::CreateToastNotification(&xml)
        .map_err(|e| err("ToastNotification", e))?;
    toast
        .SetTag(&HSTRING::from(tag))
        .map_err(|e| err("SetTag", e))?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))
        .map_err(|e| err("CreateToastNotifierWithId", e))?;
    notifier.Show(&toast).map_err(|e| err("Show", e))
}
