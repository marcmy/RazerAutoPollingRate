//! User-started scan that describes an unsupported mouse.
//!
//! These types hold device paths and serial numbers, which must never reach a report. They
//! deliberately do not derive `Serialize`.

pub mod layout;
pub mod wire;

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
