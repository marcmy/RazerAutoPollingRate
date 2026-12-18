use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use razerautopollingrate::config::rates::{
    get_report_byte_for_rate, get_report_byte_for_rate_str, parse_polling_rate,
    resolve_supported_polling_rate,
};
use razerautopollingrate::hardware::devices::{
    razer_device_spec, ConnectionKind, MouseBackendKind, RazerModel, CRAZYLIGHT_VENDOR_ID,
    CRAZYLIGHT_WIRED_1K_PID, CRAZYLIGHT_WIRED_8K_PID, CRAZYLIGHT_WIRELESS_PID, RAZER_DONGLES,
    RAZER_VENDOR_ID,
};
use razerautopollingrate::hardware::discovery::DiscoverySummary;
use razerautopollingrate::hardware::pulsar_backend::{
    CrazyLightDiscoveryCache, PulsarCrazyLightBackend,
};
use razerautopollingrate::hardware::pulsar_protocol::{
    build_command_packet, build_memory_read_packet, build_memory_write_packet, calculate_checksum,
    decode_polling_rate, encode_polling_rate, parse_active_profile_reply, parse_battery_reply,
    parse_device_status_reply, parse_memory_read_reply, value_complement, CMD_GET_ACTIVE_PROFILE,
    CMD_GET_BATTERY, CMD_GET_DEVICE_STATUS, CMD_READ_MEMORY, CMD_WRITE_MEMORY, REPORT_ID,
    REPORT_SIZE,
};
use razerautopollingrate::hardware::pulsar_validation::{
    run_crazylight_probe, validate_crazylight_polling_write,
};
use razerautopollingrate::hardware::razer_backend::{
    RazerBackend, RazerUsbHandle, RazerUsbProvider, WinUsbDeviceCandidate,
};
use razerautopollingrate::hardware::razer_reports::get_razer_report;
use razerautopollingrate::hardware::runtime::{
    BackendCapabilities, BackendError, DeviceRuntimeInfo, MouseBackend,
};
use razerautopollingrate::hardware::win_hid::{
    open_feature_handle_with_fallback, FeatureAccessMode, HidCaps, HidDeviceInfo, HidError,
    HidFeatureHandle, HidInputHandle, HidOpenFailure, HidPlatform,
};
use razerautopollingrate::hardware::win_usb_enum::UsbDeviceSummary;

// ============================================================================
// rates.test.js & devices.test.js
// ============================================================================

#[test]
fn rate_mapping_and_8k_compatibility_gating() {
    let fallback = resolve_supported_polling_rate(8000, false);
    assert_eq!(fallback.rate, Some(4000));
    assert!(!fallback.supported);
    assert!(fallback
        .warning
        .as_deref()
        .unwrap()
        .contains("8000 Hz is not supported"));

    let ok_8k = resolve_supported_polling_rate(8000, true);
    assert_eq!(ok_8k.rate, Some(8000));
    assert!(ok_8k.supported);
    assert!(ok_8k.warning.is_none());

    assert_eq!(parse_polling_rate("3333"), None);
    assert!(get_report_byte_for_rate_str("3333").is_err());

    let expected = [
        (125, 0x40),
        (250, 0x20),
        (500, 0x10),
        (1000, 0x08),
        (2000, 0x04),
        (4000, 0x02),
        (8000, 0x01),
    ];
    for (hz, byte) in expected {
        assert_eq!(get_report_byte_for_rate(hz).unwrap(), byte);
    }
}

#[test]
fn razer_device_specs_preserve_deathadder_v4_and_viper_v4_interfaces() {
    for pid in [0x00BE, 0x00BF] {
        let spec = razer_device_spec(pid).unwrap();
        assert_eq!(spec.model, RazerModel::DeathAdderV4Pro);
        assert!(spec.is_8k_compatible);
        assert_eq!(spec.interface_index, 0x00);
    }
    for pid in [0x00E5, 0x00E6] {
        let spec = razer_device_spec(pid).unwrap();
        assert_eq!(spec.model, RazerModel::ViperV4Pro);
        assert!(spec.is_8k_compatible);
        assert_eq!(spec.interface_index, 0x03);
    }
}

// ============================================================================
// Mock HID & WinUSB infrastructure
// ============================================================================

struct MockHidState {
    devices: Vec<HidDeviceInfo>,
    caps: HashMap<String, HidCaps>,
    caps_inspect_count: usize,
    feature_replies: VecDeque<Vec<u8>>,
    feature_sends: Vec<Vec<u8>>,
    feature_opens: usize,
    feature_closes: usize,
    input_replies: VecDeque<Vec<u8>>,
    output_sends: Vec<(String, Vec<u8>)>,
    opened_paths: Vec<String>,
    fail_feature_open_paths: HashSet<String>,
}

impl MockHidState {
    fn new() -> Self {
        Self {
            devices: Vec::new(),
            caps: HashMap::new(),
            caps_inspect_count: 0,
            feature_replies: VecDeque::new(),
            feature_sends: Vec::new(),
            feature_opens: 0,
            feature_closes: 0,
            input_replies: VecDeque::new(),
            output_sends: Vec::new(),
            opened_paths: Vec::new(),
            fail_feature_open_paths: HashSet::new(),
        }
    }
}

struct MockHidPlatform {
    state: Arc<Mutex<MockHidState>>,
}

impl MockHidPlatform {
    fn new(state: Arc<Mutex<MockHidState>>) -> Self {
        Self { state }
    }
}

struct MockFeatureHandle {
    state: Arc<Mutex<MockHidState>>,
}

impl HidFeatureHandle for MockFeatureHandle {
    fn send_feature_report(&mut self, data: &[u8]) -> Result<usize, HidError> {
        let mut s = self.state.lock().unwrap();
        s.feature_sends.push(data.to_vec());
        Ok(data.len())
    }

    fn get_feature_report(&mut self, _report_id: u8, _len: usize) -> Result<Vec<u8>, HidError> {
        let mut s = self.state.lock().unwrap();
        s.feature_replies
            .pop_front()
            .ok_or_else(|| HidError::Message("No mock feature reply queued".to_string()))
    }

    fn close(&mut self) {
        self.state.lock().unwrap().feature_closes += 1;
    }
}

struct MockInputHandle {
    state: Arc<Mutex<MockHidState>>,
}

impl HidInputHandle for MockInputHandle {
    fn read_timeout(&mut self, buf: &mut [u8], _timeout_ms: u32) -> Result<usize, HidError> {
        let mut s = self.state.lock().unwrap();
        let reply = s.input_replies.pop_front().ok_or(HidError::Timeout(2000))?;
        let n = reply.len().min(buf.len());
        buf[..n].copy_from_slice(&reply[..n]);
        Ok(n)
    }

    fn close(&mut self) {}
}

impl HidPlatform for MockHidPlatform {
    fn enumerate(&self, vendor_id: u16, product_id: u16) -> Result<Vec<HidDeviceInfo>, HidError> {
        let s = self.state.lock().unwrap();
        Ok(s.devices
            .iter()
            .filter(|d| {
                (vendor_id == 0 || d.vendor_id == vendor_id)
                    && (product_id == 0 || d.product_id == product_id)
            })
            .cloned()
            .collect())
    }

    fn inspect_caps(&self, path: &str) -> Result<HidCaps, HidError> {
        let mut s = self.state.lock().unwrap();
        s.caps_inspect_count += 1;
        s.caps
            .get(path)
            .copied()
            .ok_or_else(|| HidError::Message(format!("No caps for {path}")))
    }

