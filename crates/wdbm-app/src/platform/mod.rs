//! Платформенные источники данных Windows.
//!
//! - [`hid`] — USB HID: перечисление интерфейсов (SetupAPI + HID API),
//!   группировка составных устройств, стандартный уровень заряда HID,
//!   распознавание приёмников 2.4 ГГц.
//! - [`bluetooth`] — Bluetooth (классический и LE): заряд и подключение из
//!   свойств диспетчера устройств, которые заполняет сама Windows.
//! - [`hid_io`] — обмен отчётами с несколькими HID-коллекциями сразу
//!   (протоколы производителей, например Logitech HID++).
//! - [`watch`] — уведомления Windows о подключении и отключении устройств.
//! - [`toast`] — показ уведомлений о низком заряде.
//! - [`autostart`] — ключ автозапуска в реестре текущего пользователя.
//! - [`http`] — HTTPS через WinHTTP (только для обновлений).
//! - [`cm`] — общие помощники SetupAPI / CfgMgr32.

#[cfg(windows)]
pub mod autostart;
#[cfg(windows)]
pub mod bluetooth;
#[cfg(windows)]
mod cm;
#[cfg(windows)]
pub mod hid;
#[cfg(windows)]
mod hid_io;
#[cfg(windows)]
pub mod http;
#[cfg(windows)]
pub mod toast;
#[cfg(windows)]
pub mod watch;

use wdbm_core::source::DeviceSource;

/// Все источники данных, доступные на этой платформе.
pub fn sources() -> Vec<Box<dyn DeviceSource>> {
    #[allow(unused_mut)]
    let mut list: Vec<Box<dyn DeviceSource>> = Vec::new();
    #[cfg(windows)]
    {
        list.push(Box::new(hid::HidSource::new()));
        list.push(Box::new(bluetooth::BluetoothSource::new()));
    }
    list
}
