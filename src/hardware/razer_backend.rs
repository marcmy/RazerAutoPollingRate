use nusb::MaybeFuture;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use crate::config::rates::{
    get_rate_for_report_byte, get_report_byte_for_rate, resolve_supported_polling_rate,
    VALID_POLLING_RATES,
};
use crate::hardware::devices::{
    razer_device_spec, ConnectionKind, RazerDeviceSpec, RAZER_VENDOR_ID,
};
use crate::hardware::razer_reports::{get_razer_report, RAZER_REPORT_LENGTH};
use crate::hardware::runtime::{
    retry_immediately, BackendCapabilities, BackendError, DeviceRuntimeInfo, MouseBackend,
};
use crate::hardware::win_hid::{HidCaps, HidFeatureHandle, HidPlatform};

pub const RAZER_TRANSFER_DELAY_MS: u64 = 100;
pub const RAZER_MIN_FEATURE_LEN: u16 = (RAZER_REPORT_LENGTH as u16) + 1; // 91 (Report ID 0x00 + 90B)

#[derive(Debug, Clone)]
pub struct WinUsbDeviceCandidate {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    pub product_name: Option<String>,
    pub interface_index: u8,
}

/// Optional WinUSB control-transfer transport fallback for Razer devices bound to WinUSB
/// instead of Windows' standard HID driver.
pub trait RazerUsbHandle: Send {
    fn open_and_claim(&mut self, interface_index: u8) -> Result<(), BackendError>;
    fn control_out(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        data: &[u8],
    ) -> Result<(), BackendError>;
    fn control_in(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        length: usize,
    ) -> Result<Vec<u8>, BackendError>;
    fn release_and_close(&mut self);
}

pub trait RazerUsbProvider: Send + Sync {
    fn discover_candidates(&self) -> Result<Vec<WinUsbDeviceCandidate>, BackendError>;
    fn open_candidate(
        &self,
        candidate: &WinUsbDeviceCandidate,
    ) -> Result<Box<dyn RazerUsbHandle>, BackendError>;
}

/// Pure-Rust `nusb` WinUSB fallback provider.
pub struct NusbRazerUsbProvider;

struct NusbRazerHandle {
    device_info: nusb::DeviceInfo,
    device: Option<nusb::Device>,
    interface: Option<nusb::Interface>,
}

impl RazerUsbHandle for NusbRazerHandle {
    fn open_and_claim(&mut self, interface_index: u8) -> Result<(), BackendError> {
        let dev = self
            .device_info
            .open()
            .wait()
            .map_err(|e| BackendError::Transport(format!("nusb open failed: {e}")))?;
        // No fallback to interface 0: WinUSB rejects `Recipient::Interface` transfers whose
        // `wIndex` differs from the claimed interface, so a fallback claim could never carry
        // the protocol traffic and would only hide the real claim error (Electron threw here too).
        let iface = dev.claim_interface(interface_index).wait().map_err(|e| {
            BackendError::Transport(format!(
                "nusb claim_interface({interface_index}) failed: {e}"
            ))
        })?;
        self.device = Some(dev);
        self.interface = Some(iface);
        Ok(())
    }

    fn control_out(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        data: &[u8],
    ) -> Result<(), BackendError> {
        let iface = self
            .interface
            .as_ref()
            .ok_or_else(|| BackendError::Transport("WinUSB interface not claimed".to_string()))?;
        let ctrl = nusb::transfer::ControlOut {
            control_type: nusb::transfer::ControlType::Class,
            recipient: nusb::transfer::Recipient::Interface,
            request,
            value,
            index,
            data,
        };
        iface
            .control_out(ctrl, Duration::from_millis(2000))
            .wait()
            .map_err(|e| BackendError::Transport(format!("WinUSB SET_REPORT failed: {e}")))?;
        Ok(())
    }

    fn control_in(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        length: usize,
    ) -> Result<Vec<u8>, BackendError> {
        let iface = self
            .interface
            .as_ref()
            .ok_or_else(|| BackendError::Transport("WinUSB interface not claimed".to_string()))?;
        let ctrl = nusb::transfer::ControlIn {
            control_type: nusb::transfer::ControlType::Class,
            recipient: nusb::transfer::Recipient::Interface,
            request,
            value,
            index,
            length: u16::try_from(length).map_err(|_| {
                BackendError::Transport("WinUSB GET_REPORT length exceeds u16".to_string())
            })?,
        };
        iface
            .control_in(ctrl, Duration::from_millis(2000))
            .wait()
            .map_err(|e| BackendError::Transport(format!("WinUSB GET_REPORT failed: {e}")))
    }