    fn open_input(&self, path: &str) -> Result<Box<dyn HidInputHandle>, HidError> {
        self.state
            .lock()
            .unwrap()
            .opened_paths
            .push(path.to_string());
        Ok(Box::new(MockInputHandle {
            state: Arc::clone(&self.state),
        }))
    }

    fn send_output_report(&self, path: &str, report: &[u8]) -> Result<(), HidError> {
        self.state
            .lock()
            .unwrap()
            .output_sends
            .push((path.to_string(), report.to_vec()));
        Ok(())
    }

    fn open_feature(&self, path: &str) -> Result<Box<dyn HidFeatureHandle>, HidError> {
        let mut s = self.state.lock().unwrap();
        s.feature_opens += 1;
        s.opened_paths.push(path.to_string());
        if s.fail_feature_open_paths.contains(path) {
            return Err(HidError::Message(format!(
                "CreateFileW({path}) failed: Access is denied"
            )));
        }
        Ok(Box::new(MockFeatureHandle {
            state: Arc::clone(&self.state),
        }))
    }

    fn close_all_output_handles(&self) {}
}

struct MockUsbState {
    candidates: Vec<WinUsbDeviceCandidate>,
    replies: VecDeque<Vec<u8>>,
    outs: Vec<(u8, u16, u16, Vec<u8>)>,
    opens: usize,
    claimed_ifaces: Vec<u8>,
}

struct MockUsbProvider {
    state: Arc<Mutex<MockUsbState>>,
}

struct MockUsbHandle {
    state: Arc<Mutex<MockUsbState>>,
}

impl RazerUsbHandle for MockUsbHandle {
    fn open_and_claim(&mut self, interface_index: u8) -> Result<(), BackendError> {
        let mut s = self.state.lock().unwrap();
        s.opens += 1;
        s.claimed_ifaces.push(interface_index);
        Ok(())
    }

    fn control_out(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        data: &[u8],
    ) -> Result<(), BackendError> {
        self.state
            .lock()
            .unwrap()
            .outs
            .push((request, value, index, data.to_vec()));
        Ok(())
    }

    fn control_in(
        &mut self,
        _request: u8,
        _value: u16,
        _index: u16,
        _length: usize,
    ) -> Result<Vec<u8>, BackendError> {
        self.state
            .lock()
            .unwrap()
            .replies
            .pop_front()
            .ok_or_else(|| BackendError::Transport("No USB reply".to_string()))
    }

    fn release_and_close(&mut self) {}
}

impl RazerUsbProvider for MockUsbProvider {
    fn discover_candidates(&self) -> Result<Vec<WinUsbDeviceCandidate>, BackendError> {
        Ok(self.state.lock().unwrap().candidates.clone())
    }

    fn open_candidate(
        &self,
        _candidate: &WinUsbDeviceCandidate,
    ) -> Result<Box<dyn RazerUsbHandle>, BackendError> {
        Ok(Box::new(MockUsbHandle {
            state: Arc::clone(&self.state),
        }))
    }
}

fn razer_hid_reply(rate_byte: u8) -> Vec<u8> {
    let mut r = vec![0u8; 91];
    r[0] = 0x00;
    r[10] = rate_byte; // byte 9 of 90-byte Razer payload after leading Report ID 0x00
    r
}

fn razer_usb_reply(rate_byte: u8) -> Vec<u8> {
    let mut r = vec![0u8; 90];
    r[9] = rate_byte;
    r
}

fn nordic_reply(cmd: u8, addr: u16, len: u8, payload: &[u8]) -> Vec<u8> {
    let mut pkt = [0u8; REPORT_SIZE];
    pkt[0] = REPORT_ID;
    pkt[1] = cmd;
    pkt[3] = (addr >> 8) as u8;
    pkt[4] = (addr & 0xFF) as u8;
    pkt[5] = len;
    pkt[6..6 + payload.len()].copy_from_slice(payload);
    pkt[16] = calculate_checksum(&pkt);
    pkt.to_vec()
}

// ============================================================================
// razerBackend.test.js (11 behavioral tests)
// ============================================================================

#[test]
fn windows_razer_uses_hid_feature_reports_and_two_stage_write_readback() {
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        s.devices.push(HidDeviceInfo {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00E5,
            path: r"\\?\hid#vid_1532&pid_00e5&mi_03#1".into(),
            interface: Some(3),
            usage_page: 0xFF00,
            usage: 1,
            serial_number: Some("B".into()),
            product_name: Some("Razer Viper V4 Pro".into()),
        });
        s.caps.insert(
            r"\\?\hid#vid_1532&pid_00e5&mi_03#1".into(),
            HidCaps {
                usage_page: 0xFF00,
                usage: 1,
                input_report_byte_length: 0,
                output_report_byte_length: 0,
                feature_report_byte_length: 91,
            },
        );
        // 1) get_polling_rate -> 4000 Hz (0x02)
        s.feature_replies.push_back(razer_hid_reply(0x02));
        // 2) set_polling_rate(4000): stage 1 reply, stage 2 reply, readback reply
        s.feature_replies.push_back(razer_hid_reply(0x02));
        s.feature_replies.push_back(razer_hid_reply(0x02));
        s.feature_replies.push_back(razer_hid_reply(0x02));
    }

    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let mut backend =
        RazerBackend::new(&hid, None, Some(0x00E5), Some("B".into())).with_delay_ms(0);
    backend.discover().unwrap();
    backend.open().unwrap();
    assert_eq!(backend.interface_number(), Some(3));
    assert_eq!(backend.get_polling_rate().unwrap(), 4000);
    assert_eq!(backend.set_polling_rate(4000).unwrap(), 4000);
    backend.close();
    assert!(backend.is_8k_compatible()); // retained across close

    let s = hid_state.lock().unwrap();
    assert_eq!(s.feature_sends.len(), 4);
    assert_eq!(s.feature_sends[0][0], 0x00);
    assert_eq!(
        &s.feature_sends[0][1..9],
        &[0x00, 0x1F, 0x00, 0x00, 0x00, 0x01, 0x00, 0xC0]
    );
    // Stage 1: arg0 = 0, arg1 = 0x02
    assert_eq!(s.feature_sends[1][9], 0x00);
    assert_eq!(s.feature_sends[1][10], 0x02);
    // Stage 2: arg0 = 1, arg1 = 0x02
    assert_eq!(s.feature_sends[2][9], 0x01);
    assert_eq!(s.feature_sends[2][10], 0x02);
    assert_eq!(s.feature_closes, 1);
}

#[test]
fn windows_razer_selects_exact_product_serial_interface_and_rejects_short_replies() {
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        for (pid, iface, serial, path) in [
            (0x00E5, 0, "B", "wrong-iface"),
            (0x00E5, 3, "A", "wrong-serial"),
            (0x00BE, 0, "B", "wrong-pid"),
            (0x00E5, 3, "B", "exact-match"),
        ] {
            s.devices.push(HidDeviceInfo {
                vendor_id: RAZER_VENDOR_ID,
                product_id: pid,
                path: path.into(),
                interface: Some(iface),
                usage_page: 0xFF00,
                usage: 1,
                serial_number: Some(serial.into()),
                product_name: None,
            });
            s.caps.insert(
                path.into(),
                HidCaps {
                    usage_page: 0xFF00,
                    usage: 1,
                    feature_report_byte_length: 91,
                    ..Default::default()
                },
            );
        }
        // 3 short replies exhaust retries
        s.feature_replies.push_back(vec![0u8; 5]);
        s.feature_replies.push_back(vec![0u8; 5]);
        s.feature_replies.push_back(vec![0u8; 5]);
        // After reopen, valid 1000 Hz reply
        s.feature_replies.push_back(razer_hid_reply(0x08));
    }

    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let mut backend =
        RazerBackend::new(&hid, None, Some(0x00E5), Some("B".into())).with_delay_ms(0);
    backend.discover().unwrap();
    assert_eq!(backend.device_info().path.as_deref(), Some("exact-match"));
    backend.open().unwrap();
    let err = backend.get_polling_rate().unwrap_err().to_string();
    assert!(err.to_ascii_lowercase().contains("short"));
    backend.close();

    backend.discover().unwrap();
    backend.open().unwrap();
    assert_eq!(backend.get_polling_rate().unwrap(), 1000);
    backend.close();

    let s = hid_state.lock().unwrap();
    assert_eq!(s.feature_opens, 2);
    assert_eq!(s.feature_closes, 2);
}

