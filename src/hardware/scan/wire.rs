//! The only code that sends anything to a mouse during a scan.
//!
//! Some mouse chips enter firmware-update mode on a wrong byte, so every request is compared with
//! a fixed allowlist of known read commands before any handle is opened. Anything else is refused.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::hardware::devices::{is_known_crazylight, CRAZYLIGHT_VENDOR_ID, RAZER_VENDOR_ID};
use crate::hardware::pulsar_protocol::{
    build_command_packet, build_memory_read_packet, CMD_GET_ACTIVE_PROFILE, POLLING_RATE_ADDRESS,
};
use crate::hardware::razer_reports::get_razer_report;
use crate::hardware::win_hid::{HidError, HidInputHandle, HidPlatform};

use super::{ScanCollection, ScanTarget};

const LOGITECH_VENDOR_ID: u16 = 0x046D;

/// At most this many sends per output request.
const MAX_TRIES: usize = 3;
const WRITE_TIMEOUT_MS: u32 = 500;
/// One read waits this long at most, so a cancel is noticed quickly.
const READ_SLICE: Duration = Duration::from_millis(10);

const HIDPP_LONG: u8 = 0x11;
const HIDPP_SHORT: u8 = 0x10;
const HIDPP_LONG_LEN: usize = 20;
const HIDPP_SOFTWARE_ID: u8 = 0x0B;
const HIDPP_TIMEOUT: Duration = Duration::from_millis(500);
const HIDPP_ROOT: u16 = 0x0000;
const HIDPP_GET_FEATURE: u8 = 0;

/// Stops a scan from another thread.
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// `Open` and `Transport` text can contain device paths, so it must be redacted before it is
/// reported.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScanIoError {
    #[error("The scan was cancelled")]
    Cancelled,
    #[error("The request is not on the scan's allowlist")]
    NotAllowed,
    #[error("The mouse did not reply")]
    NoReply,
    #[error("The mouse was unplugged")]
    Unplugged,
    #[error("{0}")]
    Open(String),
    #[error("{0}")]
    Transport(String),
}

#[derive(Clone, Copy, PartialEq)]
enum ReportKind {
    Feature,
    Output,
}

/// Every command a scan may send with `feature_set` or `output_exchange`, without padding.
fn allowed_commands(vendor_id: u16, product_id: u16, kind: ReportKind) -> Vec<Vec<u8>> {
    use ReportKind::{Feature, Output};
    match (vendor_id, product_id, kind) {
        // Current polling rate: HyperPolling command, then the classic one.
        (RAZER_VENDOR_ID, _, Feature) => [
            get_razer_report(0x1F, 0x00, 0xC0, 0x01, 0, 0),
            get_razer_report(0x1F, 0x00, 0x8E, 0x02, 0x01, 0),
        ]
        .iter()
        .map(|report| [&[0x00], report.as_slice()].concat())
        .collect(),
        // Active profile and stored polling rate.
        (CRAZYLIGHT_VENDOR_ID, _, Output) => {
            let mut commands = vec![build_command_packet(CMD_GET_ACTIVE_PROFILE).to_vec()];
            commands.extend(build_memory_read_packet(POLLING_RATE_ADDRESS, 2).map(Vec::from));
            commands
        }
        // ASUS settings.
        (0x0B05, 0x1ACE | 0x1AD7, Output) => vec![vec![0x03, 0x12, 0x04]],
        (0x0B05, _, Output) => vec![vec![0x00, 0x12, 0x04]],
        // SinoWealth settings. On these chips 05 75 starts a firmware update.
        (0x258A, 0x0027 | 0x0029 | 0x0033 | 0x0036 | 0x0051 | 0x1007, Feature)
        | (0x3794, 0xA000, Feature) => vec![vec![0x05, 0x11, 0x00, 0x00, 0x00, 0x00]],
        // Roccat: choose which profile's settings to read.
        (0x1E7D, 0x2E22 | 0x2DC2 | 0x2DBE | 0x2DCB | 0x2E24, Feature) => {
            (0..=4).map(|profile| vec![0x04, profile, 0x80]).collect()
        }
        // Logitech goes through `hidpp_request` only.
        _ => Vec::new(),
    }
}

