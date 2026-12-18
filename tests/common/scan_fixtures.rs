//! Scan targets and HID++ reports shared by the mouse-scan test crates.
//!
//! Not every test crate uses every helper, so unused ones are allowed.
#![allow(dead_code)]

use razerautopollingrate::hardware::scan::wire::{CancelFlag, GuardedIo};
use razerautopollingrate::hardware::scan::{ScanCollection, ScanConnection, ScanTarget};

use super::scripted_hid::ScriptedHid;

pub const GUID_A: &str = "{4d1e55b2-f16f-11cf-88cb-001111000030}";

pub fn collection(
    path: &str,
    interface: Option<u8>,
    collection: Option<u8>,
    usage_page: u16,
    usage: u16,
) -> ScanCollection {
    ScanCollection {
        path: path.to_string(),
        interface,
        collection,
        usage_page,
        usage,
        input_len: 8,
        output_len: 0,
        feature_len: 0,
        input_ids: Vec::new(),
        output_ids: Vec::new(),
        feature_ids: Vec::new(),
        read_error: None,
    }
}

pub fn target(vid: u16, pid: u16, serial: &str, collections: Vec<ScanCollection>) -> ScanTarget {
    ScanTarget {
        vendor_id: vid,
        product_id: pid,
        product_name: Some("Test Mouse".to_string()),
        manufacturer: Some("Test Maker".to_string()),
        firmware_version: Some(0x0102),
        connection: ScanConnection::Unknown,
        collections,
        serial_number: Some(serial.to_string()),
        duplicate: false,
    }
}

pub fn mouse_path(vid: u16, pid: u16, mi: u8, instance: &str) -> String {
    format!("\\\\?\\HID#VID_{vid:04X}&PID_{pid:04X}&MI_{mi:02X}#{instance}#{GUID_A}")
}

/// A mouse with a standard mouse collection (index 0) and a vendor-specific one (index 1) that
/// declares every report ID the allowlist uses.
pub fn wire_target(vid: u16, pid: u16) -> ScanTarget {
    let mut mouse = collection(&mouse_path(vid, pid, 0, "7&1"), Some(0), None, 0x01, 0x02);
    mouse.feature_len = 91;
    let mut vendor = vendor_collection(vid, pid, 1);
    vendor.output_len = 100;
    vendor.feature_len = 100;
    vendor.output_ids = vec![0x00, 0x03, 0x08, 0x10, 0x11];
    vendor.feature_ids = vec![0x00, 0x04, 0x05];
    target(vid, pid, "S1", vec![mouse, vendor])
}

pub fn vendor_collection(vid: u16, pid: u16, mi: u8) -> ScanCollection {
    let mut c = collection(&mouse_path(vid, pid, mi, "7&1"), Some(mi), None, 0xFF00, 1);
    c.input_len = 64;
    c
}

pub fn guarded<'a>(hid: &'a ScriptedHid, target: &'a ScanTarget) -> GuardedIo<'a> {
    GuardedIo::new(hid, target, CancelFlag::default())
}

pub fn fake(target: &ScanTarget) -> ScriptedHid {
    ScriptedHid::new(vec![target.clone()])
}

pub fn padded(command: &[u8], len: usize) -> Vec<u8> {
    let mut request = command.to_vec();
    request.resize(len, 0);
    request
}

/// A 20-byte HID++ long report. Software ID 0x0B in `function` stands for the one the request
/// used: the fake device and `scripted_form` translate it.
pub fn hidpp(device: u8, feature_index: u8, function: u8, payload: &[u8]) -> Vec<u8> {
    let mut report = vec![0x11, device, feature_index, function];
    report.extend(payload);
    padded(&report, 20)
}

/// A sent HID++ request as scripts write it, with its software ID replaced by 0x0B.
pub fn scripted_form(request: &[u8]) -> Vec<u8> {
    assert_ne!(request[3] & 0x0F, 0, "software ID 0 marks notifications");
    let mut request = request.to_vec();
    request[3] = (request[3] & 0xF0) | 0x0B;
    request
}

/// Scripts the root feature's answer to "which index has this feature?".
pub fn on_lookup(hid: &ScriptedHid, device: u8, feature: u16, replies: Vec<Vec<u8>>) {
    let [hi, lo] = feature.to_be_bytes();
    hid.on_output(&[0x11, device, 0x00, 0x0B, hi, lo], replies);
}