#[test]
fn windows_razer_falls_back_to_winusb_and_prioritizes_exact_winusb_serial_and_retries() {
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        s.devices.push(HidDeviceInfo {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00E5,
            path: "hid-serial-A".into(),
            interface: Some(3),
            usage_page: 0xFF00,
            usage: 1,
            serial_number: Some("A".into()),
            product_name: None,
        });
        s.caps.insert(
            "hid-serial-A".into(),
            HidCaps {
                usage_page: 0xFF00,
                feature_report_byte_length: 91,
                ..Default::default()
            },
        );
    }

    let usb_state = Arc::new(Mutex::new(MockUsbState {
        candidates: vec![WinUsbDeviceCandidate {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00E5,
            serial_number: Some("B".into()),
            product_name: Some("Viper V4 Pro WinUSB".into()),
            interface_index: 3,
        }],
        replies: VecDeque::from(vec![vec![0u8; 4], razer_usb_reply(0x08)]),
        outs: Vec::new(),
        opens: 0,
        claimed_ifaces: Vec::new(),
    }));

    let diags = Arc::new(Mutex::new(Vec::new()));
    let diags_cb = Arc::clone(&diags);

    let hid = MockHidPlatform::new(hid_state);
    let usb = MockUsbProvider {
        state: Arc::clone(&usb_state),
    };
    let mut backend = RazerBackend::new(&hid, Some(&usb), Some(0x00E5), Some("B".into()))
        .with_delay_ms(0)
        .with_diagnostic_cb(move |ev, details| {
            diags_cb.lock().unwrap().push((ev.to_string(), details));
        });

    backend.discover().unwrap();
    backend.open().unwrap();
    assert_eq!(backend.get_polling_rate().unwrap(), 1000);
    backend.close();

    let u = usb_state.lock().unwrap();
    assert_eq!(u.opens, 1); // retried without reopening!
    assert_eq!(u.claimed_ifaces, vec![3]);
    assert_eq!(u.outs.len(), 2);
    assert_eq!(u.outs[0].0, 0x09);
    assert_eq!(u.outs[0].1, 0x0300);
    assert_eq!(u.outs[0].2, 0x03);
    assert_eq!(
        u.outs[0].3,
        get_razer_report(0x1F, 0x00, 0xC0, 0x01, 0x00, 0x00)
    );

    let d = diags.lock().unwrap();
    assert_eq!(d.len(), 2);
    assert_eq!(d[0].0, "razer_device_selected");
    assert_eq!(
        d[0].1.get("transport").and_then(|v| v.as_str()),
        Some("winusb")
    );
    assert_eq!(d[1].0, "polling_rate_query_attempt_failed");
}

// ============================================================================
// pulsarCrazyLightProtocol.test.js (10 tests)
// ============================================================================

#[test]
fn pulsar_protocol_captured_battery_status_and_validation() {
    // Exact captured wired bytes
    let wired_rx = [8, 4, 0, 0, 0, 2, 95, 1, 16, 76, 0, 0, 0, 0, 0, 0, 139];
    let wired = parse_battery_reply(&wired_rx).unwrap();
    assert_eq!(wired.battery_percent, 95);
    assert!(wired.charging);
    assert_eq!(wired.voltage_mv, Some(4172));

    // Exact captured wireless bytes
    let wireless_rx = [8, 4, 0, 0, 0, 2, 95, 0, 15, 252, 0, 0, 0, 0, 0, 0, 221];
    let wireless = parse_battery_reply(&wireless_rx).unwrap();
    assert_eq!(wireless.battery_percent, 95);
    assert!(!wireless.charging);
    assert_eq!(wireless.voltage_mv, Some(4092));

    // Exact captured status bytes -> batteryId '1bcbc4'
    let status_rx = [8, 3, 0, 0, 0, 1, 1, 196, 203, 27, 0, 0, 0, 0, 0, 0, 158];
    let st = parse_device_status_reply(&status_rx).unwrap();
    assert!(st.online);
    assert_eq!(st.battery_id.as_deref(), Some("1bcbc4"));

    // Sentinel voltage 0xFFFF -> voltage_mv None
    let mut sentinel = [0u8; 17];
    sentinel[0] = 0x08;
    sentinel[1] = 0x04;
    sentinel[5] = 2;
    sentinel[6] = 50;
    sentinel[7] = 0;
    sentinel[8] = 0xFF;
    sentinel[9] = 0xFF;
    sentinel[16] = calculate_checksum(&sentinel);
    assert_eq!(parse_battery_reply(&sentinel).unwrap().voltage_mv, None);

    // Invalid ranges / tampered checksum
    let mut bad = wired_rx;
    bad[6] = 101;
    bad[16] = calculate_checksum(&bad);
    assert!(parse_battery_reply(&bad).is_err());

    let mut bad_crc = wired_rx;
    bad_crc[16] ^= 0xFF;
    assert!(parse_battery_reply(&bad_crc).is_err());
}

#[test]
fn pulsar_protocol_packets_polling_table_and_malformed_rejections() {
    let cmd = build_command_packet(CMD_GET_ACTIVE_PROFILE);
    assert_eq!(cmd.len(), 17);
    assert_eq!(cmd[0], 0x08);
    assert_eq!(cmd[1], 0x0E);
    assert_eq!(cmd[16], calculate_checksum(&cmd));

    let rd = build_memory_read_packet(0x1234, 3).unwrap();
    assert_eq!(rd[1], 0x08);
    assert_eq!(rd[3], 0x12);
    assert_eq!(rd[4], 0x34);
    assert_eq!(rd[5], 0x03);

    let wr = build_memory_write_packet(0x1234, &[0x40, 0x15]).unwrap();
    assert_eq!(wr[1], 0x07);
    assert_eq!(wr[5], 0x02);
    assert_eq!(&wr[6..8], &[0x40, 0x15]);

    for (hz, code) in [
        (125, 0x08),
        (250, 0x04),
        (500, 0x02),
        (1000, 0x01),
        (2000, 0x10),
        (4000, 0x20),
        (8000, 0x40),
    ] {
        assert_eq!(encode_polling_rate(hz), Some(code));
        assert_eq!(decode_polling_rate(code), Some(hz));
    }
    assert_eq!(encode_polling_rate(1234), None);
    assert_eq!(decode_polling_rate(0x7F), None);

    let prof_rx = nordic_reply(CMD_GET_ACTIVE_PROFILE, 0, 1, &[2]);
    assert_eq!(parse_active_profile_reply(&prof_rx).unwrap(), 3);

    let mem_rx = nordic_reply(CMD_READ_MEMORY, 0x0000, 2, &[0x40, 0x15]);
    assert_eq!(
        parse_memory_read_reply(&mem_rx, 0x0000, 2).unwrap(),
        vec![0x40, 0x15]
    );
    assert!(parse_memory_read_reply(&mem_rx, 0x1234, 2).is_err());
    assert!(parse_memory_read_reply(&[0u8; 4], 0x0000, 1).is_err());
}

