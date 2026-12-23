use crate::hardware::devices::{
    is_known_crazylight, is_logitech_receiver, is_wired_crazylight, razer_device_spec,
    MouseBackendKind, MouseIdentity, CRAZYLIGHT_VENDOR_ID, RAZER_VENDOR_ID,
};
use crate::hardware::win_usb_enum::UsbDeviceSummary;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoverySummary {
    pub supported_razer: Vec<UsbDeviceSummary>,
    pub known_crazylight: Vec<UsbDeviceSummary>,
    pub unknown_pulsar: Vec<UsbDeviceSummary>,
    pub logitech_receivers: Vec<UsbDeviceSummary>,
}

impl DiscoverySummary {
    pub fn classify(devices: &[UsbDeviceSummary]) -> Self {
        let mut summary = Self::default();
        for dev in devices {
            if dev.vendor_id == RAZER_VENDOR_ID && razer_device_spec(dev.product_id).is_some() {
                summary.supported_razer.push(dev.clone());
            } else if is_known_crazylight(dev.vendor_id, dev.product_id) {
                summary.known_crazylight.push(dev.clone());
            } else if dev.vendor_id == CRAZYLIGHT_VENDOR_ID {
                summary.unknown_pulsar.push(dev.clone());
            } else if is_logitech_receiver(dev.vendor_id, dev.product_id) {
                summary.logitech_receivers.push(dev.clone());
            }
        }
        summary
    }

    pub fn choose_preferred_mouse_path(&self) -> Option<MouseBackendKind> {
        if !self.supported_razer.is_empty() {
            Some(MouseBackendKind::Razer)
        } else if !self.known_crazylight.is_empty() {
            Some(MouseBackendKind::Pulsar)
        } else if !self.logitech_receivers.is_empty() {
            Some(MouseBackendKind::Logitech)
        } else {
            None
        }
    }

    /// Fallback preference when no user input activity has selected a mouse yet:
    /// 1. Razer over Pulsar
    /// 2. Pulsar over Logitech, whose receiver may belong to a mouse that isn't supported
    /// 3. Within Pulsar, wired (`0x3414`/`0x3524`) ahead of wireless (`0x5406`)
    pub fn fallback_mouse(&self) -> Option<MouseIdentity> {
        if let Some(razer) = self.supported_razer.first() {
            return Some(MouseIdentity {
                backend: MouseBackendKind::Razer,
                vendor_id: razer.vendor_id,
                product_id: razer.product_id,
                serial_number: razer.serial_number.clone(),
            });
        }
        if let Some(wired) = self
            .known_crazylight
            .iter()
            .find(|d| is_wired_crazylight(d.vendor_id, d.product_id))
        {
            return Some(MouseIdentity {
                backend: MouseBackendKind::Pulsar,
                vendor_id: wired.vendor_id,
                product_id: wired.product_id,
                serial_number: wired.serial_number.clone(),
            });
        }
        let pulsar = self
            .known_crazylight
            .first()
            .map(|d| (MouseBackendKind::Pulsar, d));
        let logitech = || {
            self.logitech_receivers
                .first()
                .map(|d| (MouseBackendKind::Logitech, d))
        };
        pulsar.or_else(logitech).map(|(backend, d)| MouseIdentity {
            backend,
            vendor_id: d.vendor_id,
            product_id: d.product_id,
            serial_number: d.serial_number.clone(),
        })
    }

    pub fn available_mice(&self) -> Vec<MouseIdentity> {
        let mut out = Vec::with_capacity(self.supported_razer.len() + self.known_crazylight.len());
        for d in &self.supported_razer {
            out.push(MouseIdentity {
                backend: MouseBackendKind::Razer,
                vendor_id: d.vendor_id,
                product_id: d.product_id,
                serial_number: d.serial_number.clone(),
            });
        }
        for d in &self.known_crazylight {
            out.push(MouseIdentity {
                backend: MouseBackendKind::Pulsar,
                vendor_id: d.vendor_id,
                product_id: d.product_id,
                serial_number: d.serial_number.clone(),
            });
        }
        for d in &self.logitech_receivers {
            out.push(MouseIdentity {
                backend: MouseBackendKind::Logitech,
                vendor_id: d.vendor_id,
                product_id: d.product_id,
                serial_number: d.serial_number.clone(),
            });
        }
        out
    }

    /// Stable connection token built purely from enumerated VID/PID pairs (sorted JSON array),
    /// matching `runtime.js` without opening any native device handles.
    pub fn connection_token(&self, selected: &MouseIdentity) -> Option<String> {
        let devices = match selected.backend {
            MouseBackendKind::Razer => &self.supported_razer,
            MouseBackendKind::Pulsar => &self.known_crazylight,
            MouseBackendKind::Logitech => &self.logitech_receivers,
        };
        let mut matching: Vec<[u16; 2]> = devices
            .iter()
            .filter(|d| d.vendor_id == selected.vendor_id && d.product_id == selected.product_id)
            .map(|d| [d.vendor_id, d.product_id])
            .collect();
        if matching.is_empty() {
            return None;
        }
        matching.sort();
        serde_json::to_string(&matching).ok()
    }
}
