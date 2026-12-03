//! Обмен отчётами с HID-коллекциями (для протоколов производителей).
//!
//! Windows представляет каждую верхнеуровневую коллекцию HID отдельным
//! путём. Приёмник Logitech, например, имеет коллекцию коротких отчётов
//! HID++ (0xFF00/0x0001) и коллекцию длинных (0xFF00/0x0002). Ответ может
//! прийти в любую из них: ошибки приёмника — короткими отчётами, ответы
//! устройств — длинными. Поэтому транспорт открывает все нужные коллекции,
//! пишет в ту, чья длина выходного отчёта совпадает с запросом, и читает
//! из всех одновременно (перекрывающийся ввод-вывод + ожидание нескольких
//! событий с тайм-аутом).
//!
//! Драйвер HID выдаёт каждому открытому дескриптору собственную копию
//! входных отчётов, поэтому программа не забирает ответы у официального ПО
//! производителя, а чужие ответы просто пропускает протокольный уровень.
//!
//! Транспорт открывается на одну операцию (поиск или опрос) и закрывается
//! сразу после неё: во входных буферах не накапливаются старые отчёты.

use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use wdbm_protocols::{HidTransport, ProtocolError};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetPreparsedData, HidP_GetCaps, HIDP_CAPS, HIDP_STATUS_SUCCESS,
    PHIDP_PREPARSED_DATA,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::cm::last_error;

/// Время ожидания завершения записи.
const WRITE_TIMEOUT: Duration = Duration::from_millis(1000);

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: дескриптор получен из CreateFileW/CreateEventW и
        // закрывается один раз.
        unsafe { CloseHandle(self.0) };
    }
}

fn io_err(what: &str, code: u32) -> ProtocolError {
    ProtocolError::Io(format!("{what}: код ошибки {code}"))
}

fn new_event() -> Result<Handle, ProtocolError> {
    // SAFETY: событие с ручным сбросом, без имени.
    let e = unsafe { CreateEventW(null(), 1, 0, null()) };
    if e.is_null() {
        Err(io_err("CreateEventW", last_error()))
    } else {
        Ok(Handle(e))
    }
}

/// Одна открытая коллекция с постоянно ожидающим чтением.
struct Collection {
    // Порядок полей важен для Drop: сначала отменяется чтение (в Drop
    // коллекции), затем освобождаются буфер и OVERLAPPED.
    file: Handle,
    read_event: Handle,
    /// OVERLAPPED и буфер в куче: их адреса не меняются, пока чтение ждёт.
    read_ov: Box<OVERLAPPED>,
    read_buf: Box<[u8]>,
    read_pending: bool,
    output_len: usize,
}

impl Collection {
    fn open(path: &str) -> Result<Collection, ProtocolError> {
        let wide = crate::system::wide(path);
        // SAFETY: путь завершён нулём; остальные аргументы стандартные.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io_err("CreateFileW", last_error()));
        }
        let file = Handle(h);
        let (input_len, output_len) = report_lengths(&file)?;
        let read_event = new_event()?;
        // SAFETY: структура из целых чисел и указателей; нули допустимы.
        let mut read_ov: Box<OVERLAPPED> = Box::new(unsafe { zeroed() });
        read_ov.hEvent = read_event.0;
        Ok(Collection {
            file,
            read_event,
            read_ov,
            read_buf: vec![0u8; input_len.max(1)].into_boxed_slice(),
            read_pending: false,
            output_len,
        })
    }

    /// Запускает чтение, если оно ещё не ждёт. `Some(n)` — данные пришли
    /// сразу.
    fn arm(&mut self) -> Result<Option<usize>, ProtocolError> {
        if self.read_pending {
            return Ok(None);
        }
        let mut n = 0u32;
        // SAFETY: буфер и OVERLAPPED живут в куче до завершения или отмены
        // операции (см. Drop).
        let ok = unsafe {
            ReadFile(
                self.file.0,
                self.read_buf.as_mut_ptr(),
                self.read_buf.len() as u32,
                &mut n,
                &mut *self.read_ov,
            )
        };
        if ok != 0 {
            return Ok(Some(n as usize));
        }
        match last_error() {
            ERROR_IO_PENDING => {
                self.read_pending = true;
                Ok(None)
            }
            code => Err(io_err("ReadFile", code)),
        }
    }

    /// Результат завершившегося чтения.
    fn complete(&mut self) -> Result<usize, ProtocolError> {
        let mut n = 0u32;
        // SAFETY: операция завершена (событие установлено).
        let ok = unsafe { GetOverlappedResult(self.file.0, &*self.read_ov, &mut n, 0) };
        self.read_pending = false;
        if ok == 0 {
            return Err(io_err("GetOverlappedResult", last_error()));
        }
        Ok(n as usize)
    }

    fn write(&mut self, report: &[u8]) -> Result<(), ProtocolError> {
        // Выходной отчёт дополняется нулями до длины коллекции.
        let mut buf = vec![0u8; self.output_len.max(report.len())];
        buf[..report.len()].copy_from_slice(report);
        let event = new_event()?;
        // SAFETY: нули допустимы; событие задаётся ниже.
        let mut ov: OVERLAPPED = unsafe { zeroed() };
        ov.hEvent = event.0;
        let mut n = 0u32;
        // SAFETY: буфер и OVERLAPPED живут до завершения операции: при
        // тайм-ауте операция отменяется и её завершение дожидается ниже.
        let ok = unsafe { WriteFile(self.file.0, buf.as_ptr(), buf.len() as u32, &mut n, &mut ov) };
        if ok != 0 {
            return Ok(());
        }
        let code = last_error();
        if code != ERROR_IO_PENDING {
            return Err(io_err("WriteFile", code));
        }
        let events = [event.0];
        // SAFETY: массив из одного действительного события.
        let r = unsafe {
            WaitForMultipleObjects(1, events.as_ptr(), 0, WRITE_TIMEOUT.as_millis() as u32)
        };
        if r == WAIT_OBJECT_0 {
            // SAFETY: операция завершена.
            if unsafe { GetOverlappedResult(self.file.0, &ov, &mut n, 0) } == 0 {
                return Err(io_err("WriteFile", last_error()));
            }
            return Ok(());
        }
        // SAFETY: отменяем именно эту операцию и ждём её завершения, чтобы
        // буфер и OVERLAPPED не освободились раньше.
        unsafe {
            CancelIoEx(self.file.0, &ov);
            GetOverlappedResult(self.file.0, &ov, &mut n, 1);
        }
        Err(ProtocolError::Timeout)
    }
}

