//! Lists devices that have a mouse interface and describes their HID collections.

use crate::hardware::win_hid::{HidCaps, HidDeviceInfo, HidError, HidPlatform};

use super::{ScanCollection, ScanConnection, ScanTarget};

const USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
const USAGE_MOUSE: u16 = 0x02;

type CollectionKey = (Option<u8>, Option<u8>, u16, u16);

/// Lists every connected device that has a generic-desktop mouse collection, with all of its
/// collections. Two devices with one VID:PID collapse into one target flagged `duplicate`.
pub fn list_scan_targets(hid: &dyn HidPlatform) -> Result<Vec<ScanTarget>, HidError> {
    let infos = hid.enumerate(0, 0)?;

    let mut groups: Vec<((u16, u16), Vec<HidDeviceInfo>)> = Vec::new();
    for info in infos {
        let ids = (info.vendor_id, info.product_id);
        match groups.iter_mut().find(|(g, _)| *g == ids) {
            Some((_, members)) => members.push(info),
            None => groups.push((ids, vec![info])),
        }
    }

    let mut targets = Vec::new();
    for ((vendor_id, product_id), members) in groups {
        if !members
            .iter()
            .any(|i| i.usage_page == USAGE_PAGE_GENERIC_DESKTOP && i.usage == USAGE_MOUSE)
        {
            continue;
        }
        targets.push(build_target(hid, vendor_id, product_id, members));
    }
    Ok(targets)
}

fn build_target(
    hid: &dyn HidPlatform,
    vendor_id: u16,
    product_id: u16,
    members: Vec<HidDeviceInfo>,
) -> ScanTarget {
    let mut collections: Vec<ScanCollection> = Vec::new();
    let mut keys: Vec<CollectionKey> = Vec::new();
    let mut duplicate = false;
    let mut manufacturer = None;
    let mut firmware_version = None;
    let mut product_name = None;
    let mut serial_number = None;
    let mut bluetooth = false;
    let mut usb = false;

    for info in &members {
        let key = (
            info.interface_number(),
            parse_collection(&info.path),
            info.usage_page,
            info.usage,
        );
        if keys.contains(&key) {
            duplicate = true;
            continue;
        }
        keys.push(key);

        // A collection that cannot be read is still listed. Only the Win32 code of the first
        // failure is kept (0 when it has none): the error text contains the device path.
        let mut read_error = None;
        let caps = hid.inspect_caps(&info.path).unwrap_or_else(|e| {
            read_error = Some(error_code(&e));
            HidCaps::default()
        });
        let details = hid.describe(&info.path).unwrap_or_else(|e| {
            read_error = read_error.or(Some(error_code(&e)));
            Default::default()
        });
        manufacturer = manufacturer.or(details.manufacturer);
        firmware_version = firmware_version.or(details.version);
        product_name = product_name.or_else(|| info.product_name.clone());
        serial_number = serial_number.or_else(|| info.serial_number.clone());
        match connection_of(&info.path) {
            ScanConnection::Bluetooth => bluetooth = true,
            ScanConnection::Usb => usb = true,
            ScanConnection::Unknown => {}
        }

        collections.push(ScanCollection {
            path: info.path.clone(),
            interface: key.0,
            collection: key.1,
            usage_page: info.usage_page,
            usage: info.usage,
            input_len: caps.input_report_byte_length,
            output_len: caps.output_report_byte_length,
            feature_len: caps.feature_report_byte_length,
            input_ids: details.input_ids,
            output_ids: details.output_ids,
            feature_ids: details.feature_ids,
            read_error,
        });
    }

    let connection = if bluetooth {
        ScanConnection::Bluetooth
    } else if usb {
        ScanConnection::Usb
    } else {
        ScanConnection::Unknown
    };
    ScanTarget {
        vendor_id,
        product_id,
        product_name,
        manufacturer,
        firmware_version,
        connection,
        collections,
        serial_number,
        duplicate,
    }
}

fn error_code(error: &HidError) -> u32 {
    match error {
        HidError::Win32 { code, .. } => *code,
        _ => 0,
    }
}

/// `&Col0A` (two hex digits) in a Windows HID path, as a number.
fn parse_collection(path: &str) -> Option<u8> {
    let lower = path.to_ascii_lowercase();
    let idx = lower.find("&col")?;
    let digits = lower.get(idx + 4..idx + 6)?;
    let boundary_ok = lower
        .as_bytes()
        .get(idx + 6)
        .map(|&b| matches!(b, b'&' | b'#' | b'\\'))
        .unwrap_or(true);
    if boundary_ok {
        u8::from_str_radix(digits, 16).ok()
    } else {
        None
    }
}

fn connection_of(path: &str) -> ScanConnection {
    let lower = path.to_ascii_lowercase();
    if lower.contains("{00001812-") || lower.contains("{00001124-") {
        ScanConnection::Bluetooth
    } else if lower.contains("#vid_") {
        ScanConnection::Usb
    } else {
        ScanConnection::Unknown
    }
}

/// True when two paths name the same device interface. Raw Input and SetupAPI report the same
/// path in different case and with different interface-class GUIDs, so the case and the
/// trailing `#{guid}` are ignored.
pub fn same_device_path(a: &str, b: &str) -> bool {
    fn normalize(path: &str) -> String {
        let lower = path.to_ascii_lowercase();
        match lower.rfind("#{") {
            Some(idx) if lower.ends_with('}') => lower[..idx].to_string(),
            _ => lower,
        }
    }
    normalize(a) == normalize(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_number_is_read_from_the_path() {
        assert_eq!(
            parse_collection("\\\\?\\HID#VID_1&PID_2&MI_01&Col02#7&1#{g}"),
            Some(2)
        );
        assert_eq!(
            parse_collection("\\\\?\\HID#VID_1&PID_2&MI_01#7&1#{g}"),
            None
        );
        assert_eq!(parse_collection("\\\\?\\HID#VID_1&PID_2&Col1x#7"), None);
    }
}
