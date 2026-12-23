use serde::{Deserialize, Serialize};

pub const RAZER_VENDOR_ID: u16 = 0x1532;
pub const LOGITECH_VENDOR_ID: u16 = 0x046D;
/// The receiver of the PRO X3 SUPERSTRIKE. Other Logitech mice can come with the same one, so this
/// ID alone does not say that the mouse is supported.
pub const LOGITECH_SUPERSTRIKE_RECEIVER_PID: u16 = 0xC54F;
pub const LOGITECH_SUPERSTRIKE_NAME: &str = "Logitech PRO X3 SUPERSTRIKE";
pub const LOGITECH_RECEIVER_NAME: &str = "Logitech wireless receiver";
pub const CRAZYLIGHT_VENDOR_ID: u16 = 0x3710;
pub const CRAZYLIGHT_WIRELESS_PID: u16 = 0x5406;
pub const CRAZYLIGHT_WIRED_1K_PID: u16 = 0x3414;
pub const CRAZYLIGHT_WIRED_8K_PID: u16 = 0x3524;
pub const CRAZYLIGHT_INTERFACE: u8 = 0x01;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RazerModel {
    HyperPollingDongle = 1,
    ViperSE = 2,
    DockPro = 3,
    ViperV3Pro = 4,
    ViperV4Pro = 5,
    DeathAdderV4Pro = 6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RazerDeviceSpec {
    pub product_id: u16,
    pub model: RazerModel,
    pub name: &'static str,
    pub is_8k_compatible: bool,
    pub interface_index: u8,
}

pub const RAZER_DONGLES: &[RazerDeviceSpec] = &[
    RazerDeviceSpec {
        product_id: 0x009F,
        model: RazerModel::ViperSE,
        name: "Razer Viper Mini Signature Edition",
        is_8k_compatible: true,
        interface_index: 0x00,
    },
    RazerDeviceSpec {
        product_id: 0x00B3,
        model: RazerModel::HyperPollingDongle,
        name: "Razer HyperPolling Wireless Dongle",
        is_8k_compatible: true,
        interface_index: 0x00,
    },
    RazerDeviceSpec {
        product_id: 0x00C3,
        model: RazerModel::HyperPollingDongle,
        name: "Razer HyperPolling Wireless Dongle",
        is_8k_compatible: true,
        interface_index: 0x00,
    },
    RazerDeviceSpec {
        product_id: 0x00A4,
        model: RazerModel::DockPro,
        name: "Razer Mouse Dock Pro",
        is_8k_compatible: true,
        interface_index: 0x00,
    },
    RazerDeviceSpec {
        product_id: 0x00C1,
        model: RazerModel::ViperV3Pro,
        name: "Razer Viper V3 Pro",
        is_8k_compatible: true,
        interface_index: 0x00,
    },
    RazerDeviceSpec {
        product_id: 0x00E5,
        model: RazerModel::ViperV4Pro,
        name: "Razer Viper V4 Pro",
        is_8k_compatible: true,
        interface_index: 0x03,
    },
    RazerDeviceSpec {
        product_id: 0x00E6,
        model: RazerModel::ViperV4Pro,
        name: "Razer Viper V4 Pro",
        is_8k_compatible: true,
        interface_index: 0x03,
    },
    RazerDeviceSpec {
        product_id: 0x00BE,
        model: RazerModel::DeathAdderV4Pro,
        name: "Razer DeathAdder V4 Pro",
        is_8k_compatible: true,
        interface_index: 0x00,
    },
    RazerDeviceSpec {
        product_id: 0x00BF,
        model: RazerModel::DeathAdderV4Pro,
        name: "Razer DeathAdder V4 Pro",
        is_8k_compatible: true,
        interface_index: 0x00,
    },
];

pub fn razer_device_spec(product_id: u16) -> Option<RazerDeviceSpec> {
    RAZER_DONGLES
        .iter()
        .copied()
        .find(|d| d.product_id == product_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionKind {
    Wired,
    Wireless,
}

impl ConnectionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Wired => "wired",
            Self::Wireless => "wireless",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PulsarDeviceSpec {
    pub product_id: u16,
    pub connection: ConnectionKind,
    pub name: &'static str,
    pub max_rate: u32,
    pub supports_writes: bool,
    pub supports_turbo: bool,
    pub supports_battery: bool,
}

pub const PULSAR_KNOWN_DEVICES: &[PulsarDeviceSpec] = &[
    PulsarDeviceSpec {
        product_id: CRAZYLIGHT_WIRELESS_PID,
        connection: ConnectionKind::Wireless,
        name: "Pulsar X2 CrazyLight (8K Dongle Gen.2)",
        max_rate: 8000,
        supports_writes: true,
        supports_turbo: true,
        supports_battery: true,
    },
    PulsarDeviceSpec {
        product_id: CRAZYLIGHT_WIRED_1K_PID,
        connection: ConnectionKind::Wired,
        name: "Pulsar X2 CrazyLight",
        max_rate: 1000,
        supports_writes: false,
        supports_turbo: false,
        supports_battery: true,
    },
    PulsarDeviceSpec {
        product_id: CRAZYLIGHT_WIRED_8K_PID,
        connection: ConnectionKind::Wired,
        name: "Pulsar X2 CrazyLight",
        max_rate: 8000,
        supports_writes: false,
        supports_turbo: false,
        supports_battery: true,
    },
];

pub fn pulsar_device_spec(product_id: u16) -> Option<PulsarDeviceSpec> {
    PULSAR_KNOWN_DEVICES
        .iter()
        .copied()
        .find(|d| d.product_id == product_id)
}

pub fn is_known_crazylight(vendor_id: u16, product_id: u16) -> bool {
    vendor_id == CRAZYLIGHT_VENDOR_ID && pulsar_device_spec(product_id).is_some()
}

pub fn is_wired_crazylight(vendor_id: u16, product_id: u16) -> bool {
    vendor_id == CRAZYLIGHT_VENDOR_ID
        && matches!(
            product_id,
            CRAZYLIGHT_WIRED_1K_PID | CRAZYLIGHT_WIRED_8K_PID
        )
}

pub fn is_wireless_crazylight(vendor_id: u16, product_id: u16) -> bool {
    vendor_id == CRAZYLIGHT_VENDOR_ID && product_id == CRAZYLIGHT_WIRELESS_PID
}

pub fn is_logitech_receiver(vendor_id: u16, product_id: u16) -> bool {
    vendor_id == LOGITECH_VENDOR_ID && product_id == LOGITECH_SUPERSTRIKE_RECEIVER_PID
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseBackendKind {
    Razer,
    Pulsar,
    Logitech,
}

impl MouseBackendKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Razer => "razer",
            Self::Pulsar => "pulsar",
            Self::Logitech => "logitech",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MouseIdentity {
    pub backend: MouseBackendKind,
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
}

impl MouseIdentity {
    pub fn key(&self) -> String {
        format!(
            "{}:{:04x}:{:04x}:{}",
            self.backend.as_str(),
            self.vendor_id,
            self.product_id,
            self.serial_number.as_deref().unwrap_or("")
        )
    }

    pub fn same_known_mouse(&self, other: &Self) -> bool {
        if self.backend != other.backend
            || self.vendor_id != other.vendor_id
            || self.product_id != other.product_id
        {
            return false;
        }
        match (&self.serial_number, &other.serial_number) {
            (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => a == b,
            _ => true,
        }
    }
}

pub fn classify_known_mouse(
    vendor_id: u16,
    product_id: u16,
    serial_number: Option<String>,
) -> Option<MouseIdentity> {
    if vendor_id == RAZER_VENDOR_ID && razer_device_spec(product_id).is_some() {
        return Some(MouseIdentity {
            backend: MouseBackendKind::Razer,
            vendor_id,
            product_id,
            serial_number,
        });
    }
    if is_known_crazylight(vendor_id, product_id) {
        return Some(MouseIdentity {
            backend: MouseBackendKind::Pulsar,
            vendor_id,
            product_id,
            serial_number,
        });
    }
    if is_logitech_receiver(vendor_id, product_id) {
        return Some(MouseIdentity {
            backend: MouseBackendKind::Logitech,
            vendor_id,
            product_id,
            serial_number,
        });
    }
    None
}

pub fn known_mouse_display_name(identity: &MouseIdentity) -> Option<&'static str> {
    match identity.backend {
        MouseBackendKind::Razer => razer_device_spec(identity.product_id).map(|s| s.name),
        MouseBackendKind::Pulsar => pulsar_device_spec(identity.product_id).map(|s| s.name),
        // Only the mouse itself can say which one it is.
        MouseBackendKind::Logitech => Some(LOGITECH_RECEIVER_NAME),
    }
}

pub fn known_mouse_connection(identity: &MouseIdentity) -> Option<ConnectionKind> {
    match identity.backend {
        MouseBackendKind::Razer => None,
        MouseBackendKind::Pulsar => pulsar_device_spec(identity.product_id).map(|s| s.connection),
        MouseBackendKind::Logitech => Some(ConnectionKind::Wireless),
    }
}
