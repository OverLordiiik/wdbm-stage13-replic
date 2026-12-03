//! Точка входа Wireless Device Battery Monitor.
//!
//! Здесь только запуск: вся логика жизненного цикла — в модуле [`app`].

// В релизной сборке не открывать консольное окно.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod diagnostics;
mod discovery;
mod notifications;
mod paths;
mod platform;
mod settings_ui;
mod single_instance;
mod system;
mod tray;
mod ui;
mod updates;
mod view;
mod worker;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    app::run(&args)
}