/// True when `request` is `command` followed by nothing but zeros.
fn is_command(request: &[u8], command: &[u8]) -> bool {
    request
        .strip_prefix(command)
        .is_some_and(|padding| padding.iter().all(|&b| b == 0))
}

/// Which of the three parameters an allowed HID++ function takes. `None` means not allowed.
fn hidpp_parameters(feature_id: u16, function: u8) -> Option<[bool; 3]> {
    match (feature_id, function) {
        // Root: look up a feature's index; ping, which echoes the third parameter.
        (HIDPP_ROOT, HIDPP_GET_FEATURE) => Some([true, true, false]),
        (HIDPP_ROOT, 1) => Some([false, false, true]),
        // Feature list: count, then the ID at an index.
        (0x0001, 0) => Some([false; 3]),
        (0x0001, 1) => Some([true, false, false]),
        // Device name: length, the characters at an offset, device type.
        (0x0005, 0 | 2) => Some([false; 3]),
        (0x0005, 1) => Some([true, false, false]),
        // Report rate: supported list, current. Function 2 sets it.
        (0x8060, 0 | 1) => Some([false; 3]),
        _ => None,
    }
}

/// The reply's 16-byte payload, or the error code the mouse sent instead. `None` when the report
/// does not answer `request`.
fn hidpp_reply(request: &[u8; HIDPP_LONG_LEN], reply: &[u8]) -> Option<Result<[u8; 16], u8>> {
    let [_, device_index, feature_index, function, ..] = *request;
    match *reply {
        [HIDPP_LONG, d, i, f, ..] if [d, i, f] == [device_index, feature_index, function] => {
            let payload = reply.get(4..HIDPP_LONG_LEN)?;
            payload.try_into().ok().map(Ok)
        }
        [HIDPP_LONG | HIDPP_SHORT, d, 0xFF | 0x8F, i, f, code, ..]
            if [d, i, f] == [device_index, feature_index, function] =>
        {
            Some(Err(code))
        }
        _ => None,
    }
}

fn io_error(error: HidError, wrap: fn(String) -> ScanIoError) -> ScanIoError {
    match error {
        // ERROR_DEVICE_NOT_CONNECTED, ERROR_NO_SUCH_DEVICE, ERROR_FILE_NOT_FOUND.
        HidError::Win32 {
            code: 1167 | 433 | 2,
            ..
        } => ScanIoError::Unplugged,
        other => wrap(other.to_string()),
    }
}

/// Sends whose replies may still arrive.
#[derive(Default)]
struct Pending {
    /// From earlier exchanges.
    earlier: usize,
    /// From the current one.
    sent: usize,
}

struct Listener {
    input: Box<dyn HidInputHandle>,
    buf: Vec<u8>,
}

/// Access to the one mouse the user picked. Every refusal happens before a handle is opened.
pub struct GuardedIo<'a> {
    hid: &'a dyn HidPlatform,
    target: &'a ScanTarget,
    cancel: CancelFlag,
    /// HID++ feature indexes this mouse reported, by (path, device index, feature ID).
    learned: HashMap<(String, u8, u16), u8>,
    /// HID++ sends not answered yet, by (path, the three bytes a reply echoes).
    unanswered: HashMap<(String, [u8; 3]), usize>,
    /// HID++ devices, by (path, device index), that can no longer be asked anything. A reply to
    /// a feature lookup does not name the feature, so once a lookup has gone unanswered, its late
    /// reply could be taken for the next one's and teach a wrong index.
    untrusted: HashSet<(String, u8)>,
}

impl<'a> GuardedIo<'a> {
    pub fn new(hid: &'a dyn HidPlatform, target: &'a ScanTarget, cancel: CancelFlag) -> Self {
        Self {
            hid,
            target,
            cancel,
            learned: HashMap::new(),
            unanswered: HashMap::new(),
            untrusted: HashSet::new(),
        }
    }

