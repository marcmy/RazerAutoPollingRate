use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use thiserror::Error;

pub const OUTPUT_HANDLE_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HidCaps {
    pub usage_page: u16,
    pub usage: u16,
    pub input_report_byte_length: u16,
    pub output_report_byte_length: u16,
    pub feature_report_byte_length: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub path: String,
    pub interface: Option<i32>,
    pub usage_page: u16,
    pub usage: u16,
    pub serial_number: Option<String>,
    pub product_name: Option<String>,
}

impl HidDeviceInfo {
    /// Parses USB interface number from `interface` field or Windows HID path `&mi_XX`.
    pub fn interface_number(&self) -> Option<u8> {
        if let Some(iface) = self.interface {
            if iface >= 0 {
                return u8::try_from(iface).ok();
            }
        }
        parse_mi_interface(&self.path)
    }
}

pub fn parse_mi_interface(path: &str) -> Option<u8> {
    let lower = path.to_ascii_lowercase();
    let idx = lower.find("&mi_")?;
    let hex = lower.get(idx + 4..idx + 6)?;
    let boundary_ok = lower
        .as_bytes()
        .get(idx + 6)
        .map(|&b| matches!(b, b'&' | b'#' | b'\\'))
        .unwrap_or(true);
    if boundary_ok {
        u8::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

#[derive(Debug, Error)]
pub enum HidError {
    #[error("{0}")]
    Message(String),
    #[error("HID read timed out after {0} ms")]
    Timeout(u32),
    /// A Win32 failure that kept its error code. Displays as `context` alone, so diagnostics
    /// read exactly as the equivalent `Message` did.
    #[error("{context}")]
    Win32 { context: String, code: u32 },
}

/// Report IDs and strings read from a HID collection's preparsed data. `0` in an ID list means
/// the collection uses unnumbered reports; an empty list means no report of that kind exists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HidCollectionDetails {
    pub input_ids: Vec<u8>,
    pub output_ids: Vec<u8>,
    pub feature_ids: Vec<u8>,
    pub manufacturer: Option<String>,
    pub version: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureAccessMode {
    ReadWrite,
    QueryOnly,
}

impl FeatureAccessMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadWrite => "read-write",
            Self::QueryOnly => "query-only",
        }
    }
}

#[derive(Debug)]
pub struct HidOpenFailure {
    pub retry_query_only: bool,
    pub error: HidError,
}

/// Mirrors `hidapi`/`node-hid` on Windows: attempts Read/Write access first, and falls back
/// to `dwDesiredAccess = 0` (`QueryOnly`) when Windows rejects RW access on OS-exclusive
/// system mouse/keyboard HID collections (e.g. Razer `MI_00` on DeathAdder V4 Pro `00BE`/`00BF`).
/// `HidD_SetFeature` and `HidD_GetFeature` (`FILE_ANY_ACCESS` IOCTLs) succeed on `QueryOnly` handles.
pub fn open_feature_handle_with_fallback<H, F>(
    mut open_with_mode: F,
) -> Result<(H, FeatureAccessMode), HidError>
where
    F: FnMut(FeatureAccessMode) -> Result<H, HidOpenFailure>,
{
    match open_with_mode(FeatureAccessMode::ReadWrite) {
        Ok(handle) => Ok((handle, FeatureAccessMode::ReadWrite)),
        Err(rw_err) if rw_err.retry_query_only => open_with_mode(FeatureAccessMode::QueryOnly)
            .map(|handle| (handle, FeatureAccessMode::QueryOnly))
            .map_err(|q_err| {
                let context = format!(
                    "{} (query-only fallback also failed: {})",
                    rw_err.error, q_err.error
                );
                match q_err.error {
                    HidError::Win32 { code, .. } => HidError::Win32 { context, code },
                    _ => HidError::Message(context),
                }
            }),
        Err(rw_err) => Err(rw_err.error),
    }
}

pub trait HidInputHandle: Send {
    fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: u32) -> Result<usize, HidError>;
    fn close(&mut self);
}

pub trait HidFeatureHandle: Send {
    fn send_feature_report(&mut self, data: &[u8]) -> Result<usize, HidError>;
    fn get_feature_report(&mut self, report_id: u8, len: usize) -> Result<Vec<u8>, HidError>;
    fn close(&mut self);
}