    fn release_and_close(&mut self) {
        self.interface = None;
        self.device = None;
    }
}

impl RazerUsbProvider for NusbRazerUsbProvider {
    fn discover_candidates(&self) -> Result<Vec<WinUsbDeviceCandidate>, BackendError> {
        let iter = nusb::list_devices()
            .wait()
            .map_err(|e| BackendError::Transport(format!("nusb list_devices failed: {e}")))?;
        let mut out = Vec::new();
        for info in iter {
            if info.vendor_id() != RAZER_VENDOR_ID {
                continue;
            }
            let Some(spec) = razer_device_spec(info.product_id()) else {
                continue;
            };
            out.push(WinUsbDeviceCandidate {
                vendor_id: info.vendor_id(),
                product_id: info.product_id(),
                serial_number: info.serial_number().map(ToString::to_string),
                product_name: info.product_string().map(ToString::to_string),
                interface_index: spec.interface_index,
            });
        }
        Ok(out)
    }

    fn open_candidate(
        &self,
        candidate: &WinUsbDeviceCandidate,
    ) -> Result<Box<dyn RazerUsbHandle>, BackendError> {
        let iter = nusb::list_devices()
            .wait()
            .map_err(|e| BackendError::Transport(format!("nusb list_devices failed: {e}")))?;
        let matched = iter
            .filter(|d| {
                d.vendor_id() == candidate.vendor_id && d.product_id() == candidate.product_id
            })
            .find(|d| match &candidate.serial_number {
                Some(s) if !s.is_empty() => d.serial_number() == Some(s.as_str()),
                _ => true,
            })
            .ok_or_else(|| {
                BackendError::NotFound("Matching WinUSB Razer device no longer present".to_string())
            })?;
        Ok(Box::new(NusbRazerHandle {
            device_info: matched,
            device: None,
            interface: None,
        }))
    }
}

#[derive(Debug, Clone)]
struct SelectedHidCandidate {
    path: String,
    spec: RazerDeviceSpec,
    caps: HidCaps,
    serial_number: Option<String>,
    product_name: Option<String>,
}

struct HidCandidateScan {
    candidates: Vec<SelectedHidCandidate>,
    caps_warnings: Vec<(String, String)>,
}

enum ActiveRazerTransport {
    None,
    Hid {
        candidates: Vec<SelectedHidCandidate>,
        active_index: usize,
        handle: Option<Box<dyn HidFeatureHandle>>,
    },
    WinUsb {
        candidate: WinUsbDeviceCandidate,
        spec: RazerDeviceSpec,
        handle: Option<Box<dyn RazerUsbHandle>>,
    },
}

type RazerDiagnosticCallback =
    Box<dyn FnMut(&str, serde_json::Map<String, serde_json::Value>) + Send>;

pub struct RazerBackend<'a> {
    hid: &'a dyn HidPlatform,
    usb: Option<&'a dyn RazerUsbProvider>,
    caps_cache: Mutex<HashMap<String, HidCaps>>,
    preferred_product_id: Option<u16>,
    preferred_serial_number: Option<String>,
    delay_ms: u64,
    current_model: Option<RazerDeviceSpec>,
    device_info: DeviceRuntimeInfo,
    transport: ActiveRazerTransport,
    on_diagnostic: Option<RazerDiagnosticCallback>,
}

impl<'a> RazerBackend<'a> {
    pub fn new(
        hid: &'a dyn HidPlatform,
        usb: Option<&'a dyn RazerUsbProvider>,
        preferred_product_id: Option<u16>,
        preferred_serial_number: Option<String>,
    ) -> Self {
        Self {
            hid,
            usb,
            caps_cache: Mutex::new(HashMap::new()),
            preferred_product_id,
            preferred_serial_number,
            delay_ms: RAZER_TRANSFER_DELAY_MS,
            current_model: None,
            device_info: DeviceRuntimeInfo::default(),
            transport: ActiveRazerTransport::None,
            on_diagnostic: None,
        }
    }

    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    pub fn with_diagnostic_cb(
        mut self,
        cb: impl FnMut(&str, serde_json::Map<String, serde_json::Value>) + Send + 'static,
    ) -> Self {
        self.on_diagnostic = Some(Box::new(cb));
        self
    }

