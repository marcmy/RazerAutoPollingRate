//! User-started scan that describes an unsupported mouse.
//!
//! These types hold device paths and serial numbers, which must never reach a report. They
//! deliberately do not derive `Serialize`.

pub mod layout;
pub mod logitech;
pub mod pulsar;
pub mod razer;
pub mod vendor_tables;
pub mod wire;

use wire::ScanIoError;

/// At most this many distinct replies are kept per step, and this many bytes of each.
const MAX_REPLIES: usize = 256;
const MAX_REPLY_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanConnection {
    Usb,
    Bluetooth,
    Unknown,
}

/// One top-level HID collection of the mouse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanCollection {
    /// Never serialized.
    pub path: String,
    pub interface: Option<u8>,
    pub collection: Option<u8>,
    pub usage_page: u16,
    pub usage: u16,
    pub input_len: u16,
    pub output_len: u16,
    pub feature_len: u16,
    pub input_ids: Vec<u8>,
    pub output_ids: Vec<u8>,
    pub feature_ids: Vec<u8>,
    /// `None` when the lengths and report IDs were read. Otherwise the Win32 code of the first
    /// failed read (0 when it had none), and the lengths and IDs above are not facts. Only the
    /// code is kept: error text contains the device path.
    pub read_error: Option<u32>,
}

impl ScanCollection {
    /// Vendor-specific means usage page `0xFF00` or above.
    pub fn is_vendor_specific(&self) -> bool {
        self.usage_page >= 0xFF00
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanTarget {
    pub vendor_id: u16,
    pub product_id: u16,
    pub product_name: Option<String>,
    pub manufacturer: Option<String>,
    pub firmware_version: Option<u16>,
    pub connection: ScanConnection,
    pub collections: Vec<ScanCollection>,
    /// Redaction only, never serialized.
    pub serial_number: Option<String>,
    /// Two mice with the same VID:PID are connected.
    pub duplicate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    RazerHyperPolling,
    RazerClassic,
    LogitechHidpp,
    Asus,
    PulsarNordic,
    SinoWealth,
    Roccat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// A reply that passed every check and holds a polling rate.
    Rate {
        hz: u32,
    },
    /// A reply that makes sense but holds no rate.
    Answered {
        note: String,
    },
    /// A reply that failed its checks, or holds a value that means nothing.
    Unexpected,
    NotSupported,
    NoReply,
    Failed {
        error: String,
    },
}

impl ProbeOutcome {
    /// What a failed read means for one probe. Only a cancelled scan and an unplugged mouse end
    /// the whole scan, so they stay errors.
    pub(crate) fn from_error(error: ScanIoError) -> Result<Self, ScanIoError> {
        match error {
            ScanIoError::Cancelled | ScanIoError::Unplugged => Err(error),
            ScanIoError::NoReply => Ok(Self::NoReply),
            other => Ok(Self::Failed {
                error: other.to_string(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidppSummary {
    pub device_index: u8,
    pub name: Option<String>,
    pub features: Vec<u16>,
    /// `features` holds every feature the device said it has.
    pub features_complete: bool,
}

/// What one protocol said on one collection. `replies` are raw and must be redacted before they
/// are reported or logged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub protocol: Protocol,
    pub interface: Option<u8>,
    pub collection: Option<u8>,
    pub outcome: ProbeOutcome,
    pub replies: Vec<Vec<u8>>,
    pub tested_on_hardware: bool,
    /// The app can already drive this protocol.
    pub app_has_code: bool,
    pub hidpp: Option<HidppSummary>,
}

/// Keeps `report` unless an equal one is already kept or the step has enough replies.
pub(crate) fn remember_reply(replies: &mut Vec<Vec<u8>>, report: &[u8]) {
    let report = &report[..report.len().min(MAX_REPLY_BYTES)];
    if replies.len() < MAX_REPLIES && !replies.iter().any(|kept| kept == report) {
        replies.push(report.to_vec());
    }
}