/// Injectable HID platform trait for native Win32 HID and deterministic unit tests.
pub trait HidPlatform: Send + Sync {
    fn enumerate(&self, vendor_id: u16, product_id: u16) -> Result<Vec<HidDeviceInfo>, HidError>;
    fn inspect_caps(&self, path: &str) -> Result<HidCaps, HidError>;
    fn open_input(&self, path: &str) -> Result<Box<dyn HidInputHandle>, HidError>;
    fn send_output_report(&self, path: &str, report: &[u8]) -> Result<(), HidError>;
    fn open_feature(&self, path: &str) -> Result<Box<dyn HidFeatureHandle>, HidError>;
    fn close_all_output_handles(&self);

    /// Reads report IDs, manufacturer and version of one collection without read/write access.
    fn describe(&self, _path: &str) -> Result<HidCollectionDetails, HidError> {
        Err(HidError::Message(
            "describe is not supported by this HID platform".to_string(),
        ))
    }

    /// Sends an output report with `WriteFile`, giving up after `timeout_ms`.
    fn write_output_report(
        &self,
        _path: &str,
        _report: &[u8],
        _timeout_ms: u32,
    ) -> Result<(), HidError> {
        Err(HidError::Message(
            "write_output_report is not supported by this HID platform".to_string(),
        ))
    }
}

