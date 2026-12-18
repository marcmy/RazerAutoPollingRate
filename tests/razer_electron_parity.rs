//! Razer protocol parity with the last working Electron release (3b02d8c).
//!
//! Drives the native Razer backend through every model x transport (HID feature
//! reports / WinUSB control transfers) x start-rate x target-rate scenario, plus
//! write-ignored and flaky-read devices, and pins the SHA-256 of the full byte-level
//! transcript to the one produced by Electron's `razer.js` against the same
//! scripted device (`tests/fixtures/razer_electron_parity.cjs`).
//!
//! On mismatch, set `RAPR_PARITY_OUT=<file>` to dump the Rust transcript and diff it
//! against the regenerated Electron transcript (see the fixture's header).

use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

/// SHA-256 of the 936-line Electron 3b02d8c transcript.
const ELECTRON_TRANSCRIPT_SHA256: &str =
    "9423043dbb017b861821a0a9bc1149764d0554a310bfafae272472c99a0f8d93";

use razerautopollingrate::hardware::devices::RAZER_DONGLES;
use razerautopollingrate::hardware::razer_backend::{
    RazerBackend, RazerUsbHandle, RazerUsbProvider, WinUsbDeviceCandidate,
};
use razerautopollingrate::hardware::runtime::{BackendError, MouseBackend};
use razerautopollingrate::hardware::win_hid::{
    HidCaps, HidDeviceInfo, HidError, HidFeatureHandle, HidInputHandle, HidPlatform,
};

const RATES: [u32; 7] = [125, 250, 500, 1000, 2000, 4000, 8000];

fn rate_byte(rate: u32) -> u8 {
    match rate {
        8000 => 0x01,
        4000 => 0x02,
        2000 => 0x04,
        1000 => 0x08,
        500 => 0x10,
        250 => 0x20,
        125 => 0x40,
        _ => unreachable!(),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    Ignore,
    Flaky2,
    Flaky3,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Normal => "normal",
            Mode::Ignore => "ignore",
            Mode::Flaky2 => "flaky2",
            Mode::Flaky3 => "flaky3",
        }
    }
}

struct Device {
    state: u8,
    last: [u8; 90],
    bad_reads: u32,
    mode: Mode,
    ops: Vec<String>,
}

impl Device {
    fn set(&mut self, packet: &[u8]) {
        self.last.copy_from_slice(&packet[..90]);
        if self.mode != Mode::Ignore
            && self.last[6] == 0x00
            && self.last[7] == 0x40
            && self.last[8] == 0x01
        {
            self.state = self.last[9];
        }
    }

    fn get(&mut self) -> [u8; 90] {
        let mut reply = self.last;
        if self.last[6] == 0x00 && self.last[7] == 0xC0 {
            if self.bad_reads > 0 {
                self.bad_reads -= 1;
                reply[9] = 0x00;
            } else {
                reply[9] = self.state;
            }
        }
        reply
    }
}

type Shared = Arc<Mutex<Device>>;

struct Hid {
    dev: Shared,
    devices: Vec<HidDeviceInfo>,
}

struct Feature {
    dev: Shared,
}

impl HidFeatureHandle for Feature {
    fn send_feature_report(&mut self, data: &[u8]) -> Result<usize, HidError> {
        let mut d = self.dev.lock().unwrap();
        d.ops.push(format!("SF:{}:{}", data.len(), hex(data)));
        assert_eq!(data[0], 0, "report ID");
        d.set(&data[1..91]);
        Ok(data.len())
    }

    fn get_feature_report(&mut self, report_id: u8, len: usize) -> Result<Vec<u8>, HidError> {
        let mut d = self.dev.lock().unwrap();
        d.ops.push(format!("GF:{report_id}:{len}"));
        let mut out = vec![0u8];
        out.extend_from_slice(&d.get());
        Ok(out)
    }

    fn close(&mut self) {}
}

impl HidPlatform for Hid {
    fn enumerate(&self, _v: u16, _p: u16) -> Result<Vec<HidDeviceInfo>, HidError> {
        Ok(self.devices.clone())
    }
    fn inspect_caps(&self, _path: &str) -> Result<HidCaps, HidError> {
        Ok(HidCaps {
            usage_page: 0x0001,
            usage: 0x0002,
            input_report_byte_length: 8,
            output_report_byte_length: 0,
            feature_report_byte_length: 91,
        })
    }
    fn open_input(&self, _path: &str) -> Result<Box<dyn HidInputHandle>, HidError> {
        Err(HidError::Message("unused".into()))
    }
    fn send_output_report(&self, _path: &str, _report: &[u8]) -> Result<(), HidError> {
        Err(HidError::Message("unused".into()))
    }
    fn open_feature(&self, _path: &str) -> Result<Box<dyn HidFeatureHandle>, HidError> {
        Ok(Box::new(Feature {
            dev: Arc::clone(&self.dev),
        }))
    }
    fn close_all_output_handles(&self) {}
}

struct Usb {
    dev: Shared,
    candidate: WinUsbDeviceCandidate,
}