    /// Reads a feature report the collection declares. Sends no command, and tries once.
    pub fn feature_get(
        &mut self,
        col: &ScanCollection,
        report_id: u8,
        len: usize,
    ) -> Result<Vec<u8>, ScanIoError> {
        let col = self.own_collection(col)?;
        if !declares(&col.feature_ids, report_id) {
            return Err(ScanIoError::NotAllowed);
        }
        self.check_cancel()?;
        let mut feature = self
            .hid
            .open_feature(&col.path)
            .map_err(|e| io_error(e, ScanIoError::Open))?;
        self.check_cancel()?;
        feature
            .get_feature_report(report_id, len)
            .map_err(|e| io_error(e, ScanIoError::Transport))
    }

    /// Sends an allowed feature report once.
    pub fn feature_set(&mut self, col: &ScanCollection, request: &[u8]) -> Result<(), ScanIoError> {
        let col = self.own_collection(col)?;
        self.check_command(col, ReportKind::Feature, request)?;
        self.check_cancel()?;
        let mut feature = self
            .hid
            .open_feature(&col.path)
            .map_err(|e| io_error(e, ScanIoError::Open))?;
        self.check_cancel()?;
        feature
            .send_feature_report(request)
            .map(|_| ())
            .map_err(|e| io_error(e, ScanIoError::Transport))
    }

