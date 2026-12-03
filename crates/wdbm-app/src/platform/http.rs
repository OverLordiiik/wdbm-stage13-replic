//! HTTPS-запросы через WinHTTP (входит в Windows): системные настройки
//! прокси, проверка сертификатов Windows, TLS от системы. Используется
//! только для обновлений. Перенаправления с HTTPS на HTTP WinHTTP не
//! выполняет (политика по умолчанию).

use std::io::{self, Read};
use std::ptr::{null, null_mut};

use wdbm_updater::transport::{Response, Transport};
use wdbm_updater::url::HttpsUrl;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};

use crate::system::wide;

// Значения из winhttp.h.
const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
/// Таймауты, мс: разрешение имени, соединение, отправка, приём.
const TIMEOUT_MS: i32 = 30_000;

/// Дескриптор WinHTTP, закрывается при уничтожении.
struct Handle(*mut core::ffi::c_void);

// SAFETY: дескрипторы WinHTTP можно использовать из любого потока; здесь
// каждый запрос принадлежит одному потоку.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: дескриптор получен от WinHTTP и закрывается один раз.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn last_error(what: &str) -> String {
    // SAFETY: вызов без аргументов.
    let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    let hint = match code {
        12002 => " (таймаут)",
        12007 => " (сервер не найден)",
        12029 | 12030 => " (нет соединения)",
        12175 | 12044 | 12045 | 12057 => " (ошибка сертификата TLS)",
        _ => "",
    };
    format!("{what}: код {code}{hint}")
}

pub struct WinHttpTransport {
    user_agent: Vec<u16>,
}

impl WinHttpTransport {
    pub fn new() -> WinHttpTransport {
        WinHttpTransport {
            // Только название и версия программы, без сведений о системе.
            user_agent: wide(&format!("WDBM/{}", wdbm_core::APP_VERSION)),
        }
    }
}

/// Тело ответа. Держит все дескрипторы, пока чтение не закончено.
struct Body {
    request: Handle,
    _connection: Handle,
    _session: Handle,
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let mut read = 0u32;
        // SAFETY: буфер действителен на всю длину `len`.
        let ok =
            unsafe { WinHttpReadData(self.request.0, buf.as_mut_ptr().cast(), len, &mut read) };
        if ok == 0 {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                last_error("WinHttpReadData"),
            ));
        }
        Ok(read as usize)
    }
}

fn query_number(request: &Handle, info: u32) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: буфер — одна переменная u32, размер указан.
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            info | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut value as *mut u32).cast(),
            &mut size,
            null_mut(),
        )
    };
    (ok != 0).then_some(value)
}

impl Transport for WinHttpTransport {
    fn get(&self, url: &str, range_from: Option<u64>) -> Result<Response, String> {
        let u = HttpsUrl::parse(url)?;
        // SAFETY: строки завершены нулём; прокси — системный (null).
        let session = Handle(unsafe {
            WinHttpOpen(
                self.user_agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY as _,
                null(),
                null(),
                0,
            )
        });
        if session.0.is_null() {
            return Err(last_error("WinHttpOpen"));
        }
        // SAFETY: открытый дескриптор сессии.
        unsafe { WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS) };

        let host = wide(&u.host);
        // SAFETY: открытая сессия, имя сервера завершено нулём.
        let connection = Handle(unsafe { WinHttpConnect(session.0, host.as_ptr(), u.port, 0) });
        if connection.0.is_null() {
            return Err(last_error("WinHttpConnect"));
        }

        let verb = wide("GET");
        let path = wide(&u.path);
        // SAFETY: открытое соединение; версия, источник и типы — по
        // умолчанию (null); только HTTPS.
        let request = Handle(unsafe {
            WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE as _,
            )
        });
        if request.0.is_null() {
            return Err(last_error("WinHttpOpenRequest"));
        }

        let headers = range_from.map(|from| wide(&format!("Range: bytes={from}-\r\n")));
        let (hp, hl) = match &headers {
            // Длина без завершающего нуля.
            Some(h) => (h.as_ptr(), (h.len() - 1) as u32),
            None => (null(), 0),
        };
        // SAFETY: открытый запрос; заголовки — строка UTF-16 длиной hl.
        let sent = unsafe { WinHttpSendRequest(request.0, hp, hl, null(), 0, 0, 0) };
        if sent == 0 {
            return Err(last_error("WinHttpSendRequest"));
        }
        // SAFETY: открытый запрос после отправки.
        if unsafe { WinHttpReceiveResponse(request.0, null_mut()) } == 0 {
            return Err(last_error("WinHttpReceiveResponse"));
        }
        let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE)
            .and_then(|s| u16::try_from(s).ok())
            .ok_or_else(|| "нет кода ответа".to_string())?;
        let content_length = query_number(&request, WINHTTP_QUERY_CONTENT_LENGTH).map(u64::from);
        Ok(Response {
            status,
            content_length,
            body: Box::new(Body {
                request,
                _connection: connection,
                _session: session,
            }),
        })
    }
}
