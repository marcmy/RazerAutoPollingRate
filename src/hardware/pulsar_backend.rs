use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::config::rates::VALID_POLLING_RATES;
use crate::hardware::devices::{
    pulsar_device_spec, ConnectionKind, PulsarDeviceSpec, CRAZYLIGHT_INTERFACE,
    CRAZYLIGHT_VENDOR_ID, CRAZYLIGHT_WIRED_1K_PID, CRAZYLIGHT_WIRELESS_PID,
};
use crate::hardware::pulsar_protocol::{
    build_command_packet, build_memory_read_packet, build_memory_write_packet, decode_polling_rate,
    encode_polling_rate, parse_active_profile_reply, parse_battery_reply,
    parse_device_status_reply, parse_memory_read_reply, parse_turbo_memory_pair, validate_reply,
    value_complement, BatteryReply, CMD_GET_ACTIVE_PROFILE, CMD_GET_BATTERY, CMD_GET_DEVICE_STATUS,
    CMD_READ_MEMORY, CMD_WRITE_MEMORY, POLLING_RATE_ADDRESS, REPORT_SIZE, TURBO_MODE_ADDRESS,
};
use crate::hardware::runtime::{
    BackendCapabilities, BackendError, DeviceRuntimeInfo, MouseBackend,
};
use crate::hardware::win_hid::{HidCaps, HidDeviceInfo, HidInputHandle, HidPlatform};

pub const READ_TIMEOUT_MS: u32 = 2000;
pub const MAX_STALE_REPLIES: usize = 4;
const WIRED_1K_SUPPORTED_RATES: [u32; 4] = [125, 250, 500, 1000];

#[derive(Debug, Clone)]
pub struct CachedHidSelection {
    pub path: String,
    pub caps: HidCaps,
    pub product_name: Option<String>,
    pub serial_number: Option<String>,
}

/// Shared HID discovery cache across backend instances so `HidP_GetCaps` isn't re-run on every
/// check and HID collection selection is logged only when a different path is selected.
#[derive(Debug, Default)]
pub struct CrazyLightDiscoveryCache {
    entries: Mutex<HashMap<String, CachedHidSelection>>,
    last_logged_paths: Mutex<HashMap<String, String>>,
}

impl CrazyLightDiscoveryCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, key: &str) -> Option<CachedHidSelection> {
        self.entries.lock().ok()?.get(key).cloned()
    }

    pub fn insert(&self, key: String, sel: CachedHidSelection) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.insert(key, sel);
        }
    }

    pub fn remove(&self, key: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.remove(key);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.clear();
        }
    }

    /// Returns `true` only when `path` differs from the last logged path for `key`.
    pub fn should_log_selection(&self, key: &str, path: &str) -> bool {
        let Ok(mut guard) = self.last_logged_paths.lock() else {
            return false;
        };
        if guard.get(key).map(String::as_str) == Some(path) {
            false
        } else {
            guard.insert(key.to_string(), path.to_string());
            true
        }
    }
}

pub fn is_protocol_capable(caps: &HidCaps) -> bool {
    caps.input_report_byte_length >= REPORT_SIZE as u16
        && caps.output_report_byte_length >= REPORT_SIZE as u16
}

pub fn score_hid_candidate(dev: &HidDeviceInfo, caps: &HidCaps) -> i32 {
    let mut score = 0;
    if dev.interface == Some(i32::from(CRAZYLIGHT_INTERFACE)) {
        score += 10;
    }
    if dev.usage_page >= 0xFF00 || caps.usage_page >= 0xFF00 {
        score += 20;
    }
    if caps.input_report_byte_length == REPORT_SIZE as u16 {
        score += 100;
    }
    if caps.output_report_byte_length == REPORT_SIZE as u16 {
        score += 200;
    }
    score
}

type PulsarLogCallback = Box<dyn FnMut(&str, bool) + Send>;
type PulsarDiagnosticCallback =
    Box<dyn FnMut(&str, serde_json::Map<String, serde_json::Value>) + Send>;