impl Drop for Collection {
    fn drop(&mut self) {
        if self.read_pending {
            let mut n = 0u32;
            // SAFETY: отменяем ожидающее чтение и дожидаемся завершения,
            // прежде чем освободить буфер и OVERLAPPED.
            unsafe {
                CancelIoEx(self.file.0, &*self.read_ov);
                GetOverlappedResult(self.file.0, &*self.read_ov, &mut n, 1);
            }
        }
    }
}

/// Длины входного и выходного отчётов коллекции.
fn report_lengths(file: &Handle) -> Result<(usize, usize), ProtocolError> {
    // SAFETY: значение-дескриптор, заполняется функцией.
    let mut pp: PHIDP_PREPARSED_DATA = unsafe { zeroed() };
    // SAFETY: открытый дескриптор и указатель на переменную.
    if unsafe { HidD_GetPreparsedData(file.0, &mut pp) } == 0 {
        return Err(io_err("HidD_GetPreparsedData", last_error()));
    }
    // SAFETY: структура из целых чисел.
    let mut caps: HIDP_CAPS = unsafe { zeroed() };
    // SAFETY: действительные preparsed data.
    let status = unsafe { HidP_GetCaps(pp, &mut caps) };
    // SAFETY: освобождаем один раз.
    unsafe { HidD_FreePreparsedData(pp) };
    if status != HIDP_STATUS_SUCCESS {
        return Err(ProtocolError::Io("HidP_GetCaps failed".into()));
    }
    Ok((
        usize::from(caps.InputReportByteLength),
        usize::from(caps.OutputReportByteLength),
    ))
}

/// Транспорт поверх нескольких коллекций одного устройства.
pub struct MultiCollection {
    collections: Vec<Collection>,
}

impl MultiCollection {
    /// Открывает коллекции. Ошибка — если не открылась ни одна.
    pub fn open(paths: &[String]) -> Result<MultiCollection, ProtocolError> {
        let mut collections = Vec::new();
        let mut last = None;
        for p in paths {
            match Collection::open(p) {
                Ok(c) => collections.push(c),
                Err(e) => last = Some(e),
            }
        }
        if collections.is_empty() {
            return Err(last.unwrap_or_else(|| ProtocolError::Io("no HID collections".into())));
        }
        Ok(MultiCollection { collections })
    }
}

impl HidTransport for MultiCollection {
    fn write_report(&mut self, report: &[u8]) -> Result<(), ProtocolError> {
        // Коллекция с точным совпадением длины, иначе — наименьшая
        // подходящая по длине.
        let target = self
            .collections
            .iter_mut()
            .filter(|c| c.output_len >= report.len())
            .min_by_key(|c| c.output_len)
            .ok_or_else(|| ProtocolError::Io("no collection accepts this report length".into()))?;
        target.write(report)
    }

    fn read_report(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, ProtocolError> {
        let deadline = Instant::now() + timeout;
        // Чтение, завершившееся сразу, возвращается без ожидания.
        for c in self.collections.iter_mut() {
            if let Some(n) = c.arm()? {
                let n = n.min(buf.len());
                buf[..n].copy_from_slice(&c.read_buf[..n]);
                return Ok(n);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ProtocolError::Timeout);
        }
        let events: Vec<HANDLE> = self.collections.iter().map(|c| c.read_event.0).collect();
        // SAFETY: массив действительных событий (их не больше 64).
        let r = unsafe {
            WaitForMultipleObjects(
                events.len() as u32,
                events.as_ptr(),
                0,
                left.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32,
            )
        };
        if r == WAIT_TIMEOUT {
            return Err(ProtocolError::Timeout);
        }
        let index = r.wrapping_sub(WAIT_OBJECT_0) as usize;
        let Some(c) = self.collections.get_mut(index) else {
            return Err(io_err("WaitForMultipleObjects", last_error()));
        };
        let n = c.complete()?.min(buf.len());
        buf[..n].copy_from_slice(&c.read_buf[..n]);
        Ok(n)
    }

    fn get_feature(&mut self, _buf: &mut [u8]) -> Result<usize, ProtocolError> {
        Err(ProtocolError::FeatureNotSupported)
    }
}
