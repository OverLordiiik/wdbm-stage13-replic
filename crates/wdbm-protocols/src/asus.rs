//! ASUS ROG Omni.
//!
//! Публичной документации протокола нет — только диагностика. Распознавание
//! идёт по VID ASUS; конкретные PID приёмников Omni будут внесены по
//! диагностическим отчётам с реальных устройств.

use crate::{HidInterfaceInfo, Identification, ProtocolFamily, SupportLevel};

pub const VID_ASUS: u16 = 0x0b05;

pub fn identify(info: &HidInterfaceInfo) -> Option<Identification> {
    (info.vendor_id == VID_ASUS).then_some(Identification {
        family: ProtocolFamily::AsusRogOmni,
        support: SupportLevel::DiagnosticOnly,
        note: "no public protocol documentation; diagnostics only",
        vendor_software: &[],
    })
}
