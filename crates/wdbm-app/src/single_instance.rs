//! Единственный экземпляр программы.
//!
//! - Именованный мьютекс в сессии пользователя показывает, что программа
//!   уже запущена.
//! - Именованное событие позволяет второму экземпляру попросить первый
//!   показать окно (вместо сообщения «уже запущена»), после чего второй
//!   экземпляр завершается.

/// Пока значение живо, другие экземпляры видят, что программа запущена.
pub struct InstanceGuard {
    #[cfg(windows)]
    mutex: windows_sys::Win32::Foundation::HANDLE,
    /// Событие активации (auto-reset). Хранится как число, чтобы передать
    /// в поток ожидания; закрывается системой при завершении процесса.
    #[cfg(windows)]
    activate_event: usize,
}

#[cfg(windows)]
fn mutex_name() -> Vec<u16> {
    crate::system::wide(&format!("Local\\{}.SingleInstance", wdbm_core::APP_ID))
}

#[cfg(windows)]
fn event_name() -> Vec<u16> {
    crate::system::wide(&format!("Local\\{}.Activate", wdbm_core::APP_ID))
}

/// `Ok(Some(guard))` — это первый экземпляр; `Ok(None)` — программа уже
/// запущена; `Err` — проверить не удалось (запуск продолжается).
#[cfg(windows)]
pub fn acquire() -> Result<Option<InstanceGuard>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW};

    let name = mutex_name();
    // SAFETY: имя — корректная строка UTF-16 с нулём на конце, атрибуты
    // безопасности по умолчанию (null).
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if mutex.is_null() {
        // SAFETY: вызов без аргументов.
        let code = unsafe { GetLastError() };
        return Err(format!("CreateMutexW: код ошибки {code}"));
    }
    // SAFETY: вызов без аргументов, сразу после CreateMutexW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: дескриптор получен выше и больше не используется.
        unsafe { CloseHandle(mutex) };
        return Ok(None);
    }

    let ev_name = event_name();
    // SAFETY: как выше; событие с автосбросом, изначально не установлено.
    let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, ev_name.as_ptr()) };
    Ok(Some(InstanceGuard {
        mutex,
        activate_event: event as usize,
    }))
}

#[cfg(not(windows))]
pub fn acquire() -> Result<Option<InstanceGuard>, String> {
    Ok(Some(InstanceGuard {}))
}

/// Просит уже запущенный экземпляр показать окно. `true` — сигнал отправлен.
#[cfg(windows)]
pub fn signal_existing() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};

    let name = event_name();
    // SAFETY: имя завершено нулём.
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if event.is_null() {
        return false;
    }
    // SAFETY: дескриптор только что открыт и закрывается один раз.
    let ok = unsafe { SetEvent(event) } != 0;
    unsafe { CloseHandle(event) };
    ok
}

#[cfg(not(windows))]
pub fn signal_existing() -> bool {
    false
}

impl InstanceGuard {
    /// Запускает поток, который ждёт сигнала активации и вызывает
    /// `on_activate`. Поток один на всё время работы и большую часть времени
    /// спит в `WaitForSingleObject`, не потребляя процессор.
    #[cfg(windows)]
    pub fn listen_for_activation(&self, on_activate: impl Fn() + Send + 'static) {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};

        let event = self.activate_event;
        if event == 0 {
            wdbm_core::log_warn!(
                "событие активации не создано — повторный запуск покажет сообщение"
            );
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("wdbm-activation".into())
            .spawn(move || loop {
                // SAFETY: дескриптор события живёт до завершения процесса.
                let r = unsafe { WaitForSingleObject(event as _, INFINITE) };
                if r != WAIT_OBJECT_0 {
                    wdbm_core::log_warn!("ожидание активации прервано: код {r}");
                    break;
                }
                on_activate();
            });
        if let Err(e) = spawned {
            wdbm_core::log_warn!("не удалось запустить поток активации: {e}");
        }
    }

    #[cfg(not(windows))]
    pub fn listen_for_activation(&self, _on_activate: impl Fn() + Send + 'static) {}
}

#[cfg(windows)]
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: дескриптор мьютекса принадлежит этой структуре и
        // закрывается один раз. Событие не закрываем: его может ждать поток
        // активации; система освободит его при завершении процесса.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.mutex) };
    }
}