// ============================================================================
// pulsarCrazyLightHid.test.js (7 tests) & pulsarCrazyLightBackend.test.js (14 tests)
// ============================================================================

#[test]
fn pulsar_hid_selects_by_17byte_caps_caches_independently_and_logs_once_per_path() {
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        for pid in [CRAZYLIGHT_WIRELESS_PID, CRAZYLIGHT_WIRED_8K_PID] {
            s.devices.push(HidDeviceInfo {
                vendor_id: CRAZYLIGHT_VENDOR_ID,
                product_id: pid,
                path: format!("if0-{pid:04x}"),
                interface: Some(0),
                usage_page: 0x01,
                usage: 0x02,
                serial_number: None,
                product_name: None,
            });
            s.devices.push(HidDeviceInfo {
                vendor_id: CRAZYLIGHT_VENDOR_ID,
                product_id: pid,
                path: format!("consumer-{pid:04x}"),
                interface: Some(1),
                usage_page: 0x0C,
                usage: 0x01,
                serial_number: None,
                product_name: None,
            });
            s.devices.push(HidDeviceInfo {
                vendor_id: CRAZYLIGHT_VENDOR_ID,
                product_id: pid,
                path: format!("vendor-{pid:04x}"),
                interface: Some(1),
                usage_page: 0xFF05,
                usage: 0x00,
                serial_number: None,
                product_name: None,
            });
            s.caps.insert(
                format!("consumer-{pid:04x}"),
                HidCaps {
                    usage_page: 0x0C,
                    usage: 0x01,
                    input_report_byte_length: 17,
                    output_report_byte_length: 17,
                    feature_report_byte_length: 0,
                },
            );
            s.caps.insert(
                format!("vendor-{pid:04x}"),
                HidCaps {
                    usage_page: 0xFF05,
                    usage: 0x00,
                    input_report_byte_length: 8,
                    output_report_byte_length: 0,
                    feature_report_byte_length: 0,
                },
            );
        }
    }

    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let cache = Arc::new(CrazyLightDiscoveryCache::new());
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));

    // Unsupported PID rejected
    assert!(
        PulsarCrazyLightBackend::new(&hid, Arc::clone(&cache), Some(0x3525), None, false).is_err()
    );

    // Pass 1 & 2 across both PIDs
    for _ in 0..2 {
        for pid in [CRAZYLIGHT_WIRELESS_PID, CRAZYLIGHT_WIRED_8K_PID] {
            let logs_cb = Arc::clone(&logs);
            let mut b =
                PulsarCrazyLightBackend::new(&hid, Arc::clone(&cache), Some(pid), None, false)
                    .unwrap()
                    .with_logger(move |msg, _| logs_cb.lock().unwrap().push(msg.to_string()));
            b.discover().unwrap();
            assert_eq!(
                b.device_info().path.as_deref(),
                Some(format!("consumer-{pid:04x}").as_str())
            );
        }
    }

    assert_eq!(cache.len(), 2);
    // 2 interface-1 collections inspected per PID on pass 1, 0 on pass 2!
    assert_eq!(hid_state.lock().unwrap().caps_inspect_count, 4);
    assert_eq!(logs.lock().unwrap().len(), 2); // logged once per PID path!
}

#[test]
fn pulsar_wired_clamping_read_only_offline_battery_stale_skip_and_turbo_writes() {
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        for pid in [
            CRAZYLIGHT_WIRED_1K_PID,
            CRAZYLIGHT_WIRED_8K_PID,
            CRAZYLIGHT_WIRELESS_PID,
        ] {
            let p = format!("col05-{pid:04x}");
            s.devices.push(HidDeviceInfo {
                vendor_id: CRAZYLIGHT_VENDOR_ID,
                product_id: pid,
                path: p.clone(),
                interface: Some(1),
                usage_page: 0xFF05,
                usage: 0x01,
                serial_number: None,
                product_name: None,
            });
            s.caps.insert(
                p,
                HidCaps {
                    usage_page: 0xFF05,
                    usage: 0x01,
                    input_report_byte_length: 17,
                    output_report_byte_length: 17,
                    feature_report_byte_length: 0,
                },
            );
        }
    }
    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let cache = Arc::new(CrazyLightDiscoveryCache::new());

    // 1. Wired 0x3414 clamps 4000 (0x20) -> 1000 Hz, refuses writes even if requested
    {
        let mut s = hid_state.lock().unwrap();
        s.input_replies.push_back(nordic_reply(
            CMD_READ_MEMORY,
            0x0000,
            2,
            &[0x20, value_complement(0x20)],
        ));
    }
    let mut wired_1k = PulsarCrazyLightBackend::new(
        &hid,
        Arc::clone(&cache),
        Some(CRAZYLIGHT_WIRED_1K_PID),
        None,
        true,
    )
    .unwrap();
    assert_eq!(wired_1k.connection(), Some(ConnectionKind::Wired));
    assert!(!wired_1k.can_write());
    assert!(!wired_1k.capabilities().turbo_mode);
    wired_1k.discover().unwrap();
    wired_1k.open().unwrap();
    assert_eq!(wired_1k.get_polling_rate().unwrap(), 1000);
    assert!(wired_1k.set_polling_rate(1000).is_err());
    assert!(wired_1k.set_turbo_mode(true, 1).is_err());
    wired_1k.close();

    // 2. Wired 0x3524 preserves 4000 Hz, skips unsolicited 0x0A during battery read
    {
        let mut s = hid_state.lock().unwrap();
        s.input_replies.push_back(nordic_reply(
            CMD_READ_MEMORY,
            0x0000,
            2,
            &[0x20, value_complement(0x20)],
        ));
        s.input_replies.push_back(nordic_reply(0x0A, 0, 1, &[0])); // stale unsolicited!
        s.input_replies.push_back(vec![
            8, 3, 0, 0, 0, 1, 1, 196, 203, 27, 0, 0, 0, 0, 0, 0, 158,
        ]);
        s.input_replies
            .push_back(vec![8, 4, 0, 0, 0, 2, 95, 1, 16, 76, 0, 0, 0, 0, 0, 0, 139]);
    }
    let mut wired_8k = PulsarCrazyLightBackend::new(
        &hid,
        Arc::clone(&cache),
        Some(CRAZYLIGHT_WIRED_8K_PID),
        None,
        true,
    )
    .unwrap();
    wired_8k.discover().unwrap();
    wired_8k.open().unwrap();
    assert_eq!(wired_8k.get_polling_rate().unwrap(), 4000);
    let batt = wired_8k.get_battery_status().unwrap();
    assert_eq!(batt.battery_percent, 95);
    assert!(batt.charging);
    assert_eq!(batt.battery_id.as_deref(), Some("1bcbc4"));
    wired_8k.close();

    // 3. Wireless 0x5406: offline aborts battery without sending CMD_GET_BATTERY;
    //    write rate sends [0x40, 0x15]; Turbo writes B5/B6 [1, 0x54] with profile check!
    {
        let mut s = hid_state.lock().unwrap();
        s.output_sends.clear();
        // Offline status
        s.input_replies
            .push_back(nordic_reply(CMD_GET_DEVICE_STATUS, 0, 1, &[0]));
        // set_polling_rate(8000): write ACK + readback 0x40
        s.input_replies
            .push_back(nordic_reply(CMD_WRITE_MEMORY, 0x0000, 2, &[0x40, 0x15]));
        s.input_replies.push_back(nordic_reply(
            CMD_READ_MEMORY,
            0x0000,
            2,
            &[0x40, value_complement(0x40)],
        ));
        // set_turbo_mode(true, 1): profile=0(1), write ACK, readback [1,0x54], profile=0(1)
        s.input_replies
            .push_back(nordic_reply(CMD_GET_ACTIVE_PROFILE, 0, 1, &[0]));
        s.input_replies
            .push_back(nordic_reply(CMD_WRITE_MEMORY, 0x00B5, 2, &[1, 0x54]));
        s.input_replies
            .push_back(nordic_reply(CMD_READ_MEMORY, 0x00B5, 2, &[1, 0x54]));
        s.input_replies
            .push_back(nordic_reply(CMD_GET_ACTIVE_PROFILE, 0, 1, &[0]));
    }
    let mut wireless = PulsarCrazyLightBackend::new(
        &hid,
        Arc::clone(&cache),
        Some(CRAZYLIGHT_WIRELESS_PID),
        None,
        true,
    )
    .unwrap();
    wireless.discover().unwrap();
    wireless.open().unwrap();
    assert!(wireless.get_battery_status().is_err());
    assert_eq!(wireless.set_polling_rate(8000).unwrap(), 8000);
    assert!(wireless.set_turbo_mode(true, 1).unwrap());
    wireless.close();

    let s = hid_state.lock().unwrap();
    // Confirm offline aborted before sending CMD_GET_BATTERY (0x04)
    assert!(!s
        .output_sends
        .iter()
        .any(|(_, pkt)| pkt[1] == CMD_GET_BATTERY));
    // Confirm rate write payload [0x40, 0x15]
    let rate_wr = s
        .output_sends
        .iter()
        .find(|(_, pkt)| pkt[1] == CMD_WRITE_MEMORY && pkt[4] == 0x00)
        .unwrap();
    assert_eq!(&rate_wr.1[6..8], &[0x40, value_complement(0x40)]);
    // Confirm Turbo write payload at 0x00B5 [0x01, 0x54]
    let turbo_wr = s
        .output_sends
        .iter()
        .find(|(_, pkt)| pkt[1] == CMD_WRITE_MEMORY && pkt[4] == 0xB5)
        .unwrap();
    assert_eq!(&turbo_wr.1[6..8], &[0x01, 0x54]);
}

