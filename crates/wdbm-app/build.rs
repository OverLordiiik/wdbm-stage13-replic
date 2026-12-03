//! Сборка: компиляция интерфейса Slint и встраивание иконки и сведений о
//! версии в EXE (ресурсы Windows).

mod build_licenses;

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config)
        .expect("ошибка компиляции интерфейса Slint");

    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-changed=../../assets/icon.png");
    println!("cargo:rerun-if-changed=../../locales");
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    println!("cargo:rerun-if-changed=build_licenses.rs");

    // Список лицензий библиотек для окна «О программе».
    let text = build_licenses::generate(std::path::Path::new("../../Cargo.lock"));
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out.join("third_party_licenses.txt"), text)
        .expect("не удалось записать список лицензий");

    embed_windows_resources();
}

/// Иконка и сведения о версии в свойствах EXE (нужен rc.exe из Windows SDK,
/// который ставится вместе с Visual Studio Build Tools).
#[cfg(windows)]
fn embed_windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/icon.ico");
    res.set("ProductName", "Wireless Device Battery Monitor");
    res.set("FileDescription", "Wireless Device Battery Monitor");
    res.set("CompanyName", "WDBM contributors");
    res.set("LegalCopyright", "MIT License");
    res.set("OriginalFilename", "WirelessDeviceBatteryMonitor.exe");
    res.compile().expect("не удалось встроить ресурсы Windows");
}

#[cfg(not(windows))]
fn embed_windows_resources() {}
