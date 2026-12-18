//! A scripted fake HID platform for mouse-scan tests. It never touches real hardware.
//!
//! Not every test crate uses every helper, so unused ones are allowed.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use razerautopollingrate::hardware::scan::{ScanCollection, ScanTarget};
use razerautopollingrate::hardware::win_hid::{
    HidCaps, HidCollectionDetails, HidDeviceInfo, HidError, HidFeatureHandle, HidInputHandle,
    HidPlatform,
};

#[derive(Default)]
struct State {
    feature_replies: Vec<(Vec<u8>, Vec<u8>)>,
    output_replies: Vec<(Vec<u8>, Vec<Vec<u8>>)>,
    pending_feature: Option<Vec<u8>>,
    input_queue: VecDeque<Vec<u8>>,
    sent: Vec<Vec<u8>>,
    written: Vec<Vec<u8>>,
    legacy_sent: Vec<Vec<u8>>,
    opened: Vec<String>,
    fail_code: Option<u32>,
    inspect_fail_code: Option<u32>,
    describe_fail_code: Option<u32>,
}

impl State {
    fn failure(&self, context: &str) -> Result<(), HidError> {
        match self.fail_code {
            Some(code) => Err(HidError::Win32 {
                context: format!("{context} (Win32Error={code})"),
                code,
            }),
            None => Ok(()),
        }
    }

    fn record_output(&mut self, report: &[u8]) {
        self.sent.push(report.to_vec());
        let scripted = self
            .output_replies
            .iter()
            .find(|(prefix, _)| report.starts_with(prefix))
            .map(|(_, replies)| replies.clone());
        if let Some(replies) = scripted {
            self.input_queue.extend(replies);
        }
    }
}

/// Implements `HidPlatform` over a list of targets. Interior mutability lets a test leak it as
/// `&'static dyn HidPlatform` and still read back what was sent.
pub struct ScriptedHid {
    targets: Vec<ScanTarget>,
    state: Arc<Mutex<State>>,
}

impl ScriptedHid {
    pub fn new(targets: Vec<ScanTarget>) -> Self {
        Self {
            targets,
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    pub fn leak(self) -> &'static ScriptedHid {
        Box::leak(Box::new(self))
    }

    /// After a feature report starting with `request_prefix` is sent, `get_feature_report`
    /// returns `reply`.
    pub fn on_feature(&self, request_prefix: &[u8], reply: &[u8]) {
        let mut s = self.state.lock().unwrap();
        s.feature_replies
            .push((request_prefix.to_vec(), reply.to_vec()));
    }

    /// After an output report starting with `request_prefix` is sent, `replies` are queued for
    /// input handles to read.
    pub fn on_output(&self, request_prefix: &[u8], replies: Vec<Vec<u8>>) {
        let mut s = self.state.lock().unwrap();
        s.output_replies.push((request_prefix.to_vec(), replies));
    }

    /// From now on every open, send, read and feature call fails with this Win32 code.
    pub fn fail_with(&self, code: u32) {
        self.state.lock().unwrap().fail_code = Some(code);
    }

    /// Only `inspect_caps` fails from now on, with this Win32 code.
    pub fn fail_inspect_with(&self, code: u32) {
        self.state.lock().unwrap().inspect_fail_code = Some(code);
    }

    /// Only `describe` fails from now on, with this Win32 code.
    pub fn fail_describe_with(&self, code: u32) {
        self.state.lock().unwrap().describe_fail_code = Some(code);
    }

    /// Every byte string sent (feature and output reports), in order.
    pub fn sent(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().sent.clone()
    }

    /// Output reports sent through `write_output_report`.
    pub fn sent_by_write_output_report(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().written.clone()
    }

    /// Output reports sent through `send_output_report`.
    pub fn sent_by_send_output_report(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().legacy_sent.clone()
    }

    /// Every path opened for reading or writing. `describe` and `inspect_caps` open with access
    /// 0 and are not recorded.
    pub fn opened(&self) -> Vec<String> {
        self.state.lock().unwrap().opened.clone()
    }

    fn find(&self, path: &str) -> Option<(&ScanTarget, &ScanCollection)> {
        self.targets.iter().find_map(|t| {
            t.collections
                .iter()
                .find(|c| c.path == path)
                .map(|c| (t, c))
        })
    }

    fn not_found(path: &str) -> HidError {
        HidError::Message(format!("No scripted device for {path}"))
    }
}

struct ScriptedInput {
    state: Arc<Mutex<State>>,
}

impl HidInputHandle for ScriptedInput {
    fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: u32) -> Result<usize, HidError> {
        let mut s = self.state.lock().unwrap();
        s.failure("HID ReadFile failed")?;
        let reply = s
            .input_queue
            .pop_front()
            .ok_or(HidError::Timeout(timeout_ms))?;
        let n = reply.len().min(buf.len());
        buf[..n].copy_from_slice(&reply[..n]);
        Ok(n)
    }