// ============================================================================
// pulsarDiscovery.test.js, pulsarStartupProbe.test.js, pulsarWriteValidation.test.js
// ============================================================================

#[test]
fn discovery_separates_known_crazylight_unknown_pulsar_and_prefers_razer() {
    let devices = vec![
        UsbDeviceSummary {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00E5,
            serial_number: None,
        },
        UsbDeviceSummary {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            serial_number: None,
        },
        UsbDeviceSummary {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: 0x9999,
            serial_number: None,
        },
        UsbDeviceSummary {
            vendor_id: 0x1234,
            product_id: 0xABCD,
            serial_number: None,
        },
    ];
    let summary = DiscoverySummary::classify(&devices);
    assert_eq!(summary.supported_razer.len(), 1);
    assert_eq!(summary.known_crazylight.len(), 1);
    assert_eq!(summary.unknown_pulsar.len(), 1);
    assert_eq!(
        summary.choose_preferred_mouse_path(),
        Some(MouseBackendKind::Razer)
    );

    let unknown_only = DiscoverySummary::classify(&[UsbDeviceSummary {
        vendor_id: CRAZYLIGHT_VENDOR_ID,
        product_id: 0x8888,
        serial_number: None,
    }]);
    assert_eq!(unknown_only.choose_preferred_mouse_path(), None);
}

struct FakeValidationBackend {
    profiles: VecDeque<u8>,
    rate: u32,
    writes: Vec<u32>,
    fail_first_write: bool,
    fail_second_write: bool,
    closed: bool,
    info: DeviceRuntimeInfo,
}

impl MouseBackend for FakeValidationBackend {
    fn id(&self) -> &'static str {
        "pulsar-x2-crazylight"
    }
    fn name(&self) -> Option<&str> {
        Some("CrazyLight")
    }
    fn connection(&self) -> Option<ConnectionKind> {
        Some(ConnectionKind::Wireless)
    }
    fn can_write(&self) -> bool {
        true
    }
    fn supported_rates(&self) -> &[u32] {
        &[125, 250, 500, 1000, 2000, 4000, 8000]
    }
    fn is_8k_compatible(&self) -> bool {
        true
    }
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            turbo_mode: true,
            battery: true,
        }
    }
    fn device_info(&self) -> &DeviceRuntimeInfo {
        &self.info
    }
    fn discover(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn open(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn close(&mut self) {
        self.closed = true;
    }
    fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
        Ok(self.rate)
    }
    fn set_polling_rate(&mut self, rate: u32) -> Result<u32, BackendError> {
        let idx = self.writes.len();
        self.writes.push(rate);
        if idx == 0 && self.fail_first_write {
            return Err(BackendError::Transport(
                "target write failed after send".into(),
            ));
        }
        if idx == 1 && self.fail_second_write {
            return Err(BackendError::Transport("restore write failed".into()));
        }
        self.rate = rate;
        Ok(rate)
    }
    fn get_active_profile(&mut self) -> Result<u8, BackendError> {
        Ok(self.profiles.pop_front().unwrap_or(1))
    }
}

#[test]
fn startup_probe_skips_unknown_and_probes_validated_crazylight() {
    let mut logs = Vec::new();
    let unknown = run_crazylight_probe(
        &[UsbDeviceSummary {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: 0x7777,
            serial_number: None,
        }],
        |_, _| panic!("must never construct backend for unknown PID"),
        |l| logs.push(l.to_string()),
    );
    assert!(unknown.probe.is_none());
    assert_eq!(unknown.unknown_pulsar.len(), 1);
    assert!(logs.iter().any(|l| l.contains("3710:7777")));

    let known = run_crazylight_probe(
        &[UsbDeviceSummary {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            serial_number: None,
        }],
        |_, _| {
            Ok(Box::new(FakeValidationBackend {
                profiles: VecDeque::from(vec![2]),
                rate: 4000,
                writes: Vec::new(),
                fail_first_write: false,
                fail_second_write: false,
                closed: false,
                info: DeviceRuntimeInfo::default(),
            }))
        },
        |_| {},
    );
    let p = known.probe.unwrap();
    assert_eq!(p.active_profile, 2);
    assert_eq!(p.polling_rate, 4000);
}

#[test]
fn write_validator_restores_on_success_or_error_and_refuses_restore_on_profile_drift() {
    // 1. Success path: 8000 -> 1000 -> restore 8000
    let mut b1 = FakeValidationBackend {
        profiles: VecDeque::from(vec![1, 1, 1, 1]),
        rate: 8000,
        writes: Vec::new(),
        fail_first_write: false,
        fail_second_write: false,
        closed: false,
        info: DeviceRuntimeInfo::default(),
    };
    let ok = validate_crazylight_polling_write(&mut b1, None).unwrap();
    assert_eq!(ok.target_rate, 1000);
    assert_eq!(ok.restored_rate, 8000);
    assert_eq!(b1.writes, vec![1000, 8000]);
    assert!(b1.closed);

    // 2. Target write fails after send -> still restores 8000
    let mut b2 = FakeValidationBackend {
        profiles: VecDeque::from(vec![1, 1, 1]),
        rate: 8000,
        writes: Vec::new(),
        fail_first_write: true,
        fail_second_write: false,
        closed: false,
        info: DeviceRuntimeInfo::default(),
    };
    let err2 = validate_crazylight_polling_write(&mut b2, None).unwrap_err();
    assert!(err2.to_string().contains("target write failed after send"));
    assert_eq!(b2.writes, vec![1000, 8000]);
    assert!(b2.closed);

    // 3. Profile drifts 1 -> 2 and stays 2 -> refuses restore into wrong profile!
    let mut b3 = FakeValidationBackend {
        profiles: VecDeque::from(vec![1, 2, 2]),
        rate: 1000,
        writes: Vec::new(),
        fail_first_write: false,
        fail_second_write: false,
        closed: false,
        info: DeviceRuntimeInfo::default(),
    };
    let err3 = validate_crazylight_polling_write(&mut b3, None)
        .unwrap_err()
        .to_string();
    assert!(err3.to_ascii_lowercase().contains("refusing to restore"));
    assert_eq!(b3.writes, vec![8000]); // second write NOT issued!
    assert!(b3.closed);
}