// ============================================================================
// Native Windows Win32 HID Implementation (Zero PowerShell, Zero node-hid!)
// ============================================================================

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetFeature, HidD_GetHidGuid,
        HidD_GetManufacturerString, HidD_GetPreparsedData, HidD_GetProductString,
        HidD_GetSerialNumberString, HidD_SetFeature, HidD_SetOutputReport, HidP_Feature,
        HidP_GetButtonCaps, HidP_GetCaps, HidP_GetValueCaps, HidP_Input, HidP_Output,
        HIDD_ATTRIBUTES, HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_REPORT_TYPE, HIDP_STATUS_SUCCESS,
        HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA,
    };
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_IO_PENDING, ERROR_SHARING_VIOLATION,
        HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_OVERLAPPED,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    /// Win32 error code carried by a `windows` error (HRESULT_FROM_WIN32 values are unwrapped).
    fn win32_code(e: &windows::core::Error) -> u32 {
        let hr = e.code().0 as u32;
        if hr >> 16 == 0x8007 {
            hr & 0xFFFF
        } else {
            hr
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn open_hid_handle_classified(
        path: &str,
        access: u32,
        overlapped: bool,
    ) -> Result<HANDLE, HidOpenFailure> {
        let wide = to_wide(path);
        let flags = if overlapped {
            FILE_FLAG_OVERLAPPED
        } else {
            FILE_FLAGS_AND_ATTRIBUTES(0)
        };
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )
        }
        .map_err(|e| {
            let code = e.code();
            let retry_query_only = code == ERROR_ACCESS_DENIED.to_hresult()
                || code == ERROR_SHARING_VIOLATION.to_hresult();
            HidOpenFailure {
                retry_query_only,
                error: HidError::Win32 {
                    context: format!("CreateFileW({path}) failed: {e}"),
                    code: win32_code(&e),
                },
            }
        })?;
        if handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
            return Err(HidOpenFailure {
                retry_query_only: false,
                error: HidError::Message(format!("CreateFileW({path}) returned invalid handle")),
            });
        }
        Ok(handle)
    }

    fn open_hid_handle(path: &str, access: u32, overlapped: bool) -> Result<HANDLE, HidError> {
        open_hid_handle_classified(path, access, overlapped).map_err(|f| f.error)
    }

    pub fn inspect_caps_from_handle(handle: HANDLE, path: &str) -> Result<HidCaps, HidError> {
        unsafe {
            let mut preparsed = PHIDP_PREPARSED_DATA::default();
            if HidD_GetPreparsedData(handle, &mut preparsed) == 0 {
                let code = GetLastError().0;
                return Err(HidError::Win32 {
                    context: format!("HidD_GetPreparsedData({path}) failed (Win32Error={code})"),
                    code,
                });
            }
            let mut caps = HIDP_CAPS::default();
            let status = HidP_GetCaps(preparsed, &mut caps);
            let _ = HidD_FreePreparsedData(preparsed);
            if status != HIDP_STATUS_SUCCESS {
                return Err(HidError::Message(format!(
                    "HidP_GetCaps({path}) failed (NTSTATUS=0x{:08x})",
                    status.0
                )));
            }
            Ok(HidCaps {
                usage_page: caps.UsagePage,
                usage: caps.Usage,
                input_report_byte_length: caps.InputReportByteLength,
                output_report_byte_length: caps.OutputReportByteLength,
                feature_report_byte_length: caps.FeatureReportByteLength,
            })
        }
    }

    pub fn inspect_caps_win32(path: &str) -> Result<HidCaps, HidError> {
        // desiredAccess = 0 is critical so OS-exclusive mouse/keyboard collections succeed.
        let handle = open_hid_handle(path, 0, false)?;
        let res = inspect_caps_from_handle(handle, path);
        unsafe {
            let _ = CloseHandle(handle);
        }
        res
    }

    fn read_hid_string(
        handle: HANDLE,
        getter: unsafe fn(HANDLE, *mut std::ffi::c_void, u32) -> u8,
    ) -> Option<String> {
        let mut buf = [0u16; 256];
        let ok = unsafe { getter(handle, buf.as_mut_ptr() as *mut _, (buf.len() * 2) as u32) };
        if ok == 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    pub fn enumerate_hid_win32(
        vendor_id: u16,
        product_id: u16,
    ) -> Result<Vec<HidDeviceInfo>, HidError> {
        let hid_guid: GUID = unsafe { HidD_GetHidGuid() };
        let dev_info = unsafe {
            SetupDiGetClassDevsW(
                Some(&hid_guid),
                None,
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        }
        .map_err(|e| HidError::Message(format!("SetupDiGetClassDevsW(HID) failed: {e}")))?;

        let mut results = Vec::new();
        let mut index = 0u32;
        loop {
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            let ok = unsafe {
                SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, index, &mut iface_data)
            };
            if ok.is_err() {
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

            // Open with desiredAccess = 0 to query attributes/strings/caps without disturbing mice.
            let Ok(handle) = open_hid_handle(&device_path, 0, false) else {
                continue;
            };
            let mut attrs = HIDD_ATTRIBUTES {
                Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            let got_attrs = unsafe { HidD_GetAttributes(handle, &mut attrs) };
            if got_attrs != 0 {
                let vid_match = vendor_id == 0 || attrs.VendorID == vendor_id;
                let pid_match = product_id == 0 || attrs.ProductID == product_id;
                if vid_match && pid_match {
                    let caps = inspect_caps_from_handle(handle, &device_path).unwrap_or_default();
                    let serial_number = read_hid_string(handle, HidD_GetSerialNumberString);
                    let product_name = read_hid_string(handle, HidD_GetProductString);
                    let iface = parse_mi_interface(&device_path).map(i32::from);
                    results.push(HidDeviceInfo {
                        vendor_id: attrs.VendorID,
                        product_id: attrs.ProductID,
                        path: device_path,
                        interface: iface,
                        usage_page: caps.usage_page,
                        usage: caps.usage,
                        serial_number,
                        product_name,
                    });
                }
            }
            unsafe {
                let _ = CloseHandle(handle);
            }
        }

        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(dev_info);
        }
        Ok(results)
    }

    /// Report IDs of one report type, from both its button and value capabilities.
    unsafe fn report_ids(
        preparsed: PHIDP_PREPARSED_DATA,
        report_type: HIDP_REPORT_TYPE,
        button_count: u16,
        value_count: u16,
        path: &str,
    ) -> Result<Vec<u8>, HidError> {
        let mut ids = Vec::new();
        if button_count > 0 {
            let mut len = button_count;
            let mut caps: Vec<HIDP_BUTTON_CAPS> =
                (0..len).map(|_| HIDP_BUTTON_CAPS::default()).collect();
            let status = HidP_GetButtonCaps(report_type, caps.as_mut_ptr(), &mut len, preparsed);
            if status != HIDP_STATUS_SUCCESS {
                return Err(HidError::Message(format!(
                    "HidP_GetButtonCaps({path}) failed (NTSTATUS=0x{:08x})",
                    status.0
                )));
            }
            ids.extend(caps[..len as usize].iter().map(|c| c.ReportID));
        }
        if value_count > 0 {
            let mut len = value_count;
            let mut caps: Vec<HIDP_VALUE_CAPS> =
                (0..len).map(|_| HIDP_VALUE_CAPS::default()).collect();
            let status = HidP_GetValueCaps(report_type, caps.as_mut_ptr(), &mut len, preparsed);
            if status != HIDP_STATUS_SUCCESS {
                return Err(HidError::Message(format!(
                    "HidP_GetValueCaps({path}) failed (NTSTATUS=0x{:08x})",
                    status.0
                )));
            }
            ids.extend(caps[..len as usize].iter().map(|c| c.ReportID));
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    fn describe_from_handle(handle: HANDLE, path: &str) -> Result<HidCollectionDetails, HidError> {
        unsafe {
            let mut preparsed = PHIDP_PREPARSED_DATA::default();
            if HidD_GetPreparsedData(handle, &mut preparsed) == 0 {
                let code = GetLastError().0;
                return Err(HidError::Win32 {
                    context: format!("HidD_GetPreparsedData({path}) failed (Win32Error={code})"),
                    code,
                });
            }
            let mut caps = HIDP_CAPS::default();
            let status = HidP_GetCaps(preparsed, &mut caps);
            let ids = if status == HIDP_STATUS_SUCCESS {
                report_ids(
                    preparsed,
                    HidP_Input,
                    caps.NumberInputButtonCaps,
                    caps.NumberInputValueCaps,
                    path,
                )
                .and_then(|input| {
                    let output = report_ids(
                        preparsed,
                        HidP_Output,
                        caps.NumberOutputButtonCaps,
                        caps.NumberOutputValueCaps,
                        path,
                    )?;
                    let feature = report_ids(
                        preparsed,
                        HidP_Feature,
                        caps.NumberFeatureButtonCaps,
                        caps.NumberFeatureValueCaps,
                        path,
                    )?;
                    Ok((input, output, feature))
                })
            } else {
                Err(HidError::Message(format!(
                    "HidP_GetCaps({path}) failed (NTSTATUS=0x{:08x})",
                    status.0
                )))
            };
            let _ = HidD_FreePreparsedData(preparsed);
            let (input_ids, output_ids, feature_ids) = ids?;

            let mut attrs = HIDD_ATTRIBUTES {
                Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            let version =
                (HidD_GetAttributes(handle, &mut attrs) != 0).then_some(attrs.VersionNumber);
            Ok(HidCollectionDetails {
                input_ids,
                output_ids,
                feature_ids,
                manufacturer: read_hid_string(handle, HidD_GetManufacturerString),
                version,
            })
        }
    }

    pub fn describe_win32(path: &str) -> Result<HidCollectionDetails, HidError> {
        // desiredAccess = 0 so OS-exclusive mouse/keyboard collections can still be described.
        let handle = open_hid_handle(path, 0, false)?;
        let res = describe_from_handle(handle, path);
        unsafe {
            let _ = CloseHandle(handle);
        }
        res
    }

    fn write_on_handle(
        handle: HANDLE,
        event: HANDLE,
        path: &str,
        report: &[u8],
        timeout_ms: u32,
    ) -> Result<(), HidError> {
        let caps = inspect_caps_from_handle(handle, path)?;
        if caps.output_report_byte_length == 0 {
            return Err(HidError::Message(format!(
                "HID device {path} has OutputReportByteLength=0"
            )));
        }
        let buf_len = report.len().max(caps.output_report_byte_length as usize);
        let mut padded = vec![0u8; buf_len];
        padded[..report.len()].copy_from_slice(report);

        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut written = 0u32;
        let res = unsafe { WriteFile(handle, Some(&padded), None, Some(&mut overlapped)) };
        if res.is_err() {
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(HidError::Win32 {
                    context: format!("HID WriteFile failed (Win32Error={})", err.0),
                    code: err.0,
                });
            }
        }
        let wait = unsafe { WaitForSingleObject(event, timeout_ms) };
        if wait != WAIT_OBJECT_0 {
            // CRITICAL: cancel and wait for the I/O to finish before `padded` is freed.
            unsafe {
                let _ = CancelIoEx(handle, Some(&overlapped));
                let _ = GetOverlappedResult(handle, &overlapped, &mut written, true);
            }
            return if wait == WAIT_TIMEOUT {
                Err(HidError::Timeout(timeout_ms))
            } else {
                Err(HidError::Message(format!(
                    "HID WaitForSingleObject failed (status=0x{:x})",
                    wait.0
                )))
            };
        }
        unsafe { GetOverlappedResult(handle, &overlapped, &mut written, false) }.map_err(|e| {
            HidError::Win32 {
                context: format!("GetOverlappedResult failed: {e}"),
                code: win32_code(&e),
            }
        })?;
        if (written as usize) < padded.len() {
            return Err(HidError::Message(format!(
                "HID WriteFile wrote {written} of {} bytes",
                padded.len()
            )));
        }
        Ok(())
    }

    /// Writes one output report with overlapped `WriteFile` on a fresh handle, so a hung device
    /// cannot block past `timeout_ms`.
    pub fn write_output_report_win32(
        path: &str,
        report: &[u8],
        timeout_ms: u32,
    ) -> Result<(), HidError> {
        let handle = open_hid_handle(path, FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0, true)?;
        let event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(event) => event,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(HidError::Message(format!("CreateEventW failed: {e}")));
            }
        };
        let res = write_on_handle(handle, event, path, report, timeout_ms);
        unsafe {
            let _ = CloseHandle(event);
            let _ = CloseHandle(handle);
        }
        res
    }

    pub struct Win32HidInputHandle {
        handle: HANDLE,
        event: HANDLE,
        closed: bool,
    }

    // Win32 HANDLEs can safely be sent across threads when access is exclusively owned.
    unsafe impl Send for Win32HidInputHandle {}

    impl Win32HidInputHandle {
        pub fn open(path: &str) -> Result<Self, HidError> {
            let handle = open_hid_handle(path, FILE_GENERIC_READ.0, true)?;
            let event = unsafe { CreateEventW(None, true, false, None) }.map_err(|e| {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                HidError::Message(format!("CreateEventW failed: {e}"))
            })?;
            Ok(Self {
                handle,
                event,
                closed: false,
            })
        }
    }

    impl HidInputHandle for Win32HidInputHandle {
        fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: u32) -> Result<usize, HidError> {
            if self.closed {
                return Err(HidError::Message("HID input handle is closed".to_string()));
            }
            unsafe {
                let _ = ResetEvent(self.event);
            }
            let mut overlapped = OVERLAPPED {
                hEvent: self.event,
                ..Default::default()
            };
            let mut bytes_read = 0u32;
            let res = unsafe { ReadFile(self.handle, Some(buf), None, Some(&mut overlapped)) };
            if res.is_ok() {
                unsafe {
                    GetOverlappedResult(self.handle, &overlapped, &mut bytes_read, false).map_err(
                        |e| HidError::Win32 {
                            context: format!("GetOverlappedResult failed: {e}"),
                            code: win32_code(&e),
                        },
                    )?;
                }
                return Ok(bytes_read as usize);
            }
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(HidError::Win32 {
                    context: format!("HID ReadFile failed (Win32Error={})", err.0),
                    code: err.0,
                });
            }
            let wait = unsafe { WaitForSingleObject(self.event, timeout_ms) };
            if wait == WAIT_OBJECT_0 {
                unsafe {
                    GetOverlappedResult(self.handle, &overlapped, &mut bytes_read, false).map_err(
                        |e| HidError::Win32 {
                            context: format!("GetOverlappedResult failed: {e}"),
                            code: win32_code(&e),
                        },
                    )?;
                }
                return Ok(bytes_read as usize);
            }
            // CRITICAL: Always cancel and wait for I/O completion before dropping stack buffer `buf`!
            unsafe {
                let _ = CancelIoEx(self.handle, Some(&overlapped));
                let _ = GetOverlappedResult(self.handle, &overlapped, &mut bytes_read, true);
            }
            if wait == WAIT_TIMEOUT {
                Err(HidError::Timeout(timeout_ms))
            } else {
                Err(HidError::Message(format!(
                    "HID WaitForSingleObject failed (status=0x{:x})",
                    wait.0
                )))
            }
        }

        fn close(&mut self) {
            if !self.closed {
                self.closed = true;
                unsafe {
                    let _ = CloseHandle(self.event);
                    let _ = CloseHandle(self.handle);
                }
            }
        }
    }

    impl Drop for Win32HidInputHandle {
        fn drop(&mut self) {
            self.close();
        }
    }

    pub struct Win32HidFeatureHandle {
        handle: HANDLE,
        access_mode: FeatureAccessMode,
        closed: bool,
    }

    unsafe impl Send for Win32HidFeatureHandle {}

    impl Win32HidFeatureHandle {
        pub fn open(path: &str) -> Result<Self, HidError> {
            let (handle, access_mode) = open_feature_handle_with_fallback(|mode| {
                let access = match mode {
                    FeatureAccessMode::ReadWrite => FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                    FeatureAccessMode::QueryOnly => 0,
                };
                open_hid_handle_classified(path, access, false)
            })?;
            Ok(Self {
                handle,
                access_mode,
                closed: false,
            })
        }
    }

    impl HidFeatureHandle for Win32HidFeatureHandle {
        fn send_feature_report(&mut self, data: &[u8]) -> Result<usize, HidError> {
            if self.closed {
                return Err(HidError::Message(
                    "HID feature handle is closed".to_string(),
                ));
            }
            let ok = unsafe {
                HidD_SetFeature(self.handle, data.as_ptr() as *const _, data.len() as u32)
            };
            if ok != 0 {
                Ok(data.len())
            } else {
                let code = unsafe { GetLastError().0 };
                Err(HidError::Win32 {
                    context: format!(
                        "HidD_SetFeature failed (Win32Error={code}, access={})",
                        self.access_mode.as_str()
                    ),
                    code,
                })
            }
        }

        fn get_feature_report(&mut self, report_id: u8, len: usize) -> Result<Vec<u8>, HidError> {
            if self.closed {
                return Err(HidError::Message(
                    "HID feature handle is closed".to_string(),
                ));
            }
            let mut buf = vec![0u8; len.max(1)];
            buf[0] = report_id;
            let ok = unsafe {
                HidD_GetFeature(self.handle, buf.as_mut_ptr() as *mut _, buf.len() as u32)
            };
            if ok != 0 {
                Ok(buf)
            } else {
                let code = unsafe { GetLastError().0 };
                Err(HidError::Win32 {
                    context: format!(
                        "HidD_GetFeature failed (Win32Error={code}, access={})",
                        self.access_mode.as_str()
                    ),
                    code,
                })
            }
        }

        fn close(&mut self) {
            if !self.closed {
                self.closed = true;
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
            }
        }
    }

    impl Drop for Win32HidFeatureHandle {
        fn drop(&mut self) {
            self.close();
        }
    }

    struct CachedOutputSession {
        handle: HANDLE,
        caps: HidCaps,
        last_used: Instant,
    }

    unsafe impl Send for CachedOutputSession {}

    impl Drop for CachedOutputSession {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    /// Persistent per-path `HidD_SetOutputReport` session pool replacing `send-hid-output-report.ps1`.
    /// Serializes writes per path, pads buffers to `OutputReportByteLength`, surfaces Win32 error +
    /// caps on failure, and closes idle handles after 30s or explicitly on mouse idle / shutdown.
    pub struct Win32OutputReportPool {
        sessions: Mutex<HashMap<String, CachedOutputSession>>,
    }

    impl Win32OutputReportPool {
        pub fn new() -> Self {
            Self {
                sessions: Mutex::new(HashMap::new()),
            }
        }

        pub fn send_output_report(&self, path: &str, report: &[u8]) -> Result<(), HidError> {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| HidError::Message("HID output pool mutex poisoned".to_string()))?;

            // Prune stale sessions (> 30s idle)
            let now = Instant::now();
            guard.retain(|_, s| now.duration_since(s.last_used) < OUTPUT_HANDLE_IDLE_TIMEOUT);

            if !guard.contains_key(path) {
                let handle =
                    open_hid_handle(path, FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0, false)?;
                let caps = match inspect_caps_from_handle(handle, path) {
                    Ok(c) => c,
                    Err(e) => {
                        unsafe {
                            let _ = CloseHandle(handle);
                        }
                        return Err(e);
                    }
                };
                if caps.output_report_byte_length == 0 {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    return Err(HidError::Message(format!(
                        "HID device {path} has OutputReportByteLength=0 (InputReportByteLength={}, OutputReportByteLength={}, FeatureReportByteLength={})",
                        caps.input_report_byte_length,
                        caps.output_report_byte_length,
                        caps.feature_report_byte_length
                    )));
                }
                guard.insert(
                    path.to_string(),
                    CachedOutputSession {
                        handle,
                        caps,
                        last_used: now,
                    },
                );
            }

            let session = guard.get_mut(path).expect("inserted above");
            let buf_len = report
                .len()
                .max(session.caps.output_report_byte_length as usize);
            let mut padded = vec![0u8; buf_len];
            padded[..report.len()].copy_from_slice(report);

            let ok = unsafe {
                HidD_SetOutputReport(
                    session.handle,
                    padded.as_ptr() as *const _,
                    padded.len() as u32,
                )
            };
            if ok != 0 {
                session.last_used = Instant::now();
                Ok(())
            } else {
                let code = unsafe { GetLastError().0 };
                let caps = session.caps;
                // Evict failed handle so the next attempt reopens cleanly.
                guard.remove(path);
                Err(HidError::Win32 {
                    context: format!(
                        "HidD_SetOutputReport failed (Win32Error={code}, InputReportByteLength={}, OutputReportByteLength={}, FeatureReportByteLength={})",
                        caps.input_report_byte_length,
                        caps.output_report_byte_length,
                        caps.feature_report_byte_length
                    ),
                    code,
                })
            }
        }

        pub fn close_all(&self) {
            if let Ok(mut guard) = self.sessions.lock() {
                guard.clear();
            }
        }
    }

    pub fn global_output_pool() -> &'static Win32OutputReportPool {
        static POOL: OnceLock<Win32OutputReportPool> = OnceLock::new();
        POOL.get_or_init(Win32OutputReportPool::new)
    }

    pub struct NativeWin32Hid;

    impl HidPlatform for NativeWin32Hid {
        fn enumerate(
            &self,
            vendor_id: u16,
            product_id: u16,
        ) -> Result<Vec<HidDeviceInfo>, HidError> {
            enumerate_hid_win32(vendor_id, product_id)
        }

        fn inspect_caps(&self, path: &str) -> Result<HidCaps, HidError> {
            inspect_caps_win32(path)
        }

        fn open_input(&self, path: &str) -> Result<Box<dyn HidInputHandle>, HidError> {
            Ok(Box::new(Win32HidInputHandle::open(path)?))
        }

        fn send_output_report(&self, path: &str, report: &[u8]) -> Result<(), HidError> {
            global_output_pool().send_output_report(path, report)
        }

        fn open_feature(&self, path: &str) -> Result<Box<dyn HidFeatureHandle>, HidError> {
            Ok(Box::new(Win32HidFeatureHandle::open(path)?))
        }

        fn close_all_output_handles(&self) {
            global_output_pool().close_all();
        }

        fn describe(&self, path: &str) -> Result<HidCollectionDetails, HidError> {
            describe_win32(path)
        }

        fn write_output_report(
            &self,
            path: &str,
            report: &[u8],
            timeout_ms: u32,
        ) -> Result<(), HidError> {
            write_output_report_win32(path, report, timeout_ms)
        }
    }
}

#[cfg(windows)]
pub fn native_hid_platform() -> &'static dyn HidPlatform {
    static INSTANCE: win_impl::NativeWin32Hid = win_impl::NativeWin32Hid;
    &INSTANCE
}

#[cfg(windows)]
pub fn close_all_native_hid_output_handles() {
    win_impl::global_output_pool().close_all();
}

#[cfg(not(windows))]
pub fn close_all_native_hid_output_handles() {}