struct UsbHandle {
    dev: Shared,
}

impl RazerUsbHandle for UsbHandle {
    fn open_and_claim(&mut self, _interface_index: u8) -> Result<(), BackendError> {
        Ok(())
    }
    fn control_out(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        data: &[u8],
    ) -> Result<(), BackendError> {
        let mut d = self.dev.lock().unwrap();
        d.ops.push(format!(
            "CO:class:interface:{request}:{value}:{index}:{}",
            hex(data)
        ));
        d.set(data);
        Ok(())
    }
    fn control_in(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        length: usize,
    ) -> Result<Vec<u8>, BackendError> {
        let mut d = self.dev.lock().unwrap();
        d.ops.push(format!(
            "CI:class:interface:{request}:{value}:{index}:{length}"
        ));
        Ok(d.get().to_vec())
    }
    fn release_and_close(&mut self) {}
}

impl RazerUsbProvider for Usb {
    fn discover_candidates(&self) -> Result<Vec<WinUsbDeviceCandidate>, BackendError> {
        Ok(vec![self.candidate.clone()])
    }
    fn open_candidate(
        &self,
        _c: &WinUsbDeviceCandidate,
    ) -> Result<Box<dyn RazerUsbHandle>, BackendError> {
        Ok(Box::new(UsbHandle {
            dev: Arc::clone(&self.dev),
        }))
    }
}

fn run_scenario(
    pid: u16,
    iface: u8,
    transport: &str,
    start: u32,
    target: u32,
    mode: Mode,
) -> String {
    let dev: Shared = Arc::new(Mutex::new(Device {
        state: rate_byte(start),
        last: [0u8; 90],
        bad_reads: match mode {
            Mode::Flaky2 => 2,
            Mode::Flaky3 => u32::MAX,
            _ => 0,
        },
        mode,
        ops: Vec::new(),
    }));
    let path = format!(r"\\?\hid#vid_1532&pid_{pid:04x}&mi_{iface:02x}#7&1&0000#{{4d1e55b2}}");
    let hid = Hid {
        dev: Arc::clone(&dev),
        devices: if transport == "hid" {
            vec![HidDeviceInfo {
                vendor_id: 0x1532,
                product_id: pid,
                path,
                interface: Some(i32::from(iface)),
                usage_page: 0x0001,
                usage: 0x0002,
                serial_number: None,
                product_name: None,
            }]
        } else {
            Vec::new()
        },
    };
    let usb = Usb {
        dev: Arc::clone(&dev),
        candidate: WinUsbDeviceCandidate {
            vendor_id: 0x1532,
            product_id: pid,
            serial_number: None,
            product_name: None,
            interface_index: iface,
        },
    };
    let mut backend = RazerBackend::new(&hid, Some(&usb), Some(pid), None).with_delay_ms(0);
    let result = (|| -> Result<u32, BackendError> {
        backend.discover()?;
        backend.open()?;
        let mut rate = backend.get_polling_rate()?;
        if rate != target {
            rate = backend.set_polling_rate(target)?;
        }
        Ok(rate)
    })();
    backend.close();
    let result = result
        .map(|r| r.to_string())
        .unwrap_or_else(|_| "ERR".to_string());
    let ops = dev.lock().unwrap().ops.join(" | ");
    format!(
        "pid={pid:04x} t={transport} mode={} start={start} target={target} | {ops} | result={result}",
        mode.as_str()
    )
}

#[test]
fn razer_transcripts_match_electron_reference() {
    let mut specs: Vec<_> = RAZER_DONGLES.to_vec();
    specs.sort_by_key(|s| s.product_id);
    let mut lines = Vec::new();
    for spec in &specs {
        for transport in ["hid", "winusb"] {
            for start in RATES {
                for target in RATES {
                    lines.push(run_scenario(
                        spec.product_id,
                        spec.interface_index,
                        transport,
                        start,
                        target,
                        Mode::Normal,
                    ));
                }
            }
            for mode in [Mode::Ignore, Mode::Flaky2, Mode::Flaky3] {
                lines.push(run_scenario(
                    spec.product_id,
                    spec.interface_index,
                    transport,
                    1000,
                    8000,
                    mode,
                ));
            }
        }
    }
    let transcript = lines.join("\n") + "\n";
    if let Ok(out) = std::env::var("RAPR_PARITY_OUT") {
        std::fs::write(out, &transcript).unwrap();
    }
    assert_eq!(lines.len(), 936);
    assert!(
        lines.iter().filter(|l| l.contains("mode=normal")).all(|l| {
            let target = l.split(" target=").nth(1).and_then(|s| s.split(' ').next());
            let result = l.rsplit("result=").next();
            target.is_some() && target == result
        }),
        "every normal scenario must land on its target rate"
    );
    let digest: String = Sha256::digest(transcript.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        digest, ELECTRON_TRANSCRIPT_SHA256,
        "Razer HID/WinUSB transcript diverged from Electron 3b02d8c; dump with RAPR_PARITY_OUT and diff"
    );
}