    /// Sends an allowed output report up to three times, waiting `timeout` each time for a reply
    /// that `accept` recognizes.
    pub fn output_exchange(
        &mut self,
        col: &ScanCollection,
        request: &[u8],
        timeout: Duration,
        accept: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Vec<u8>, ScanIoError> {
        let col = self.own_collection(col)?;
        if !col.is_vendor_specific() {
            return Err(ScanIoError::NotAllowed);
        }
        self.check_command(col, ReportKind::Output, request)?;
        self.exchange(
            col,
            request,
            timeout,
            &|_| true,
            &mut Pending::default(),
            accept,
        )
    }

    /// Calls one allowed function of a Logitech HID++ 2.0 feature. The feature's index must have
    /// been learned first, by asking the root feature (ID 0, function 0) for it.
    ///
    /// If such a lookup is sent but gets no answer, or contradicts an earlier one, every later
    /// request to the same collection and device index is `NotAllowed`. An error reply is an
    /// answer.
    pub fn hidpp_request(
        &mut self,
        col: &ScanCollection,
        device_index: u8,
        feature_id: u16,
        function: u8,
        params: [u8; 3],
    ) -> Result<[u8; 16], ScanIoError> {
        let col = self.own_collection(col)?;
        let takes = hidpp_parameters(feature_id, function).ok_or(ScanIoError::NotAllowed)?;
        if self.target.vendor_id != LOGITECH_VENDOR_ID
            || !col.is_vendor_specific()
            || !col.output_ids.contains(&HIDPP_LONG)
            || usize::from(col.output_len) < HIDPP_LONG_LEN
            || !matches!(device_index, 0xFF | 0..=6)
            || params.iter().zip(takes).any(|(&p, used)| p != 0 && !used)
        {
            return Err(ScanIoError::NotAllowed);
        }
        let device = (col.path.clone(), device_index);
        if self.untrusted.contains(&device) {
            return Err(ScanIoError::NotAllowed);
        }
        let feature_index = if feature_id == HIDPP_ROOT {
            0
        } else {
            *self
                .learned
                .get(&(col.path.clone(), device_index, feature_id))
                .ok_or(ScanIoError::NotAllowed)?
        };

        let mut request = [0u8; HIDPP_LONG_LEN];
        request[0] = HIDPP_LONG;
        request[1] = device_index;
        request[2] = feature_index;
        request[3] = (function << 4) | HIDPP_SOFTWARE_ID;
        request[4..7].copy_from_slice(&params);

        let key = (col.path.clone(), [request[1], request[2], request[3]]);
        let mut pending = Pending {
            earlier: self.unanswered.remove(&key).unwrap_or(0),
            sent: 0,
        };
        // Another interface of the same mouse can speak HID++ too, and its replies look the same.
        // Errors can come from the asked interface's short-report collection.
        let listen_on = |c: &ScanCollection| c.interface == col.interface;
        let result = self.exchange(
            col,
            &request,
            HIDPP_TIMEOUT,
            &listen_on,
            &mut pending,
            &mut |r| hidpp_reply(&request, r).is_some(),
        );
        self.unanswered.insert(key, pending.earlier + pending.sent);
        let is_lookup = (feature_id, function) == (HIDPP_ROOT, HIDPP_GET_FEATURE);
        if is_lookup && result.is_err() && pending.sent > 0 {
            self.untrusted.insert(device);
        }

        let payload = match hidpp_reply(&request, &result?) {
            Some(Ok(payload)) => payload,
            Some(Err(code)) => {
                return Err(ScanIoError::Transport(format!("HID++ error 0x{code:02X}")))
            }
            None => return Err(ScanIoError::NoReply),
        };
        if is_lookup {
            let found = u16::from_be_bytes([params[0], params[1]]);
            self.learn(&col.path, device_index, found, payload[0])?;
        }
        Ok(payload)
    }

    /// Remembers where a feature is. Index 0 means the mouse does not have it. Indexes from 0x80
    /// up are not plausible, and older receivers read that byte as a register command.
    fn learn(
        &mut self,
        path: &str,
        device_index: u8,
        feature_id: u16,
        index: u8,
    ) -> Result<(), ScanIoError> {
        let key = (path.to_string(), device_index, feature_id);
        self.learned.remove(&key);
        if !(1..0x80).contains(&index) {
            return Ok(());
        }
        // No two features share an index, so one of the two answers was a late one.
        let taken = self
            .learned
            .iter()
            .any(|((p, d, _), &known)| p == path && *d == device_index && known == index);
        if taken {
            self.untrusted.insert((path.to_string(), device_index));
            return Err(ScanIoError::Transport(format!(
                "HID++ index {index} was given for two features"
            )));
        }
        self.learned.insert(key, index);
        Ok(())
    }

    /// The target's own record of `col`. A collection whose layout could not be read is refused
    /// too: nothing says which reports it accepts.
    fn own_collection(&self, col: &ScanCollection) -> Result<&'a ScanCollection, ScanIoError> {
        self.target
            .collections
            .iter()
            .find(|own| *own == col && own.read_error.is_none())
            .ok_or(ScanIoError::NotAllowed)
    }

    fn check_command(
        &self,
        col: &ScanCollection,
        kind: ReportKind,
        request: &[u8],
    ) -> Result<(), ScanIoError> {
        let (ids, report_len) = match kind {
            ReportKind::Feature => (&col.feature_ids, col.feature_len),
            ReportKind::Output => (&col.output_ids, col.output_len),
        };
        let allowed = allowed_commands(self.target.vendor_id, self.target.product_id, kind)
            .iter()
            .any(|command| is_command(request, command));
        // A request longer than the collection's reports could reach the mouse cut short.
        let fits = request.len() <= usize::from(report_len);
        let declared = request.first().is_some_and(|&id| declares(ids, id));
        if allowed && fits && declared {
            Ok(())
        } else {
            Err(ScanIoError::NotAllowed)
        }
    }

