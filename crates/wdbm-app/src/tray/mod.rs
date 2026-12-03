//! Системный трей (модуль tray).
//!
//! - [`render`] — отрисовка иконки в четырёх вариантах (чистые функции);
//! - [`model`] — выбор устройства и текст подсказки (чистые функции);
//! - `icon` — значок в области уведомлений Windows и меню (только Windows).

pub mod model;
pub mod render;

#[cfg(windows)]
mod icon;

#[cfg(windows)]
pub use icon::{Tray, TrayCommand};
