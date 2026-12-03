//! Ядро Wireless Device Battery Monitor.
//!
//! Крейт не зависит от Windows и от внешних библиотек (кроме опционального
//! `serde`), поэтому вся логика тестируется на любой ОС без реальной периферии.
//!
//! Модули:
//! - [`device`] — общая модель устройств, идентификаторы, состояния;
//! - [`battery`] — монитор аккумуляторов: применение показаний, проверка
//!   достоверности, обработка ошибок, интервалы опроса;
//! - [`source`] — интерфейс источников данных и виртуальный источник для тестов;
//! - [`notify`] — правила уведомлений о низком заряде;
//! - [`priority`] — выбор устройства для иконки в трее;
//! - [`settings`] — модель настроек и их санитизация;
//! - [`i18n`] — локализация (тексты хранятся в `locales/*.lang`);
//! - [`fsx`] — атомарная запись файлов;
//! - [`logging`] — журнал ошибок с маскированием персональных данных;
//! - [`diagnostics`] — диагностический отчёт (TXT/JSON) со скрытием серийных
//!   номеров и Bluetooth-адресов.

pub mod autostart;
pub mod battery;
pub mod device;
pub mod diagnostics;
pub mod fsx;
pub mod i18n;
pub mod legal;
pub mod logging;
pub mod notify;
pub mod priority;
pub mod schedule;
pub mod settings;
pub mod source;
pub mod time;

/// Название приложения, используемое в путях, реестре и журнале.
pub const APP_NAME: &str = "Wireless Device Battery Monitor";
/// Короткое техническое имя (каталоги, имя значения в реестре автозапуска).
pub const APP_ID: &str = "WirelessDeviceBatteryMonitor";
/// Версия приложения (из Cargo.toml рабочей области).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