#[test]
fn pulsar_read_memory_skips_foreign_read_reply_for_different_address() {
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        let path = "col05-5406".to_string();
        s.devices.push(HidDeviceInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            path: path.clone(),
            interface: Some(1),
            usage_page: 0xFF05,
            usage: 0x01,
            serial_number: None,
            product_name: None,
        });
        s.caps.insert(
            path,
            HidCaps {
                usage_page: 0xFF05,
                usage: 0x01,
                input_report_byte_length: 17,
                output_report_byte_length: 17,
                feature_report_byte_length: 0,
            },
        );
        // Foreign CMD_READ_MEMORY reply for address 0x00B5 (e.g. from Bibimbap) arrives first,
        // followed by our actual CMD_READ_MEMORY reply for address 0x0000 (4000 Hz = 0x20).
        s.input_replies
            .push_back(nordic_reply(CMD_READ_MEMORY, 0x00B5, 2, &[0x01, 0x54]));
        s.input_replies.push_back(nordic_reply(
            CMD_READ_MEMORY,
            0x0000,
            2,
            &[0x20, value_complement(0x20)],
        ));
    }

    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let cache = Arc::new(CrazyLightDiscoveryCache::new());
    let mut backend =
        PulsarCrazyLightBackend::new(&hid, cache, Some(CRAZYLIGHT_WIRELESS_PID), None, true)
            .unwrap();
    backend.discover().unwrap();
    backend.open().unwrap();
    assert_eq!(backend.get_polling_rate().unwrap(), 4000);
    backend.close();
}

#[test]
fn pulsar_get_polling_rate_reads_two_bytes_for_bibimbap_sync() {
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        let path = "col05-5406".to_string();
        s.devices.push(HidDeviceInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            path: path.clone(),
            interface: Some(1),
            usage_page: 0xFF05,
            usage: 0x01,
            serial_number: None,
            product_name: None,
        });
        s.caps.insert(
            path,
            HidCaps {
                usage_page: 0xFF05,
                usage: 0x01,
                input_report_byte_length: 17,
                output_report_byte_length: 17,
                feature_report_byte_length: 0,
            },
        );
        // 1) Initial get_polling_rate() -> 125 Hz (0x08)
        s.input_replies.push_back(nordic_reply(
            CMD_READ_MEMORY,
            0x0000,
            2,
            &[0x08, value_complement(0x08)],
        ));
        // 2) set_polling_rate(4000): write ACK + 2-byte readback 4000 Hz (0x20)
        s.input_replies.push_back(nordic_reply(
            CMD_WRITE_MEMORY,
            0x0000,
            2,
            &[0x20, value_complement(0x20)],
        ));
        s.input_replies.push_back(nordic_reply(
            CMD_READ_MEMORY,
            0x0000,
            2,
            &[0x20, value_complement(0x20)],
        ));
    }

    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let cache = Arc::new(CrazyLightDiscoveryCache::new());
    let mut backend =
        PulsarCrazyLightBackend::new(&hid, cache, Some(CRAZYLIGHT_WIRELESS_PID), None, true)
            .unwrap();
    backend.discover().unwrap();
    backend.open().unwrap();
    assert_eq!(backend.get_polling_rate().unwrap(), 125);
    assert_eq!(backend.set_polling_rate(4000).unwrap(), 4000);
    backend.close();

    let s = hid_state.lock().unwrap();
    let rate_reads: Vec<&Vec<u8>> = s
        .output_sends
        .iter()
        .map(|(_, pkt)| pkt)
        .filter(|pkt| pkt[1] == CMD_READ_MEMORY && pkt[3] == 0x00 && pkt[4] == 0x00)
        .collect();
    assert_eq!(rate_reads.len(), 2);
    for pkt in rate_reads {
        assert_eq!(pkt[5], 2, "polling-rate read must request 2 bytes");
    }
}

// ============================================================================
// GitHub Issue #171 regressions: DeathAdder V4 Pro MI_00 feature-handle access,
// multi-collection fallback, non-composite interface 0 matching & diagnostics
// ============================================================================

#[test]
fn win_hid_feature_open_falls_back_to_query_only_on_access_denied_and_sharing_violation() {
    // 1. Read/write succeeds immediately -> single attempt, ReadWrite mode
    let mut attempts = Vec::new();
    let (h, mode) = open_feature_handle_with_fallback(|m| {
        attempts.push(m);
        Ok::<_, HidOpenFailure>(42usize)
    })
    .unwrap();
    assert_eq!(h, 42);
    assert_eq!(mode, FeatureAccessMode::ReadWrite);
    assert_eq!(attempts, vec![FeatureAccessMode::ReadWrite]);

    // 2. OS-exclusive mouse collection denies RW -> falls back to QueryOnly (desired_access = 0)
    let mut attempts = Vec::new();
    let (h, mode) = open_feature_handle_with_fallback(|m| {
        attempts.push(m);
        match m {
            FeatureAccessMode::ReadWrite => Err(HidOpenFailure {
                retry_query_only: true,
                error: HidError::Message("Access is denied (0x80070005)".into()),
            }),
            FeatureAccessMode::QueryOnly => Ok(99usize),
        }
    })
    .unwrap();
    assert_eq!(h, 99);
    assert_eq!(mode, FeatureAccessMode::QueryOnly);
    assert_eq!(
        attempts,
        vec![FeatureAccessMode::ReadWrite, FeatureAccessMode::QueryOnly]
    );

    // 3. Non-access error (e.g. device unplugged / FILE_NOT_FOUND) does NOT retry
    let mut attempts = Vec::new();
    let err = open_feature_handle_with_fallback(|m| {
        attempts.push(m);
        Err::<usize, _>(HidOpenFailure {
            retry_query_only: false,
            error: HidError::Message("The system cannot find the file specified".into()),
        })
    })
    .unwrap_err();
    assert!(err.to_string().contains("cannot find the file"));
    assert_eq!(attempts, vec![FeatureAccessMode::ReadWrite]);

    // 4. Both RW and QueryOnly fail -> error surfaces both details
    let err = open_feature_handle_with_fallback(|m| match m {
        FeatureAccessMode::ReadWrite => Err::<usize, _>(HidOpenFailure {
            retry_query_only: true,
            error: HidError::Message("Access is denied".into()),
        }),
        FeatureAccessMode::QueryOnly => Err(HidOpenFailure {
            retry_query_only: false,
            error: HidError::Message("Device detached".into()),
        }),
    })
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("Access is denied"));
    assert!(msg.contains("Device detached"));
}