    fn close(&mut self) {}
}

struct ScriptedFeature {
    state: Arc<Mutex<State>>,
}

impl HidFeatureHandle for ScriptedFeature {
    fn send_feature_report(&mut self, data: &[u8]) -> Result<usize, HidError> {
        let mut s = self.state.lock().unwrap();
        s.failure("HidD_SetFeature failed")?;
        s.sent.push(data.to_vec());
        s.pending_feature = Some(data.to_vec());
        Ok(data.len())
    }

    fn get_feature_report(&mut self, _report_id: u8, _len: usize) -> Result<Vec<u8>, HidError> {
        let s = self.state.lock().unwrap();
        s.failure("HidD_GetFeature failed")?;
        let request = s.pending_feature.clone().unwrap_or_default();
        s.feature_replies
            .iter()
            .find(|(prefix, _)| request.starts_with(prefix))
            .map(|(_, reply)| reply.clone())
            .ok_or_else(|| HidError::Message("No scripted feature reply".to_string()))
    }

    fn close(&mut self) {}
}

impl HidPlatform for ScriptedHid {
    fn enumerate(&self, vendor_id: u16, product_id: u16) -> Result<Vec<HidDeviceInfo>, HidError> {
        let mut out = Vec::new();
        for t in &self.targets {
            if (vendor_id != 0 && t.vendor_id != vendor_id)
                || (product_id != 0 && t.product_id != product_id)
            {
                continue;
            }
            for c in &t.collections {
                out.push(HidDeviceInfo {
                    vendor_id: t.vendor_id,
                    product_id: t.product_id,
                    path: c.path.clone(),
                    interface: c.interface.map(i32::from),
                    usage_page: c.usage_page,
                    usage: c.usage,
                    serial_number: t.serial_number.clone(),
                    product_name: t.product_name.clone(),
                });
            }
        }
        Ok(out)
    }

    fn inspect_caps(&self, path: &str) -> Result<HidCaps, HidError> {
        if let Some(code) = self.state.lock().unwrap().inspect_fail_code {
            return Err(HidError::Win32 {
                context: format!("HidD_GetPreparsedData({path}) failed (Win32Error={code})"),
                code,
            });
        }
        let (_, c) = self.find(path).ok_or_else(|| Self::not_found(path))?;
        Ok(HidCaps {
            usage_page: c.usage_page,
            usage: c.usage,
            input_report_byte_length: c.input_len,
            output_report_byte_length: c.output_len,
            feature_report_byte_length: c.feature_len,
        })
    }

    fn open_input(&self, path: &str) -> Result<Box<dyn HidInputHandle>, HidError> {
        let mut s = self.state.lock().unwrap();
        s.failure(&format!("CreateFileW({path}) failed"))?;
        s.opened.push(path.to_string());
        Ok(Box::new(ScriptedInput {
            state: Arc::clone(&self.state),
        }))
    }

    fn send_output_report(&self, path: &str, report: &[u8]) -> Result<(), HidError> {
        let mut s = self.state.lock().unwrap();
        s.failure("HidD_SetOutputReport failed")?;
        s.opened.push(path.to_string());
        s.legacy_sent.push(report.to_vec());
        s.record_output(report);
        Ok(())
    }

    fn open_feature(&self, path: &str) -> Result<Box<dyn HidFeatureHandle>, HidError> {
        let mut s = self.state.lock().unwrap();
        s.failure(&format!("CreateFileW({path}) failed"))?;
        s.opened.push(path.to_string());
        Ok(Box::new(ScriptedFeature {
            state: Arc::clone(&self.state),
        }))
    }

    fn close_all_output_handles(&self) {}

    fn describe(&self, path: &str) -> Result<HidCollectionDetails, HidError> {
        {
            let s = self.state.lock().unwrap();
            s.failure("HID describe failed")?;
            if let Some(code) = s.describe_fail_code {
                return Err(HidError::Win32 {
                    context: format!("HidD_GetPreparsedData({path}) failed (Win32Error={code})"),
                    code,
                });
            }
        }
        let (t, c) = self.find(path).ok_or_else(|| Self::not_found(path))?;
        Ok(HidCollectionDetails {
            input_ids: c.input_ids.clone(),
            output_ids: c.output_ids.clone(),
            feature_ids: c.feature_ids.clone(),
            manufacturer: t.manufacturer.clone(),
            version: t.firmware_version,
        })
    }

    fn write_output_report(
        &self,
        path: &str,
        report: &[u8],
        _timeout_ms: u32,
    ) -> Result<(), HidError> {
        let mut s = self.state.lock().unwrap();
        s.failure("HID WriteFile failed")?;
        s.opened.push(path.to_string());
        s.written.push(report.to_vec());
        s.record_output(report);
        Ok(())
    }
}