pub struct PulsarCrazyLightBackend<'a> {
    hid: &'a dyn HidPlatform,
    cache: Arc<CrazyLightDiscoveryCache>,
    preferred_product_id: u16,
    preferred_serial_number: Option<String>,
    allow_hardware_validation_writes: bool,
    spec: PulsarDeviceSpec,
    device_info: DeviceRuntimeInfo,
    selected: Option<CachedHidSelection>,
    input_handle: Option<Box<dyn HidInputHandle>>,
    log_fn: Option<PulsarLogCallback>,
    on_diagnostic: Option<PulsarDiagnosticCallback>,
}

impl<'a> PulsarCrazyLightBackend<'a> {
    pub fn new(
        hid: &'a dyn HidPlatform,
        cache: Arc<CrazyLightDiscoveryCache>,
        preferred_product_id: Option<u16>,
        preferred_serial_number: Option<String>,
        allow_hardware_validation_writes: bool,
    ) -> Result<Self, BackendError> {
        let pid = preferred_product_id.unwrap_or(CRAZYLIGHT_WIRELESS_PID);
        let spec = pulsar_device_spec(pid).ok_or_else(|| {
            BackendError::Unsupported(format!(
                "Device 0x{CRAZYLIGHT_VENDOR_ID:04x}:0x{pid:04x} is not a supported Pulsar X2 CrazyLight"
            ))
        })?;

        let writes_allowed =
            allow_hardware_validation_writes && spec.connection == ConnectionKind::Wireless;

        Ok(Self {
            hid,
            cache,
            preferred_product_id: pid,
            preferred_serial_number,
            allow_hardware_validation_writes: writes_allowed,
            spec,
            device_info: DeviceRuntimeInfo {
                vendor_id: CRAZYLIGHT_VENDOR_ID,
                product_id: pid,
                serial_number: None,
                product_name: Some(spec.name.to_string()),
                path: None,
            },
            selected: None,
            input_handle: None,
            log_fn: None,
            on_diagnostic: None,
        })
    }

    pub fn with_logger(mut self, f: impl FnMut(&str, bool) + Send + 'static) -> Self {
        self.log_fn = Some(Box::new(f));
        self
    }

    pub fn with_diagnostic_cb(
        mut self,
        f: impl FnMut(&str, serde_json::Map<String, serde_json::Value>) + Send + 'static,
    ) -> Self {
        self.on_diagnostic = Some(Box::new(f));
        self
    }

    fn cache_key(&self) -> String {
        format!(
            "{:04x}:{:04x}:1:{}",
            CRAZYLIGHT_VENDOR_ID,
            self.preferred_product_id,
            self.preferred_serial_number.as_deref().unwrap_or("")
        )
    }

    fn send_and_receive(
        &mut self,
        packet: &[u8; REPORT_SIZE],
        expected_command: u8,
        expected_read_address: Option<u16>,
    ) -> Result<Vec<u8>, BackendError> {
        let path = self
            .selected
            .as_ref()
            .map(|s| s.path.clone())
            .ok_or_else(|| {
                BackendError::NotFound("CrazyLight device not discovered".to_string())
            })?;
        if self.input_handle.is_none() {
            return Err(BackendError::Transport(
                "CrazyLight HID input handle is not open".to_string(),
            ));
        }

        // Send via HidD_SetOutputReport while the non-exclusive input handle is ALREADY open
        // so the Windows HID driver queues the interrupt IN reply.
        if let Err(err) = self.hid.send_output_report(&path, packet) {
            self.cache.remove(&self.cache_key());
            return Err(BackendError::Transport(err.to_string()));
        }

        let input_len = self
            .selected
            .as_ref()
            .map(|s| (s.caps.input_report_byte_length as usize).max(REPORT_SIZE))
            .unwrap_or(REPORT_SIZE);

        for _ in 0..=MAX_STALE_REPLIES {
            let mut buf = vec![0u8; input_len];
            let n = self
                .input_handle
                .as_mut()
                .expect("checked open")
                .read_timeout(&mut buf, READ_TIMEOUT_MS)
                .map_err(|e| BackendError::Transport(e.to_string()))?;
            buf.truncate(n);
            let cmd_matches = buf.len() > 1 && buf[1] == expected_command;
            let addr_matches = match expected_read_address {
                Some(addr) => buf.len() >= 5 && u16::from_be_bytes([buf[3], buf[4]]) == addr,
                None => true,
            };
            if cmd_matches && addr_matches {
                return Ok(buf);
            }
            if let Some(cb) = &mut self.on_diagnostic {
                let mut map = serde_json::Map::new();
                map.insert(
                    "expectedCommand".to_string(),
                    serde_json::Value::from(expected_command),
                );
                if let Some(&cmd) = buf.get(1) {
                    map.insert("command".to_string(), serde_json::Value::from(cmd));
                }
                map.insert("length".to_string(), serde_json::Value::from(buf.len()));
                cb("crazylight_stale_reply", map);
            }
        }

        Err(BackendError::Protocol(format!(
            "CrazyLight did not return expected command 0x{expected_command:02x} after skipping {MAX_STALE_REPLIES} stale replies"
        )))
    }