#[test]
fn deathadder_v4_pro_wired_and_wireless_hid_mi00_and_multi_collection_fallback() {
    // 1. Both wired (0x00BE) and wireless (0x00BF) DeathAdder V4 Pro expose 91B feature reports
    //    on MI_00 system mouse TLC (UsagePage=0x01, Usage=0x02) or non-composite interface 0.
    for (pid, path, iface) in [
        (
            0x00BEu16,
            r"\\?\hid#vid_1532&pid_00be&mi_00#7&1234&0&0000#{4d1e55b2}",
            Some(0),
        ),
        (
            0x00BFu16,
            r"\\?\hid#vid_1532&pid_00bf#7&5678&0&0000#{4d1e55b2}",
            None,
        ),
    ] {
        let hid_state = Arc::new(Mutex::new(MockHidState::new()));
        {
            let mut s = hid_state.lock().unwrap();
            s.devices.push(HidDeviceInfo {
                vendor_id: RAZER_VENDOR_ID,
                product_id: pid,
                path: path.into(),
                interface: iface,
                usage_page: 0x0001,
                usage: 0x0002,
                serial_number: None,
                product_name: Some("Razer DeathAdder V4 Pro".into()),
            });
            s.caps.insert(
                path.into(),
                HidCaps {
                    usage_page: 0x0001,
                    usage: 0x0002,
                    input_report_byte_length: 8,
                    output_report_byte_length: 0,
                    feature_report_byte_length: 91,
                },
            );
            // Read 4000 Hz, then set 8000 Hz (stage 1, stage 2, readback)
            s.feature_replies.push_back(razer_hid_reply(0x02));
            s.feature_replies.push_back(razer_hid_reply(0x01));
            s.feature_replies.push_back(razer_hid_reply(0x01));
            s.feature_replies.push_back(razer_hid_reply(0x01));
        }

        let diags = Arc::new(Mutex::new(Vec::new()));
        let diags_cb = Arc::clone(&diags);
        let hid = MockHidPlatform::new(Arc::clone(&hid_state));
        let mut backend = RazerBackend::new(&hid, None, Some(pid), None)
            .with_delay_ms(0)
            .with_diagnostic_cb(move |ev, details| {
                diags_cb.lock().unwrap().push((ev.to_string(), details));
            });

        backend.discover().unwrap();
        assert_eq!(backend.interface_number(), Some(0));
        assert_eq!(
            backend.device_info().product_name.as_deref(),
            Some("Razer DeathAdder V4 Pro")
        );
        backend.open().unwrap();
        assert_eq!(backend.get_polling_rate().unwrap(), 4000);
        assert_eq!(backend.set_polling_rate(8000).unwrap(), 8000);
        backend.close();

        let d = diags.lock().unwrap();
        assert!(d.iter().any(|(ev, map)| {
            ev == "razer_device_selected"
                && map.get("transport").and_then(|v| v.as_str()) == Some("hid")
                && map.get("productId").and_then(|v| v.as_u64()) == Some(u64::from(pid))
                && map.get("interfaceNumber").and_then(|v| v.as_u64()) == Some(0)
                && map.get("featureReportLength").and_then(|v| v.as_u64()) == Some(91)
        }));
    }

    // 2. Multi-collection fallback + caps unavailable diagnostic:
    //    MI_00 has broken-caps Col01, vendor Col02 (fails open), and mouse Col03 (succeeds).
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        let bad_caps = r"\\?\hid#vid_1532&pid_00bf&mi_00&col01#1";
        let vendor_fail_open = r"\\?\hid#vid_1532&pid_00bf&mi_00&col02#1";
        let mouse_ok = r"\\?\hid#vid_1532&pid_00bf&mi_00&col03#1";

        for (path, usage_page, usage) in [
            (bad_caps, 0xFF00, 0x01),
            (vendor_fail_open, 0xFF00, 0x02),
            (mouse_ok, 0x0001, 0x02),
        ] {
            s.devices.push(HidDeviceInfo {
                vendor_id: RAZER_VENDOR_ID,
                product_id: 0x00BF,
                path: path.into(),
                interface: Some(0),
                usage_page,
                usage,
                serial_number: Some("DAV4-1".into()),
                product_name: Some("Razer DeathAdder V4 Pro".into()),
            });
        }
        // bad_caps intentionally absent from s.caps -> inspect_caps returns Err
        s.caps.insert(
            vendor_fail_open.into(),
            HidCaps {
                usage_page: 0xFF00,
                usage: 0x02,
                feature_report_byte_length: 91,
                ..Default::default()
            },
        );
        s.caps.insert(
            mouse_ok.into(),
            HidCaps {
                usage_page: 0x0001,
                usage: 0x02,
                feature_report_byte_length: 91,
                ..Default::default()
            },
        );
        s.fail_feature_open_paths.insert(vendor_fail_open.into());
        s.feature_replies.push_back(razer_hid_reply(0x04)); // 2000 Hz
    }

    let diags = Arc::new(Mutex::new(Vec::new()));
    let diags_cb = Arc::clone(&diags);
    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let mut backend = RazerBackend::new(&hid, None, Some(0x00BF), None)
        .with_delay_ms(0)
        .with_diagnostic_cb(move |ev, details| {
            diags_cb.lock().unwrap().push((ev.to_string(), details));
        });

    backend.discover().unwrap();
    backend.open().unwrap();
    assert_eq!(
        backend.device_info().path.as_deref(),
        Some(r"\\?\hid#vid_1532&pid_00bf&mi_00&col03#1")
    );
    assert_eq!(backend.get_polling_rate().unwrap(), 2000);
    backend.close();

    let s = hid_state.lock().unwrap();
    assert_eq!(
        s.opened_paths,
        vec![
            r"\\?\hid#vid_1532&pid_00bf&mi_00&col02#1".to_string(),
            r"\\?\hid#vid_1532&pid_00bf&mi_00&col03#1".to_string(),
        ]
    );
    let d = diags.lock().unwrap();
    assert!(d.iter().any(|(ev, _)| ev == "razer_hid_caps_unavailable"));
    assert!(d.iter().any(|(ev, map)| {
        ev == "razer_device_selected"
            && map.get("candidateCount").and_then(|v| v.as_u64()) == Some(2)
    }));
}

