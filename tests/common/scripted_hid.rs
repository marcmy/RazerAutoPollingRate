//! A scripted fake HID platform for mouse-scan tests. It never touches real hardware.
//!
//! Not every test crate uses every helper, so unused ones are allowed.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use razerautopollingrate::hardware::scan::wire::CancelFlag;
use razerautopollingrate::hardware::scan::{ScanCollection, ScanTarget};
use razerautopollingrate::hardware::win_hid::{
    HidCaps, HidCollectionDetails, HidDeviceInfo, HidError, HidFeatureHandle, HidInputHandle,
    HidPlatform,
};

struct ScriptedOutput {
    request_prefix: Vec<u8>,
    /// The only path that can read the replies. `None` lets any input handle read them.
    from: Option<String>,
    /// The replies to each matching send in turn. The last one repeats.
    turns: VecDeque<Vec<Vec<u8>>>,
}

struct QueuedInput {
    from: Option<String>,
    report: Vec<u8>,
}

#[derive(Default)]
struct State {
    /// The replies to each matching feature request in turn. The last one repeats.
    feature_replies: Vec<(Vec<u8>, VecDeque<Vec<u8>>)>,
    /// The replies to each read of a report ID in turn. The last one repeats.
    feature_reports: Vec<(u8, VecDeque<Vec<u8>>)>,
    cancel_on_read: Option<(u8, CancelFlag)>,
    feature_read_ids: Vec<u8>,
    output_replies: Vec<ScriptedOutput>,
    pending_feature: Option<Vec<u8>>,
    input_queue: VecDeque<QueuedInput>,
    sent: Vec<Vec<u8>>,
    feature_read_lens: Vec<usize>,
    written: Vec<Vec<u8>>,
    legacy_sent: Vec<Vec<u8>>,
    opened: Vec<String>,
    fail_code: Option<u32>,
    inspect_fail_code: Option<u32>,
    describe_fail_code: Option<u32>,
    open_fail_codes: Vec<(String, u32)>,
    read_fail_codes: Vec<(String, u32)>,
    send_fail_code: Option<u32>,
    request_fail_codes: Vec<(Vec<u8>, u32)>,
    silent_sends: usize,
    one_send_late: bool,
    held_back: Vec<QueuedInput>,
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

    fn send_failure(&self, report: &[u8], context: &str) -> Result<(), HidError> {
        self.failure(context)?;
        let request = scripted_request(report);
        let of_request = self
            .request_fail_codes
            .iter()
            .find(|(prefix, _)| request.starts_with(prefix))
            .map(|(_, code)| *code);
        match self.send_fail_code.or(of_request) {
            Some(code) => Err(HidError::Win32 {
                context: format!("{context} (Win32Error={code})"),
                code,
            }),
            None => Ok(()),
        }
    }

    /// The failure scripted for one path, if any.
    fn path_failure(codes: &[(String, u32)], path: &str, context: &str) -> Result<(), HidError> {
        match codes.iter().find(|(p, _)| p == path) {
            Some((_, code)) => Err(HidError::Win32 {
                context: format!("{context} (Win32Error={code})"),
                code: *code,
            }),
            None => Ok(()),
        }
    }

    fn record_output(&mut self, report: &[u8]) {
        self.sent.push(report.to_vec());
        if self.silent_sends > 0 {
            self.silent_sends -= 1;
            return;
        }
        let software_id = hidpp_software_id(report);
        let request = scripted_request(report);
        let scripted = self
            .output_replies
            .iter_mut()
            .find(|o| request.starts_with(&o.request_prefix));
        let mut replies = Vec::new();
        if let Some(output) = scripted {
            let turn = match output.turns.len() {
                0 | 1 => output.turns.front().cloned(),
                _ => output.turns.pop_front(),
            };
            for mut report in turn.unwrap_or_default() {
                translate_software_id(&mut report, SCRIPTED_SOFTWARE_ID, software_id);
                let from = output.from.clone();
                replies.push(QueuedInput { from, report });
            }
        }
        if self.one_send_late {
            std::mem::swap(&mut self.held_back, &mut replies);
        }
        self.input_queue.extend(replies);
    }
}