    pub fn interface_number(&self) -> Option<u8> {
        self.current_model.map(|m| m.interface_index)
    }

    fn inspect_caps_cached(&self, path: &str) -> Result<HidCaps, BackendError> {
        if let Ok(guard) = self.caps_cache.lock() {
            if let Some(&caps) = guard.get(path) {
                return Ok(caps);
            }
        }
        let caps = self
            .hid
            .inspect_caps(path)
            .map_err(|e| BackendError::Transport(e.to_string()))?;
        if let Ok(mut guard) = self.caps_cache.lock() {
            guard.insert(path.to_string(), caps);
        }
        Ok(caps)
    }

    fn evict_caps_cache(&self, path: &str) {
        if let Ok(mut guard) = self.caps_cache.lock() {
            guard.remove(path);
        }
    }

    fn find_hid_candidates(&self) -> Result<HidCandidateScan, BackendError> {
        let devices = self
            .hid
            .enumerate(RAZER_VENDOR_ID, 0)
            .map_err(|e| BackendError::Transport(e.to_string()))?;

        let pids_with_explicit_iface: HashSet<u16> = devices
            .iter()
            .filter(|d| d.interface_number().is_some())
            .map(|d| d.product_id)
            .collect();

        let mut candidates: Vec<(SelectedHidCandidate, bool)> = Vec::new();
        let mut caps_warnings: Vec<(String, String)> = Vec::new();
        for dev in devices {
            if dev.path.is_empty() {
                continue;
            }
            let Some(spec) = razer_device_spec(dev.product_id) else {
                continue;
            };
            let iface = dev.interface_number();
            let iface_matches = iface == Some(spec.interface_index)
                || (spec.interface_index == 0
                    && iface.is_none()
                    && !pids_with_explicit_iface.contains(&dev.product_id));
            if !iface_matches {
                continue;
            }
            let caps = match self.inspect_caps_cached(&dev.path) {
                Ok(c) => c,
                Err(err) => {
                    caps_warnings.push((dev.path.clone(), err.to_string()));
                    continue;
                }
            };
            if caps.feature_report_byte_length < RAZER_MIN_FEATURE_LEN {
                continue;
            }
            let is_vendor = dev.usage_page >= 0xFF00 || caps.usage_page >= 0xFF00;
            candidates.push((
                SelectedHidCandidate {
                    path: dev.path,
                    spec,
                    caps,
                    serial_number: dev.serial_number,
                    product_name: dev.product_name,
                },
                is_vendor,
            ));
        }

        if candidates.is_empty() {
            return Ok(HidCandidateScan {
                candidates: Vec::new(),
                caps_warnings,
            });
        }

        // Prefer vendor-defined collections (`usagePage >= 0xFF00`) first.
        candidates.sort_by_key(|(_, is_vendor)| !*is_vendor);

        let filtered: Vec<SelectedHidCandidate> = if let Some(pref_pid) = self.preferred_product_id
        {
            candidates
                .into_iter()
                .filter(|(c, _)| c.spec.product_id == pref_pid)
                .map(|(c, _)| c)
                .collect()
        } else {
            candidates.into_iter().map(|(c, _)| c).collect()
        };

        if filtered.is_empty() {
            return Ok(HidCandidateScan {
                candidates: Vec::new(),
                caps_warnings,
            });
        }

        let (chosen, exact_serial_matched) = if let Some(pref_serial) = self
            .preferred_serial_number
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            let exact: Vec<_> = filtered
                .iter()
                .filter(|c| c.serial_number.as_deref() == Some(pref_serial))
                .cloned()
                .collect();
            if !exact.is_empty() {
                (exact, true)
            } else {
                (filtered, false)
            }
        } else {
            (filtered, false)
        };