#[test]
fn all_supported_razer_models_discover_open_and_switch_over_hid_feature_reports() {
    assert_eq!(RAZER_DONGLES.len(), 9);
    for spec in RAZER_DONGLES {
        let expected_iface = if matches!(spec.product_id, 0x00E5 | 0x00E6) {
            0x03u8
        } else {
            0x00u8
        };
        assert_eq!(spec.interface_index, expected_iface);

        let hid_state = Arc::new(Mutex::new(MockHidState::new()));
        let wrong_iface = if spec.interface_index == 0 { 1u8 } else { 0u8 };
        let good_path = format!(
            r"\\?\hid#vid_1532&pid_{:04x}&mi_{:02x}#7&1234&0&0000#{{4d1e55b2}}",
            spec.product_id, spec.interface_index
        );
        let wrong_path = format!(
            r"\\?\hid#vid_1532&pid_{:04x}&mi_{:02x}#7&1234&0&0000#{{4d1e55b2}}",
            spec.product_id, wrong_iface
        );
        let (usage_page, usage) = if spec.interface_index == 0 {
            (0x0001u16, 0x0002u16) // OS-exclusive system mouse collection on MI_00
        } else {
            (0xFF00u16, 0x0001u16) // Vendor collection on MI_03 (Viper V4 Pro)
        };

        {
            let mut s = hid_state.lock().unwrap();
            // Wrong interface distractor with 91B feature report must be ignored
            s.devices.push(HidDeviceInfo {
                vendor_id: RAZER_VENDOR_ID,
                product_id: spec.product_id,
                path: wrong_path.clone(),
                interface: None, // exercise &mi_XX path parsing
                usage_page: 0xFF00,
                usage: 0x0001,
                serial_number: None,
                product_name: Some(spec.name.into()),
            });
            s.caps.insert(
                wrong_path,
                HidCaps {
                    usage_page: 0xFF00,
                    usage: 0x0001,
                    feature_report_byte_length: 91,
                    ..Default::default()
                },
            );
            // Target control interface
            s.devices.push(HidDeviceInfo {
                vendor_id: RAZER_VENDOR_ID,
                product_id: spec.product_id,
                path: good_path.clone(),
                interface: None, // exercise &mi_XX path parsing
                usage_page,
                usage,
                serial_number: None,
                product_name: Some(spec.name.into()),
            });
            s.caps.insert(
                good_path.clone(),
                HidCaps {
                    usage_page,
                    usage,
                    feature_report_byte_length: 91,
                    ..Default::default()
                },
            );
            // Read 4000 Hz, then set 8000 Hz (stage 1, stage 2, readback)
            s.feature_replies.push_back(razer_hid_reply(0x02));
            s.feature_replies.push_back(razer_hid_reply(0x01));
            s.feature_replies.push_back(razer_hid_reply(0x01));
            s.feature_replies.push_back(razer_hid_reply(0x01));
        }

        let hid = MockHidPlatform::new(Arc::clone(&hid_state));
        let mut backend =
            RazerBackend::new(&hid, None, Some(spec.product_id), None).with_delay_ms(0);
        backend.discover().unwrap();
        assert_eq!(backend.interface_number(), Some(spec.interface_index));
        assert_eq!(
            backend.device_info().path.as_deref(),
            Some(good_path.as_str())
        );
        assert_eq!(backend.is_8k_compatible(), spec.is_8k_compatible);
        backend.open().unwrap();
        assert_eq!(backend.get_polling_rate().unwrap(), 4000);
        assert_eq!(backend.set_polling_rate(8000).unwrap(), 8000);
        backend.close();

        let s = hid_state.lock().unwrap();
        assert_eq!(s.opened_paths, vec![good_path]);
        assert_eq!(s.feature_sends.len(), 4);
        assert!(s
            .feature_sends
            .iter()
            .all(|pkt| pkt.len() == 91 && pkt[0] == 0x00));
    }
}

#[test]
fn preferred_razer_product_id_never_hijacks_other_razer_hid_and_allows_winusb_fallback() {
    // Dock Pro (0x00A4) is present on HID, while preferred Viper V3 Pro (0x00C1) is WinUSB-bound.
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    {
        let mut s = hid_state.lock().unwrap();
        let dock_path = r"\\?\hid#vid_1532&pid_00a4&mi_00#7&1&0&0000#{4d1e55b2}";
        s.devices.push(HidDeviceInfo {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00A4,
            path: dock_path.into(),
            interface: Some(0),
            usage_page: 0x0001,
            usage: 0x0002,
            serial_number: None,
            product_name: Some("Razer Mouse Dock Pro".into()),
        });
        s.caps.insert(
            dock_path.into(),
            HidCaps {
                usage_page: 0x0001,
                usage: 0x0002,
                feature_report_byte_length: 91,
                ..Default::default()
            },
        );
    }

    let usb_state = Arc::new(Mutex::new(MockUsbState {
        candidates: vec![WinUsbDeviceCandidate {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00C1,
            serial_number: None,
            product_name: Some("Razer Viper V3 Pro".into()),
            interface_index: 0,
        }],
        replies: VecDeque::from(vec![razer_usb_reply(0x02)]),
        outs: Vec::new(),
        opens: 0,
        claimed_ifaces: Vec::new(),
    }));

    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let usb = MockUsbProvider {
        state: Arc::clone(&usb_state),
    };

    // 1. Preferred 0x00C1 must fall through to WinUSB instead of hijacking 0x00A4 on HID
    let mut backend = RazerBackend::new(&hid, Some(&usb), Some(0x00C1), None).with_delay_ms(0);
    backend.discover().unwrap();
    assert_eq!(backend.device_info().product_id, 0x00C1);
    backend.open().unwrap();
    assert_eq!(backend.get_polling_rate().unwrap(), 4000);
    backend.close();
    assert_eq!(hid_state.lock().unwrap().feature_opens, 0);
    assert_eq!(usb_state.lock().unwrap().opens, 1);

    // 2. Preferred 0x00BF absent from both HID and WinUSB returns NotFound (never hijacks 0x00A4)
    let mut missing = RazerBackend::new(&hid, Some(&usb), Some(0x00BF), None).with_delay_ms(0);
    assert!(matches!(missing.discover(), Err(BackendError::NotFound(_))));
}

struct FailingUsbProvider;

impl RazerUsbProvider for FailingUsbProvider {
    fn discover_candidates(&self) -> Result<Vec<WinUsbDeviceCandidate>, BackendError> {
        Err(BackendError::Transport(
            "nusb list_devices failed: device enumeration aborted".to_string(),
        ))
    }

    fn open_candidate(
        &self,
        _candidate: &WinUsbDeviceCandidate,
    ) -> Result<Box<dyn RazerUsbHandle>, BackendError> {
        unreachable!("open_candidate must not run after a failed enumeration")
    }
}

#[test]
fn razer_winusb_enumeration_error_surfaces_without_hid_and_keeps_hid_when_present() {
    // 1. No HID candidate: the WinUSB enumeration error is the discovery failure and must not be
    //    relabeled as "No supported Razer HyperPolling device found" (Electron rethrew it).
    let empty_hid = MockHidPlatform::new(Arc::new(Mutex::new(MockHidState::new())));
    let mut no_hid = RazerBackend::new(&empty_hid, Some(&FailingUsbProvider), Some(0x00C1), None)
        .with_delay_ms(0);
    match no_hid.discover() {
        Err(BackendError::Transport(msg)) => {
            assert!(msg.contains("nusb list_devices failed"), "{msg}");
        }
        other => panic!("expected the WinUSB enumeration error, got {other:?}"),
    }

    // 2. HID candidate present but the preferred serial forces a WinUSB lookup: an enumeration
    //    error keeps the working HID path and is reported as a diagnostic instead of failing.
    let hid_state = Arc::new(Mutex::new(MockHidState::new()));
    let path = r"\\?\hid#vid_1532&pid_00c1&mi_00#7&1&0&0000#{4d1e55b2}";
    {
        let mut s = hid_state.lock().unwrap();
        s.devices.push(HidDeviceInfo {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00C1,
            path: path.into(),
            interface: Some(0),
            usage_page: 0xFF00,
            usage: 0x0001,
            serial_number: Some("OTHER".into()),
            product_name: Some("Razer Viper V3 Pro".into()),
        });
        s.caps.insert(
            path.into(),
            HidCaps {
                usage_page: 0xFF00,
                usage: 0x0001,
                feature_report_byte_length: 91,
                ..Default::default()
            },
        );
        s.feature_replies.push_back(razer_hid_reply(0x02));
    }
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let hid = MockHidPlatform::new(Arc::clone(&hid_state));
    let mut backend = RazerBackend::new(
        &hid,
        Some(&FailingUsbProvider),
        Some(0x00C1),
        Some("WANTED".into()),
    )
    .with_delay_ms(0)
    .with_diagnostic_cb(move |event, _| sink.lock().unwrap().push(event.to_string()));
    backend.discover().unwrap();
    assert_eq!(backend.device_info().path.as_deref(), Some(path));
    backend.open().unwrap();
    assert_eq!(backend.get_polling_rate().unwrap(), 4000);
    backend.close();
    let events = events.lock().unwrap();
    assert!(events
        .iter()
        .any(|e| e == "razer_winusb_enumeration_failed"));
    assert!(events.iter().any(|e| e == "razer_device_selected"));
}