/// Scripts write this software ID in HID++ requests and replies to mean "the one the request
/// used", because real requests use a different one each time.
const SCRIPTED_SOFTWARE_ID: u8 = 0x0B;

fn hidpp_software_id(report: &[u8]) -> u8 {
    match report {
        [0x11, _, _, function, ..] => function & 0x0F,
        _ => SCRIPTED_SOFTWARE_ID,
    }
}

/// A sent report as scripts write it.
fn scripted_request(report: &[u8]) -> Vec<u8> {
    let mut request = report.to_vec();
    translate_software_id(
        &mut request,
        hidpp_software_id(report),
        SCRIPTED_SOFTWARE_ID,
    );
    request
}

/// Rotates the software ID of a HID++ report so that `from` becomes `to`. Every other ID stays
/// different from `to`, so a scripted reply to other software never matches by chance.
fn translate_software_id(report: &mut [u8], from: u8, to: u8) {
    let function = match report {
        [0x10 | 0x11, _, 0xFF | 0x8F, _, function, ..] => function,
        [0x11, _, _, function, ..] => function,
        _ => return,
    };
    let id = *function & 0x0F;
    if id != 0 && from != 0 && to != 0 {
        *function = (*function & 0xF0) | ((id + 15 + to - from - 1) % 15 + 1);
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
            .push((request_prefix.to_vec(), VecDeque::from([reply.to_vec()])));
    }

    /// Like `on_feature`, but each `get_feature_report` gets the next of `replies`. The last one
    /// repeats.
    pub fn on_feature_in_turn(&self, request_prefix: &[u8], replies: Vec<Vec<u8>>) {
        let mut s = self.state.lock().unwrap();
        s.feature_replies
            .push((request_prefix.to_vec(), replies.into()));
    }

    /// Each read of feature report `report_id` gets the next of `replies`, whatever was sent
    /// before. The last one repeats. As on Windows, the reader gets as many bytes as it asked
    /// for, with zeros after the reply.
    pub fn on_feature_read(&self, report_id: u8, replies: Vec<Vec<u8>>) {
        let mut s = self.state.lock().unwrap();
        s.feature_reports.push((report_id, replies.into()));
    }

    /// Cancels the scan while feature report `report_id` is being read.
    pub fn cancel_on_feature_read(&self, report_id: u8, cancel: &CancelFlag) {
        self.state.lock().unwrap().cancel_on_read = Some((report_id, cancel.clone()));
    }

    /// After an output report starting with `request_prefix` is sent, `replies` are queued for
    /// input handles to read.
    pub fn on_output(&self, request_prefix: &[u8], replies: Vec<Vec<u8>>) {
        self.script_output(None, request_prefix, vec![replies]);
    }

    /// Like `on_output`, but only input handles opened on `path` read the replies.
    pub fn on_output_from(&self, path: &str, request_prefix: &[u8], replies: Vec<Vec<u8>>) {
        self.script_output(Some(path.to_string()), request_prefix, vec![replies]);
    }

    /// Like `on_output`, but each matching send gets the next of `turns`. The last one repeats.
    pub fn on_output_in_turn(&self, request_prefix: &[u8], turns: Vec<Vec<Vec<u8>>>) {
        self.script_output(None, request_prefix, turns);
    }

    fn script_output(&self, from: Option<String>, request_prefix: &[u8], turns: Vec<Vec<Vec<u8>>>) {
        let mut s = self.state.lock().unwrap();
        s.output_replies.push(ScriptedOutput {
            request_prefix: request_prefix.to_vec(),
            from,
            turns: turns.into(),
        });
    }

    /// From now on the replies to each output report arrive only once the next one is sent.
    pub fn reply_one_send_late(&self) {
        self.state.lock().unwrap().one_send_late = true;
    }

    /// Forgets every scripted output reply, so a request can be scripted again.
    pub fn clear_output_replies(&self) {
        self.state.lock().unwrap().output_replies.clear();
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

    /// Opening this one path for input fails from now on, with this Win32 code.
    pub fn fail_open_with(&self, path: &str, code: u32) {
        let mut s = self.state.lock().unwrap();
        s.open_fail_codes.push((path.to_string(), code));
    }

    /// Reading input from this one path fails from now on, with this Win32 code.
    pub fn fail_read_with(&self, path: &str, code: u32) {
        let mut s = self.state.lock().unwrap();
        s.read_fail_codes.push((path.to_string(), code));
    }

    /// Only sending output reports fails from now on, with this Win32 code.
    pub fn fail_send_with(&self, code: u32) {
        self.state.lock().unwrap().send_fail_code = Some(code);
    }

    /// Only sending output reports that start with `request_prefix` fails, with this Win32 code.
    pub fn fail_request_with(&self, request_prefix: &[u8], code: u32) {
        let mut s = self.state.lock().unwrap();
        s.request_fail_codes.push((request_prefix.to_vec(), code));
    }

    /// The next `count` output reports are recorded but get no reply.
    pub fn stay_silent_for(&self, count: usize) {
        self.state.lock().unwrap().silent_sends = count;
    }

    /// Every byte string sent (feature and output reports), in order.
    pub fn sent(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().sent.clone()
    }

    /// The length asked for by each `get_feature_report`, in order.
    pub fn feature_read_lengths(&self) -> Vec<usize> {
        self.state.lock().unwrap().feature_read_lens.clone()
    }

    /// The report ID asked for by each `get_feature_report`, in order.
    pub fn feature_read_ids(&self) -> Vec<u8> {
        self.state.lock().unwrap().feature_read_ids.clone()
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
    path: String,
    state: Arc<Mutex<State>>,
}

impl HidInputHandle for ScriptedInput {
    fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: u32) -> Result<usize, HidError> {
        let mut s = self.state.lock().unwrap();
        s.failure("HID ReadFile failed")?;
        State::path_failure(&s.read_fail_codes, &self.path, "HID ReadFile failed")?;
        let next = s
            .input_queue
            .iter()
            .position(|q| q.from.as_ref().is_none_or(|path| *path == self.path));
        let Some(reply) = next.and_then(|i| s.input_queue.remove(i)) else {
            // A real read waits this long before it times out.
            drop(s);
            std::thread::sleep(Duration::from_millis(u64::from(timeout_ms)));
            return Err(HidError::Timeout(timeout_ms));
        };
        let reply = reply.report;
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

    fn get_feature_report(&mut self, report_id: u8, len: usize) -> Result<Vec<u8>, HidError> {
        let mut s = self.state.lock().unwrap();
        s.failure("HidD_GetFeature failed")?;
        s.feature_read_lens.push(len);
        s.feature_read_ids.push(report_id);
        if let Some((_, cancel)) = s.cancel_on_read.as_ref().filter(|(id, _)| *id == report_id) {
            cancel.cancel();
        }
        if let Some((_, replies)) = s
            .feature_reports
            .iter_mut()
            .find(|(id, _)| *id == report_id)
        {
            let next = match replies.len() {
                0 | 1 => replies.front().cloned(),
                _ => replies.pop_front(),
            };
            let mut reply = next.unwrap_or_default();
            reply.resize(len, 0);
            return Ok(reply);
        }
        let request = s.pending_feature.clone().unwrap_or_default();
        s.feature_replies
            .iter_mut()
            .find(|(prefix, _)| request.starts_with(prefix))
            .and_then(|(_, replies)| match replies.len() {
                0 | 1 => replies.front().cloned(),
                _ => replies.pop_front(),
            })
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
        State::path_failure(&s.open_fail_codes, path, "CreateFileW failed")?;
        s.opened.push(path.to_string());
        Ok(Box::new(ScriptedInput {
            path: path.to_string(),
            state: Arc::clone(&self.state),
        }))
    }

    fn send_output_report(&self, path: &str, report: &[u8]) -> Result<(), HidError> {
        let mut s = self.state.lock().unwrap();
        s.send_failure(report, "HidD_SetOutputReport failed")?;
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
        s.send_failure(report, "HID WriteFile failed")?;
        s.opened.push(path.to_string());
        s.written.push(report.to_vec());
        s.record_output(report);
        Ok(())
    }
}
