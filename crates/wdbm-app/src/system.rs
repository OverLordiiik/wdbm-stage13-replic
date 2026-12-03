//! Небольшие системные функции Windows: язык, тема, часовой пояс, шрифт
//! значков, окно сообщения, прозрачность окна, открытие папки. Вне Windows — безопасные значения по умолчанию
//! (используется только при разработке).

/// Строка UTF-16 с завершающим нулём для Win32 API.
#[cfg(windows)]
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Имя локали пользователя Windows, например `ru-RU`.
#[cfg(windows)]
pub fn user_locale_name() -> String {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    const LOCALE_NAME_MAX_LENGTH: usize = 85;
    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
    // SAFETY: буфер указанной длины принадлежит нам.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 1 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(len as usize - 1)])
}

#[cfg(not(windows))]
pub fn user_locale_name() -> String {
    std::env::var("LANG").unwrap_or_default()
}

/// Читает значение DWORD из `HKEY_CURRENT_USER`.
#[cfg(windows)]
fn read_hkcu_dword(subkey: &str, name: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key = wide(subkey);
    let value = wide(name);
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: строки завершены нулём, буфер данных — u32 указанного размера.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(data)
}

#[cfg(windows)]
const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

/// Включена ли тёмная тема приложений в Windows (`AppsUseLightTheme` = 0).
#[cfg(windows)]
pub fn system_prefers_dark() -> bool {
    read_hkcu_dword(PERSONALIZE_KEY, "AppsUseLightTheme") == Some(0)
}

#[cfg(not(windows))]
pub fn system_prefers_dark() -> bool {
    false
}

/// Светлая ли панель задач (`SystemUsesLightTheme` = 1). По умолчанию в
/// Windows 10/11 панель задач тёмная.
#[cfg(windows)]
pub fn taskbar_is_light() -> bool {
    read_hkcu_dword(PERSONALIZE_KEY, "SystemUsesLightTheme") == Some(1)
}

#[cfg(not(windows))]
pub fn taskbar_is_light() -> bool {
    false
}

/// Смещение местного времени от UTC в секундах (с учётом летнего времени).
#[cfg(windows)]
pub fn local_utc_offset_secs() -> i64 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    const TIME_ZONE_ID_INVALID: u32 = 0xFFFF_FFFF;
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    // SAFETY: структура из целых чисел; нулевое значение допустимо.
    let mut tzi: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: указатель на нашу структуру.
    let id = unsafe { GetTimeZoneInformation(&mut tzi) };
    if id == TIME_ZONE_ID_INVALID {
        return 0;
    }
    let extra = if id == TIME_ZONE_ID_DAYLIGHT {
        tzi.DaylightBias
    } else {
        tzi.StandardBias
    };
    // Bias: UTC = местное время + Bias (в минутах).
    -i64::from(tzi.Bias + extra) * 60
}

#[cfg(not(windows))]
pub fn local_utc_offset_secs() -> i64 {
    0
}

/// Шрифт значков: «Segoe Fluent Icons» (Windows 11) или «Segoe MDL2 Assets»
/// (Windows 10). Коды используемых значков совпадают в обоих шрифтах.
#[cfg(windows)]
pub fn icon_font() -> &'static str {
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    let fluent = std::path::Path::new(&windir)
        .join("Fonts")
        .join("SegoeIcons.ttf");
    if fluent.exists() {
        "Segoe Fluent Icons"
    } else {
        "Segoe MDL2 Assets"
    }
}

#[cfg(not(windows))]
pub fn icon_font() -> &'static str {
    "Segoe MDL2 Assets"
}

/// Простое модальное сообщение (до создания главного окна).
#[cfg(windows)]
pub fn show_message(title: &str, text: &str, is_error: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK,
    };
    let title = wide(title);
    let text = wide(text);
    let icon = if is_error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    // SAFETY: строки завершены нулём, окно-владелец отсутствует.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | icon,
        )
    };
}

#[cfg(not(windows))]
pub fn show_message(title: &str, text: &str, _is_error: bool) {
    eprintln!("{title}: {text}");
}

/// Непрозрачность окна, 60..=100 %. Применяется через стиль `WS_EX_LAYERED`
/// и `SetLayeredWindowAttributes`; при 100 % стиль снимается, чтобы окно
/// рисовалось без лишнего слоя. Окно должно быть показано (до первого показа
/// у него нет системного дескриптора).
#[cfg(windows)]
pub fn set_window_opacity(window: &slint::Window, percent: u8) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetLayeredWindowAttributes, SetWindowLongPtrW, GWL_EXSTYLE, LWA_ALPHA,
        WS_EX_LAYERED,
    };
    let handle = window.window_handle();
    let Ok(raw) = handle.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(w) = raw.as_raw() else {
        return;
    };
    let hwnd = w.hwnd.get() as HWND;
    let layered = WS_EX_LAYERED as isize;
    // SAFETY: дескриптор окна этого процесса, получен от Slint.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if percent >= 100 {
            if ex & layered != 0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !layered);
            }
            return;
        }
        if ex & layered == 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | layered);
        }
        let alpha = (u32::from(percent.max(wdbm_core::settings::MIN_OPACITY)) * 255 / 100) as u8;
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
    }
}

#[cfg(not(windows))]
pub fn set_window_opacity(_window: &slint::Window, _percent: u8) {}

/// Открывает папку в Проводнике.
pub fn open_folder(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    let program = "explorer.exe";
    #[cfg(not(windows))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