    pub fn read_memory(&mut self, address: u16, length: u8) -> Result<Vec<u8>, BackendError> {
        let pkt = build_memory_read_packet(address, length)
            .map_err(|e| BackendError::Protocol(e.to_string()))?;
        let reply = self.send_and_receive(&pkt, CMD_READ_MEMORY, Some(address))?;
        parse_memory_read_reply(&reply, address, length as usize)
            .map_err(|e| BackendError::Protocol(e.to_string()))
    }

    pub fn write_memory(&mut self, address: u16, data: &[u8]) -> Result<(), BackendError> {
        if !self.allow_hardware_validation_writes {
            return Err(BackendError::WriteDenied(
                "CrazyLight writes require hardware-validation write permission on the wireless receiver"
                    .to_string(),
            ));
        }
        let pkt = build_memory_write_packet(address, data)
            .map_err(|e| BackendError::Protocol(e.to_string()))?;
        let reply = self.send_and_receive(&pkt, CMD_WRITE_MEMORY, None)?;
        validate_reply(&reply, CMD_WRITE_MEMORY).map_err(|e| BackendError::Protocol(e.to_string()))
    }
}

impl MouseBackend for PulsarCrazyLightBackend<'_> {
    fn id(&self) -> &'static str {
        "pulsar-x2-crazylight"
    }

    fn name(&self) -> Option<&str> {
        Some(self.spec.name)
    }

    fn connection(&self) -> Option<ConnectionKind> {
        Some(self.spec.connection)
    }

    fn can_write(&self) -> bool {
        self.allow_hardware_validation_writes
    }

    fn supported_rates(&self) -> &[u32] {
        if self.preferred_product_id == CRAZYLIGHT_WIRED_1K_PID {
            &WIRED_1K_SUPPORTED_RATES
        } else {
            &VALID_POLLING_RATES
        }
    }

    fn is_8k_compatible(&self) -> bool {
        self.spec.max_rate >= 8000
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            turbo_mode: self.spec.supports_turbo,
            battery: self.spec.supports_battery,
        }
    }

    fn device_info(&self) -> &DeviceRuntimeInfo {
        &self.device_info
    }

    fn discover(&mut self) -> Result<(), BackendError> {
        let key = self.cache_key();
        let all = self
            .hid
            .enumerate(CRAZYLIGHT_VENDOR_ID, self.preferred_product_id)
            .map_err(|e| BackendError::Transport(e.to_string()))?;

        let pref_serial = self
            .preferred_serial_number
            .as_deref()
            .filter(|s| !s.is_empty());

        let candidates: Vec<HidDeviceInfo> = all
            .into_iter()
            .filter(|d| {
                d.vendor_id == CRAZYLIGHT_VENDOR_ID
                    && d.product_id == self.preferred_product_id
                    && !d.path.is_empty()
                    && d.interface_number() == Some(CRAZYLIGHT_INTERFACE)
                    && match pref_serial {
                        Some(s) => d.serial_number.as_deref() == Some(s),
                        None => true,
                    }
            })
            .collect();

        if candidates.is_empty() {
            self.cache.remove(&key);
            return Err(BackendError::NotFound(format!(
                "No Pulsar X2 CrazyLight interface 1 HID collection found for {:04x}:{:04x}",
                CRAZYLIGHT_VENDOR_ID, self.preferred_product_id
            )));
        }

        // Fast path: reuse validated cached path if it is still enumerated.
        if let Some(cached) = self.cache.get(&key) {
            if is_protocol_capable(&cached.caps) && candidates.iter().any(|c| c.path == cached.path)
            {
                self.device_info = DeviceRuntimeInfo {
                    vendor_id: CRAZYLIGHT_VENDOR_ID,
                    product_id: self.preferred_product_id,
                    serial_number: cached.serial_number.clone(),
                    product_name: Some(
                        cached
                            .product_name
                            .clone()
                            .unwrap_or_else(|| self.spec.name.to_string()),
                    ),
                    path: Some(cached.path.clone()),
                };
                self.selected = Some(cached);
                return Ok(());
            }
            self.cache.remove(&key);
        }

        let mut inspected: Vec<(HidDeviceInfo, HidCaps)> = Vec::new();
        let mut diagnostics: Vec<String> = Vec::new();
        for cand in candidates {
            match self.hid.inspect_caps(&cand.path) {
                Ok(caps) => {
                    diagnostics.push(format!(
                        "{} (UsagePage=0x{:04x}, Input={}, Output={})",
                        cand.path,
                        caps.usage_page,
                        caps.input_report_byte_length,
                        caps.output_report_byte_length
                    ));
                    inspected.push((cand, caps));
                }
                Err(err) => {
                    diagnostics.push(format!("{} (caps error: {err})", cand.path));
                }
            }
        }

        let mut capable: Vec<(HidDeviceInfo, HidCaps, i32)> = inspected
            .into_iter()
            .filter(|(_, caps)| is_protocol_capable(caps))
            .map(|(dev, caps)| {
                let score = score_hid_candidate(&dev, &caps);
                (dev, caps, score)
            })
            .collect();

        if capable.is_empty() {
            return Err(BackendError::NotFound(format!(
                "No interface 1 HID collection supports 17-byte input/output reports: {}",
                diagnostics.join("; ")
            )));
        }

        capable.sort_by_key(|a| std::cmp::Reverse(a.2));
        let (winner, caps, _) = capable.remove(0);

        let selection = CachedHidSelection {
            path: winner.path.clone(),
            caps,
            product_name: winner.product_name.clone(),
            serial_number: winner.serial_number.clone(),
        };

        if self.cache.should_log_selection(&key, &selection.path) {
            if let Some(log) = &mut self.log_fn {
                log(
                    &format!(
                        "CrazyLight HID selected {} (Input={}, Output={})",
                        selection.path,
                        caps.input_report_byte_length,
                        caps.output_report_byte_length
                    ),
                    false,
                );
            }
        }

        self.cache.insert(key, selection.clone());
        self.device_info = DeviceRuntimeInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: self.preferred_product_id,
            serial_number: selection.serial_number.clone(),
            product_name: Some(
                selection
                    .product_name
                    .clone()
                    .unwrap_or_else(|| self.spec.name.to_string()),
            ),
            path: Some(selection.path.clone()),
        };
        self.selected = Some(selection);
        Ok(())
    }

    fn open(&mut self) -> Result<(), BackendError> {
        if self.input_handle.is_some() {
            return Ok(());
        }
        let path = self
            .selected
            .as_ref()
            .map(|s| s.path.clone())
            .ok_or_else(|| {
                BackendError::NotFound("CrazyLight device not discovered".to_string())
            })?;
        match self.hid.open_input(&path) {
            Ok(handle) => {
                self.input_handle = Some(handle);
                Ok(())
            }
            Err(err) => {
                self.cache.remove(&self.cache_key());
                Err(BackendError::Transport(err.to_string()))
            }
        }
    }

    fn close(&mut self) {
        if let Some(mut handle) = self.input_handle.take() {
            handle.close();
        }
    }

    fn get_active_profile(&mut self) -> Result<u8, BackendError> {
        let pkt = build_command_packet(CMD_GET_ACTIVE_PROFILE);
        let reply = self.send_and_receive(&pkt, CMD_GET_ACTIVE_PROFILE, None)?;
        parse_active_profile_reply(&reply).map_err(|e| BackendError::Protocol(e.to_string()))
    }

    fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
        // Read 2 bytes (rate code + 0x55 complement) to match Pulsar Bibimbap's
        // `di(pt.ReportRate, 2)`. Windows broadcasts Col05 interrupt-IN reports to
        // all open HID listeners; Bibimbap only refreshes its UI (`wi()`) when
        // `addr == 0x0000 && len == 2`, whereas a 1-byte read mutates its local
        // flash mirror without refreshing the UI until a later 2-byte Turbo read.
        let bytes = self.read_memory(POLLING_RATE_ADDRESS, 2)?;
        let rate = decode_polling_rate(bytes[0]).ok_or_else(|| {
            BackendError::Protocol(format!(
                "CrazyLight returned unknown polling-rate value 0x{:02x}",
                bytes[0]
            ))
        })?;
        if self.preferred_product_id == CRAZYLIGHT_WIRED_1K_PID {
            Ok(rate.min(1000))
        } else {
            Ok(rate)
        }
    }

    fn set_polling_rate(&mut self, rate: u32) -> Result<u32, BackendError> {
        if !self.allow_hardware_validation_writes {
            return Err(BackendError::WriteDenied(
                "CrazyLight polling-rate writes require hardware-validation write permission"
                    .to_string(),
            ));
        }
        let code = encode_polling_rate(rate).ok_or_else(|| {
            BackendError::Protocol(format!("Unsupported CrazyLight polling rate: {rate}"))
        })?;
        self.write_memory(POLLING_RATE_ADDRESS, &[code, value_complement(code)])?;
        let readback = self.get_polling_rate()?;
        if readback != rate {
            return Err(BackendError::Protocol(format!(
                "CrazyLight polling-rate readback mismatch: got {readback} Hz, expected {rate} Hz"
            )));
        }
        Ok(readback)
    }

    fn get_turbo_mode(&mut self) -> Result<bool, BackendError> {
        let bytes = self.read_memory(TURBO_MODE_ADDRESS, 2)?;
        parse_turbo_memory_pair(&bytes).map_err(|e| BackendError::Protocol(e.to_string()))
    }

    fn set_turbo_mode(
        &mut self,
        enabled: bool,
        expected_profile: u8,
    ) -> Result<bool, BackendError> {
        if !self.allow_hardware_validation_writes {
            return Err(BackendError::WriteDenied(
                "CrazyLight Turbo Mode writes require hardware-validation write permission"
                    .to_string(),
            ));
        }
        if !(1..=4).contains(&expected_profile) {
            return Err(BackendError::Protocol(format!(
                "Invalid expected profile {expected_profile} (must be 1..=4)"
            )));
        }
        let current_profile = self.get_active_profile()?;
        if current_profile != expected_profile {
            return Err(BackendError::Protocol(format!(
                "CrazyLight active profile changed from {expected_profile} to {current_profile} before Turbo write"
            )));
        }
        let val = u8::from(enabled);
        self.write_memory(TURBO_MODE_ADDRESS, &[val, value_complement(val)])?;
        let actual = self.get_turbo_mode()?;
        let after_profile = self.get_active_profile()?;
        if after_profile != expected_profile {
            return Err(BackendError::Protocol(format!(
                "CrazyLight active profile changed from {expected_profile} to {after_profile} during Turbo write"
            )));
        }
        if actual != enabled {
            return Err(BackendError::Protocol(format!(
                "CrazyLight Turbo Mode verification failed: expected {enabled}, got {actual}"
            )));
        }
        Ok(actual)
    }

    fn get_battery_status(&mut self) -> Result<BatteryReply, BackendError> {
        let status_pkt = build_command_packet(CMD_GET_DEVICE_STATUS);
        let battery_id = match self
            .send_and_receive(&status_pkt, CMD_GET_DEVICE_STATUS, None)
            .and_then(|rx| {
                parse_device_status_reply(&rx).map_err(|e| BackendError::Protocol(e.to_string()))
            }) {
            Ok(status) => {
                if !status.online {
                    return Err(BackendError::Protocol(
                        "CrazyLight battery unavailable while mouse is offline".to_string(),
                    ));
                }
                status.battery_id
            }
            Err(_) => None, // Older firmware without CMD 0x03 continues with battery_id: None
        };

        let batt_pkt = build_command_packet(CMD_GET_BATTERY);
        let batt_rx = self.send_and_receive(&batt_pkt, CMD_GET_BATTERY, None)?;
        let mut parsed =
            parse_battery_reply(&batt_rx).map_err(|e| BackendError::Protocol(e.to_string()))?;
        parsed.battery_id = battery_id;
        Ok(parsed)
    }
}