        // Keep all matching collections for the selected (product_id, serial_number)
        // in priority order so `open()` can fall back across collections on the same interface.
        let Some(primary) = chosen.first().cloned() else {
            return Ok(HidCandidateScan {
                candidates: Vec::new(),
                caps_warnings,
            });
        };
        let same_device: Vec<SelectedHidCandidate> = chosen
            .into_iter()
            .filter(|c| {
                if c.spec.product_id != primary.spec.product_id {
                    return false;
                }
                if exact_serial_matched {
                    c.serial_number == primary.serial_number
                } else {
                    c.serial_number == primary.serial_number
                        || c.serial_number.is_none()
                        || primary.serial_number.is_none()
                }
            })
            .collect();
        Ok(HidCandidateScan {
            candidates: same_device,
            caps_warnings,
        })
    }

    fn find_winusb_device(
        &self,
    ) -> Result<Option<(WinUsbDeviceCandidate, RazerDeviceSpec)>, BackendError> {
        let Some(usb) = self.usb else {
            return Ok(None);
        };
        let all = usb.discover_candidates()?;
        if all.is_empty() {
            return Ok(None);
        }
        let filtered: Vec<_> = if let Some(pref_pid) = self.preferred_product_id {
            all.into_iter()
                .filter(|c| c.product_id == pref_pid)
                .collect()
        } else {
            all
        };
        if filtered.is_empty() {
            return Ok(None);
        }

        let chosen = if let Some(pref_serial) = self
            .preferred_serial_number
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            filtered
                .iter()
                .find(|c| c.serial_number.as_deref() == Some(pref_serial))
                .cloned()
                .or_else(|| filtered.into_iter().next())
        } else {
            filtered.into_iter().next()
        };

        Ok(chosen.and_then(|c| razer_device_spec(c.product_id).map(|spec| (c, spec))))
    }

    fn sleep_step(&self) {
        if self.delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(self.delay_ms));
        }
    }

    fn send_report(&mut self, report: &[u8; RAZER_REPORT_LENGTH]) -> Result<(), BackendError> {
        match &mut self.transport {
            ActiveRazerTransport::Hid {
                candidates,
                active_index,
                handle,
            } => {
                let candidate = candidates.get(*active_index).ok_or_else(|| {
                    BackendError::Transport("Razer HID candidate unavailable".to_string())
                })?;
                let h = handle.as_mut().ok_or_else(|| {
                    BackendError::Transport("Razer HID handle is not open".to_string())
                })?;
                let len = (candidate.caps.feature_report_byte_length as usize)
                    .max(RAZER_REPORT_LENGTH + 1);
                let mut buf = vec![0u8; len];
                buf[0] = 0x00;
                buf[1..1 + RAZER_REPORT_LENGTH].copy_from_slice(report);
                let written = h
                    .send_feature_report(&buf)
                    .map_err(|e| BackendError::Transport(e.to_string()))?;
                if written < buf.len() {
                    return Err(BackendError::Transport(format!(
                        "Short Razer HID feature write ({written} < {})",
                        buf.len()
                    )));
                }
                Ok(())
            }
            ActiveRazerTransport::WinUsb {
                candidate, handle, ..
            } => {
                let h = handle.as_mut().ok_or_else(|| {
                    BackendError::Transport("Razer WinUSB handle is not open".to_string())
                })?;
                h.control_out(0x09, 0x0300, u16::from(candidate.interface_index), report)
            }
            ActiveRazerTransport::None => Err(BackendError::Transport(
                "Razer device not discovered".to_string(),
            )),
        }
    }

    fn recv_report(&mut self) -> Result<[u8; RAZER_REPORT_LENGTH], BackendError> {
        match &mut self.transport {
            ActiveRazerTransport::Hid {
                candidates,
                active_index,
                handle,
            } => {
                let candidate = candidates.get(*active_index).ok_or_else(|| {
                    BackendError::Transport("Razer HID candidate unavailable".to_string())
                })?;
                let h = handle.as_mut().ok_or_else(|| {
                    BackendError::Transport("Razer HID handle is not open".to_string())
                })?;
                let len = (candidate.caps.feature_report_byte_length as usize)
                    .max(RAZER_REPORT_LENGTH + 1);
                let reply = h
                    .get_feature_report(0x00, len)
                    .map_err(|e| BackendError::Transport(e.to_string()))?;
                if reply.len() < RAZER_REPORT_LENGTH + 1 {
                    return Err(BackendError::Transport(format!(
                        "Razer HID feature reply is too short ({} bytes)",
                        reply.len()
                    )));
                }
                if reply[0] != 0x00 {
                    return Err(BackendError::Transport(format!(
                        "Unexpected Razer HID feature report ID 0x{:02x}",
                        reply[0]
                    )));
                }
                let mut out = [0u8; RAZER_REPORT_LENGTH];
                out.copy_from_slice(&reply[1..1 + RAZER_REPORT_LENGTH]);
                Ok(out)
            }
            ActiveRazerTransport::WinUsb {
                candidate, handle, ..
            } => {
                let h = handle.as_mut().ok_or_else(|| {
                    BackendError::Transport("Razer WinUSB handle is not open".to_string())
                })?;
                let reply = h.control_in(
                    0x01,
                    0x0300,
                    u16::from(candidate.interface_index),
                    RAZER_REPORT_LENGTH,
                )?;
                if reply.len() <= 9 {
                    return Err(BackendError::Transport(format!(
                        "Razer USB reply is too short ({} bytes)",
                        reply.len()
                    )));
                }
                let mut out = [0u8; RAZER_REPORT_LENGTH];
                let copy_len = reply.len().min(RAZER_REPORT_LENGTH);
                out[..copy_len].copy_from_slice(&reply[..copy_len]);
                Ok(out)
            }
            ActiveRazerTransport::None => Err(BackendError::Transport(
                "Razer device not discovered".to_string(),
            )),
        }
    }

    fn query_polling_rate_once(&mut self) -> Result<u32, BackendError> {
        let req = get_razer_report(0x1F, 0x00, 0xC0, 0x01, 0x00, 0x00);
        self.send_report(&req)?;
        self.sleep_step();
        let reply = self.recv_report()?;
        get_rate_for_report_byte(reply[9]).ok_or_else(|| {
            BackendError::Protocol(format!(
                "Unknown Razer polling-rate byte 0x{:02x}",
                reply[9]
            ))
        })
    }
}

