//! Razer HyperSpeed.
//!
//! Официальной документации протокола нет. Существует реализация сообщества
//! (OpenRazer), полученная обратной разработкой. По правилам проекта на
//! этапе 1 устройства Razer — «только диагностика»; адаптер может появиться
//! на этапе 6 как `Experimental` (выключен по умолчанию) после сбора
//! диагностических отчётов с реальных устройств.

use crate::{HidInterfaceInfo, Identification, ProtocolFamily, SupportLevel};

pub const VID_RAZER: u16 = 0x1532;

const VENDOR_SOFTWARE: &[&str] = &["RazerCentralService.exe", "Razer Synapse Service.exe"];

pub fn identify(info: &HidInterfaceInfo) -> Option<Identification> {
    (info.vendor_id == VID_RAZER).then_some(Identification {
        family: ProtocolFamily::RazerHyperSpeed,
        support: SupportLevel::DiagnosticOnly,
        note: "no public protocol documentation; diagnostics only",
        vendor_software: VENDOR_SOFTWARE,
    })
}