    fn check_cancel(&self) -> Result<(), ScanIoError> {
        if self.cancel.is_cancelled() {
            Err(ScanIoError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Sends a request that has already been checked, and waits for its reply.
    ///
    /// Replies come from the collections `listen_on` picks. Late replies to the `pending` earlier
    /// sends would pass `accept`, so they are waited for and thrown away before sending.
    fn exchange(
        &self,
        col: &ScanCollection,
        request: &[u8],
        timeout: Duration,
        listen_on: &dyn Fn(&ScanCollection) -> bool,
        pending: &mut Pending,
        accept: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Vec<u8>, ScanIoError> {
        let mut listeners = self.open_listeners(listen_on)?;
        while pending.earlier > 0 {
            // A slow mouse's replies come one try apart, so waiting one try could just miss them.
            match self.listen(&mut listeners, timeout * 2, accept)? {
                Some(_) => pending.earlier -= 1,
                None => pending.earlier = 0,
            }
        }
        for _ in 0..MAX_TRIES {
            self.check_cancel()?;
            pending.sent += 1;
            match self.send(&col.path, request) {
                // A write that timed out may still have reached the mouse.
                Ok(()) | Err(HidError::Timeout(_)) => {}
                Err(e) => return Err(io_error(e, ScanIoError::Transport)),
            }
            if let Some(reply) = self.listen(&mut listeners, timeout, accept)? {
                pending.sent -= 1;
                return Ok(reply);
            }
        }
        Err(ScanIoError::NoReply)
    }

    fn send(&self, path: &str, request: &[u8]) -> Result<(), HidError> {
        // Mice the app already drives keep the transport it uses for them.
        if is_known_crazylight(self.target.vendor_id, self.target.product_id) {
            self.hid.send_output_report(path, request)
        } else {
            self.hid
                .write_output_report(path, request, WRITE_TIMEOUT_MS)
        }
    }

    /// Opens the collections `listen_on` picks for input, but never a mouse or keyboard one.
    fn open_listeners(
        &self,
        listen_on: &dyn Fn(&ScanCollection) -> bool,
    ) -> Result<Vec<Listener>, ScanIoError> {
        let mut listeners = Vec::new();
        let mut failure = ScanIoError::Open("No vendor-specific input to listen on".to_string());
        for col in &self.target.collections {
            if !col.is_vendor_specific() || !listen_on(col) || col.input_len == 0 {
                continue;
            }
            self.check_cancel()?;
            match self.hid.open_input(&col.path) {
                Ok(input) => listeners.push(Listener {
                    input,
                    buf: vec![0; usize::from(col.input_len)],
                }),
                Err(e) => match io_error(e, ScanIoError::Open) {
                    ScanIoError::Unplugged => return Err(ScanIoError::Unplugged),
                    other => failure = other,
                },
            }
        }
        if listeners.is_empty() {
            return Err(failure);
        }
        Ok(listeners)
    }

    /// Waits for a report that `accept` recognizes. `None` when `timeout` passes without one.
    /// Listeners that fail are dropped, and only losing all of them is an error.
    fn listen(
        &self,
        listeners: &mut Vec<Listener>,
        timeout: Duration,
        accept: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Option<Vec<u8>>, ScanIoError> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut i = 0;
            while i < listeners.len() {
                let listener = &mut listeners[i];
                let mut wait = READ_SLICE.as_millis() as u32;
                // Empty this listener's queue before moving on to the next.
                let failure = loop {
                    self.check_cancel()?;
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    match listener.input.read_timeout(&mut listener.buf, wait) {
                        Ok(n) if accept(&listener.buf[..n]) => {
                            return Ok(Some(listener.buf[..n].to_vec()))
                        }
                        Ok(_) => wait = 0,
                        Err(HidError::Timeout(_)) => break None,
                        Err(e) => break Some(io_error(e, ScanIoError::Transport)),
                    }
                };
                match failure {
                    None => i += 1,
                    Some(ScanIoError::Unplugged) => return Err(ScanIoError::Unplugged),
                    Some(error) => {
                        listeners.remove(i);
                        if listeners.is_empty() {
                            return Err(error);
                        }
                    }
                }
            }
        }
    }
}

/// A collection that declares no report IDs uses ID 0.
fn declares(ids: &[u8], report_id: u8) -> bool {
    if ids.is_empty() {
        report_id == 0
    } else {
        ids.contains(&report_id)
    }
}
