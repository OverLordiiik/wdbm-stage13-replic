//! HyperX.
//!
//! Публичной документации протокола нет — только диагностика. Исторически
//! устройства HyperX выпускались под VID Kingston (0x0951); новые модели
//! могут использовать VID HP (0x03F0), но этот VID принадлежит множеству
//! устройств HP, поэтому по нему распознаются только интерфейсы, в имени
//! продукта которых есть «HyperX».

use crate::{HidInterfaceInfo, Identification, ProtocolFamily, SupportLevel};

pub const VID_KINGSTON: u16 = 0x0951;
pub const VID_HP: u16 = 0x03f0;

pub fn identify(info: &HidInterfaceInfo) -> Option<Identification> {
    let named_hyperx = info
        .product
        .as_deref()
        .is_some_and(|p| p.to_ascii_lowercase().contains("hyperx"));
    let matches = info.vendor_id == VID_KINGSTON || (info.vendor_id == VID_HP && named_hyperx);
    matches.then_some(Identification {
        family: ProtocolFamily::HyperX,
        support: SupportLevel::DiagnosticOnly,
        note: "no public protocol documentation; diagnostics only",
        vendor_software: &[],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hp_vid_requires_hyperx_name() {
        let mut info = HidInterfaceInfo {
            vendor_id: VID_HP,
            product_id: 1,
            ..Default::default()
        };
        assert!(
            identify(&info).is_none(),
            "обычное устройство HP — не HyperX"
        );
        info.product = Some("HyperX Cloud II Wireless".into());
        assert!(identify(&info).is_some());
    }
}
