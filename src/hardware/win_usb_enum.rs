use nusb::MaybeFuture;
use std::collections::HashSet;

use thiserror::Error;

use crate::hardware::raw_input::parse_vid_pid_from_device_path;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UsbDeviceSummary {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
}

#[derive(Debug, Error)]
pub enum UsbEnumError {
    #[error("{0}")]
    Message(String),
}

/// Descriptor-only USB/HID device presence enumeration.
/// Uses Win32 SetupAPI device interface paths (`GUID_DEVINTERFACE_USB_DEVICE` + `HidD_GetHidGuid`)
/// so it NEVER opens device handles or queries fallible descriptors on sleeping/HID-bound mice.
#[cfg(windows)]
pub fn list_usb_devices_native() -> Result<Vec<UsbDeviceSummary>, UsbEnumError> {
    use windows::core::GUID;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
    use windows::Win32::Devices::Usb::GUID_DEVINTERFACE_USB_DEVICE;

    let mut seen: HashSet<(u16, u16)> = HashSet::new();
    let mut results: Vec<UsbDeviceSummary> = Vec::new();

    let guids: [GUID; 2] = [GUID_DEVINTERFACE_USB_DEVICE, unsafe { HidD_GetHidGuid() }];

    for guid in guids {
        let Ok(dev_info) = (unsafe {
            SetupDiGetClassDevsW(
                Some(&guid),
                None,
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        }) else {
            continue;
        };

        let mut index = 0u32;
        loop {
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if unsafe { SetupDiEnumDeviceInterfaces(dev_info, None, &guid, index, &mut iface_data) }
                .is_err()
            {
                break;
            }
            index += 1;

            let mut required_size = 0u32;
            let _ = unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    None,
                    0,
                    Some(&mut required_size),
                    None,
                )
            };
            if required_size < std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
                continue;
            }
            let words = (required_size as usize).div_ceil(std::mem::size_of::<u32>());
            let mut buffer = vec![0u32; words];
            let detail_ptr = buffer.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            unsafe {
                (*detail_ptr).cbSize =
                    std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            }
            if unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    Some(detail_ptr),
                    required_size,
                    None,
                    None,
                )
            }
            .is_err()
            {
                continue;
            }

            let path_offset = std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
            let byte_len = required_size as usize;
            let wide_slice = unsafe {
                let ptr = (buffer.as_ptr() as *const u8).add(path_offset) as *const u16;
                let max_chars = byte_len.saturating_sub(path_offset) / 2;
                let slice = std::slice::from_raw_parts(ptr, max_chars);
                let nul = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                &slice[..nul]
            };
            let device_path = String::from_utf16_lossy(wide_slice);
            if let Some((vid, pid)) = parse_vid_pid_from_device_path(&device_path) {
                if seen.insert((vid, pid)) {
                    results.push(UsbDeviceSummary {
                        vendor_id: vid,
                        product_id: pid,
                        serial_number: None,
                    });
                }
            }
        }

        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(dev_info);
        }
    }

    // Also incorporate pure-Rust `nusb::list_devices` descriptor-only entries (never opens devices)
    // so WinUSB-only devices that don't expose HID or standard USB interface GUIDs are still seen.
    if let Ok(iter) = nusb::list_devices().wait() {
        for dev in iter {
            let vid = dev.vendor_id();
            let pid = dev.product_id();
            if seen.insert((vid, pid)) {
                results.push(UsbDeviceSummary {
                    vendor_id: vid,
                    product_id: pid,
                    serial_number: None,
                });
            }
        }
    }

    Ok(results)
}

#[cfg(not(windows))]
pub fn list_usb_devices_native() -> Result<Vec<UsbDeviceSummary>, UsbEnumError> {
    let mut seen: HashSet<(u16, u16)> = HashSet::new();
    let mut results = Vec::new();
    let iter = nusb::list_devices()
        .wait()
        .map_err(|e| UsbEnumError::Message(e.to_string()))?;
    for dev in iter {
        let vid = dev.vendor_id();
        let pid = dev.product_id();
        if seen.insert((vid, pid)) {
            results.push(UsbDeviceSummary {
                vendor_id: vid,
                product_id: pid,
                serial_number: None,
            });
        }
    }
    Ok(results)
}