impl MouseBackend for RazerBackend<'_> {
    fn id(&self) -> &'static str {
        "razer"
    }

    fn name(&self) -> Option<&str> {
        Some("Razer HyperPolling")
    }

    fn connection(&self) -> Option<ConnectionKind> {
        None
    }

    fn can_write(&self) -> bool {
        true
    }

    fn supported_rates(&self) -> &[u32] {
        &VALID_POLLING_RATES
    }

    fn is_8k_compatible(&self) -> bool {
        self.current_model
            .map(|m| m.is_8k_compatible)
            .unwrap_or(false)
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            turbo_mode: false,
            battery: false,
        }
    }

    fn device_info(&self) -> &DeviceRuntimeInfo {
        &self.device_info
    }

    fn discover(&mut self) -> Result<(), BackendError> {
        let HidCandidateScan {
            candidates: hid_candidates,
            caps_warnings,
        } = self.find_hid_candidates()?;
        if let Some(cb) = &mut self.on_diagnostic {
            for (path, err_msg) in caps_warnings {
                let mut map = serde_json::Map::new();
                map.insert("path".to_string(), serde_json::Value::String(path));
                map.insert("error".to_string(), serde_json::Value::String(err_msg));
                cb("razer_hid_caps_unavailable", map);
            }
        }
        let pref_serial = self
            .preferred_serial_number
            .as_deref()
            .filter(|s| !s.is_empty());

        let primary_hid = hid_candidates.first();
        let needs_usb_check = match (primary_hid, pref_serial) {
            (None, _) => true,
            (Some(hid), Some(serial)) => hid.serial_number.as_deref() != Some(serial),
            (Some(_), None) => false,
        };

        if needs_usb_check {
            let winusb = match self.find_winusb_device() {
                Ok(found) => found,
                // Without an HID candidate the enumeration error is the real discovery
                // failure; never relabel it as "no supported device" (Electron rethrew it).
                Err(err) if primary_hid.is_none() => return Err(err),
                Err(err) => {
                    if let Some(cb) = &mut self.on_diagnostic {
                        let mut map = serde_json::Map::new();
                        map.insert(
                            "error".to_string(),
                            serde_json::Value::String(err.to_string()),
                        );
                        cb("razer_winusb_enumeration_failed", map);
                    }
                    None
                }
            };
            if let Some((usb_cand, spec)) = winusb {
                let exact_serial_match = pref_serial
                    .map(|s| usb_cand.serial_number.as_deref() == Some(s))
                    .unwrap_or(true);
                if primary_hid.is_none() || exact_serial_match {
                    self.current_model = Some(spec);
                    self.device_info = DeviceRuntimeInfo {
                        vendor_id: usb_cand.vendor_id,
                        product_id: usb_cand.product_id,
                        serial_number: usb_cand.serial_number.clone(),
                        product_name: Some(
                            usb_cand
                                .product_name
                                .clone()
                                .unwrap_or_else(|| spec.name.to_string()),
                        ),
                        path: None,
                    };
                    if let Some(cb) = &mut self.on_diagnostic {
                        let mut map = serde_json::Map::new();
                        map.insert("transport".to_string(), serde_json::Value::from("winusb"));
                        map.insert(
                            "vendorId".to_string(),
                            serde_json::Value::from(usb_cand.vendor_id),
                        );
                        map.insert(
                            "productId".to_string(),
                            serde_json::Value::from(usb_cand.product_id),
                        );
                        map.insert(
                            "interfaceNumber".to_string(),
                            serde_json::Value::from(spec.interface_index),
                        );
                        if let Some(serial) = &usb_cand.serial_number {
                            map.insert(
                                "serialNumber".to_string(),
                                serde_json::Value::String(serial.clone()),
                            );
                        }
                        map.insert("candidateCount".to_string(), serde_json::Value::from(1));
                        cb("razer_device_selected", map);
                    }
                    self.transport = ActiveRazerTransport::WinUsb {
                        candidate: usb_cand,
                        spec,
                        handle: None,
                    };
                    return Ok(());
                }
            }
        }

        if let Some(hid) = hid_candidates.first().cloned() {
            let candidate_count = hid_candidates.len();
            self.current_model = Some(hid.spec);
            self.device_info = DeviceRuntimeInfo {
                vendor_id: RAZER_VENDOR_ID,
                product_id: hid.spec.product_id,
                serial_number: hid.serial_number.clone(),
                product_name: Some(
                    hid.product_name
                        .clone()
                        .unwrap_or_else(|| hid.spec.name.to_string()),
                ),
                path: Some(hid.path.clone()),
            };
            if let Some(cb) = &mut self.on_diagnostic {
                let mut map = serde_json::Map::new();
                map.insert("transport".to_string(), serde_json::Value::from("hid"));
                map.insert(
                    "vendorId".to_string(),
                    serde_json::Value::from(RAZER_VENDOR_ID),
                );
                map.insert(
                    "productId".to_string(),
                    serde_json::Value::from(hid.spec.product_id),
                );
                map.insert(
                    "interfaceNumber".to_string(),
                    serde_json::Value::from(hid.spec.interface_index),
                );
                if let Some(serial) = &hid.serial_number {
                    map.insert(
                        "serialNumber".to_string(),
                        serde_json::Value::String(serial.clone()),
                    );
                }
                map.insert(
                    "usagePage".to_string(),
                    serde_json::Value::from(hid.caps.usage_page),
                );
                map.insert("usage".to_string(), serde_json::Value::from(hid.caps.usage));
                map.insert(
                    "featureReportLength".to_string(),
                    serde_json::Value::from(hid.caps.feature_report_byte_length),
                );
                map.insert(
                    "candidateCount".to_string(),
                    serde_json::Value::from(candidate_count),
                );
                cb("razer_device_selected", map);
            }
            self.transport = ActiveRazerTransport::Hid {
                candidates: hid_candidates,
                active_index: 0,
                handle: None,
            };
            return Ok(());
        }

        Err(BackendError::NotFound(
            "No supported Razer HyperPolling device found".to_string(),
        ))
    }

    fn open(&mut self) -> Result<(), BackendError> {
        let mut evicted_paths: Vec<String> = Vec::new();
        let mut selected_path: Option<String> = None;
        let res = match &mut self.transport {
            ActiveRazerTransport::Hid {
                candidates,
                active_index,
                handle,
            } => {
                if handle.is_some() {
                    Ok(())
                } else {
                    let mut last_err = None;
                    let mut opened = false;
                    for (idx, candidate) in candidates.iter().enumerate() {
                        match self.hid.open_feature(&candidate.path) {
                            Ok(h) => {
                                *active_index = idx;
                                *handle = Some(h);
                                selected_path = Some(candidate.path.clone());
                                opened = true;
                                break;
                            }
                            Err(e) => {
                                evicted_paths.push(candidate.path.clone());
                                last_err = Some(e.to_string());
                            }
                        }
                    }
                    if opened {
                        Ok(())
                    } else {
                        Err(BackendError::Transport(last_err.unwrap_or_else(|| {
                            "No Razer HID feature collection available to open".to_string()
                        })))
                    }
                }
            }
            ActiveRazerTransport::WinUsb {
                candidate,
                spec,
                handle,
            } => {
                if handle.is_some() {
                    Ok(())
                } else {
                    let usb = self.usb.ok_or_else(|| {
                        BackendError::Transport("WinUSB provider unavailable".to_string())
                    })?;
                    let mut h = usb.open_candidate(candidate)?;
                    h.open_and_claim(spec.interface_index)?;
                    *handle = Some(h);
                    Ok(())
                }
            }
            ActiveRazerTransport::None => Err(BackendError::NotFound(
                "Razer device not discovered".to_string(),
            )),
        };

        for path in evicted_paths {
            self.evict_caps_cache(&path);
        }
        if let Some(path) = selected_path {
            self.device_info.path = Some(path);
        }
        res
    }

    fn close(&mut self) {
        // Deliberately retain `current_model` across `close()` so `is_8k_compatible()` stays valid.
        match &mut self.transport {
            ActiveRazerTransport::Hid { handle, .. } => {
                if let Some(mut h) = handle.take() {
                    h.close();
                }
            }
            ActiveRazerTransport::WinUsb { handle, .. } => {
                if let Some(mut h) = handle.take() {
                    h.release_and_close();
                }
            }
            ActiveRazerTransport::None => {}
        }
    }

    fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
        let mut failures: Vec<(usize, usize, String)> = Vec::new();
        let res = retry_immediately(
            3,
            |_| self.query_polling_rate_once(),
            |err, attempt, attempts| {
                failures.push((attempt, attempts, err.to_string()));
            },
        );
        if let Some(cb) = &mut self.on_diagnostic {
            for (attempt, attempts, err_msg) in failures {
                let mut map = serde_json::Map::new();
                map.insert("attempt".to_string(), serde_json::Value::from(attempt));
                map.insert("attempts".to_string(), serde_json::Value::from(attempts));
                map.insert("error".to_string(), serde_json::Value::String(err_msg));
                cb("polling_rate_query_attempt_failed", map);
            }
        }
        res
    }

    fn set_polling_rate(&mut self, requested_rate: u32) -> Result<u32, BackendError> {
        let is_8k = self.is_8k_compatible();
        let resolved = resolve_supported_polling_rate(requested_rate, is_8k);
        let rate = resolved.rate.ok_or_else(|| {
            BackendError::Protocol(
                resolved
                    .warning
                    .unwrap_or_else(|| format!("Invalid polling rate: {requested_rate}")),
            )
        })?;
        let rate_byte =
            get_report_byte_for_rate(rate).map_err(|e| BackendError::Protocol(e.to_string()))?;

        // Stage 1: arg0 = 0x00, transactionId = 0x1F
        let stage1 = get_razer_report(0x1F, 0x00, 0x40, 0x02, 0x00, rate_byte);
        self.send_report(&stage1)?;
        self.sleep_step();
        let _ = self.recv_report()?;
        self.sleep_step();

        // Stage 2: arg0 = 0x01, transactionId = 0x1F if 8k else 0xFF
        let txn_id = if is_8k { 0x1F } else { 0xFF };
        let stage2 = get_razer_report(txn_id, 0x00, 0x40, 0x02, 0x01, rate_byte);
        self.send_report(&stage2)?;
        self.sleep_step();
        let _ = self.recv_report()?;
        self.sleep_step();

        self.get_polling_rate()
    }
}
