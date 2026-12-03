//! Уведомления о подключении и отключении устройств
//! (`CM_Register_Notification`, Windows 8+).
//!
//! Подписка на появление и исчезновение интерфейсов устройств всех
//! классов. Сюда попадают USB-устройства, приёмники, а также подключение
//! и отключение Bluetooth-устройств (Windows создаёт и удаляет их
//! HID- и аудиоинтерфейсы). Само уведомление ничего не читает: оно только
//! просит фоновый поток выполнить поиск, и тот объединяет серию событий в
//! один проход.
//!
//! Если подписка не удалась, программа работает как раньше: новые
//! устройства находятся при плановом поиске.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};

use wdbm_core::{log_debug, log_warn};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Register_Notification, CM_Unregister_Notification, CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA,
    CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_FLAG_ALL_INTERFACE_CLASSES,
    CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CR_SUCCESS, HCMNOTIFICATION,
};

/// Обработчик: вызывается из пула потоков Windows.
type Callback = Box<dyn Fn() + Send + Sync>;

/// Активная подписка. При уничтожении подписка снимается, затем
/// освобождается обработчик (Windows гарантирует, что после возврата из
/// `CM_Unregister_Notification` обратных вызовов больше не будет).
pub struct DeviceWatcher {
    handle: HCMNOTIFICATION,
    context: *mut Callback,
}

// SAFETY: дескриптор и указатель используются только для отписки в Drop;
// обработчик сам по себе Send + Sync.
unsafe impl Send for DeviceWatcher {}

extern "system" fn on_event(
    _notify: HCMNOTIFICATION,
    context: *const c_void,
    _action: CM_NOTIFY_ACTION,
    _data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    if !context.is_null() {
        // SAFETY: контекст — указатель на Callback, который живёт до отписки.
        let callback = unsafe { &*context.cast::<Callback>() };
        callback();
    }
    0 // ERROR_SUCCESS
}

impl DeviceWatcher {
    /// Подписывается на события. `None` — подписка недоступна.
    pub fn start(on_change: impl Fn() + Send + Sync + 'static) -> Option<DeviceWatcher> {
        let context: *mut Callback = Box::into_raw(Box::new(Box::new(on_change)));

        // SAFETY: структура из целых чисел и объединения; при флаге
        // «все классы» поле класса не используется и остаётся нулевым.
        let mut filter: CM_NOTIFY_FILTER = unsafe { zeroed() };
        filter.cbSize = size_of::<CM_NOTIFY_FILTER>() as u32;
        filter.Flags = CM_NOTIFY_FILTER_FLAG_ALL_INTERFACE_CLASSES;
        filter.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE;

        // SAFETY: дескриптор-значение, заполняется функцией.
        let mut handle: HCMNOTIFICATION = unsafe { zeroed() };
        // SAFETY: фильтр и контекст действительны; контекст живёт до Drop.
        let r = unsafe {
            CM_Register_Notification(&filter, context.cast(), Some(on_event), &mut handle)
        };
        if r != CR_SUCCESS {
            log_warn!("подписка на события устройств недоступна: код {r}");
            // SAFETY: подписки нет, обработчик никем не используется.
            drop(unsafe { Box::from_raw(context) });
            return None;
        }
        log_debug!("подписка на события устройств активна");
        Some(DeviceWatcher { handle, context })
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        // SAFETY: дескриптор получен из CM_Register_Notification; отписка
        // выполняется не из обратного вызова.
        unsafe { CM_Unregister_Notification(self.handle) };
        // SAFETY: после отписки обратных вызовов нет; указатель получен из
        // Box::into_raw и освобождается один раз.
        drop(unsafe { Box::from_raw(self.context) });
    }
}
