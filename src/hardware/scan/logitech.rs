//! Reads a Logitech mouse's polling rate, name and feature list over HID++ 2.0.
//!
//! A wired mouse answers at device index `0xFF` or `0x00`. A receiver carries up to six devices at
//! `1..=6`, not all of them mice. `GuardedIo` does the framing and the retries, and refuses a
//! device once its feature lookups can no longer be trusted. Its unit ID (feature `0x0003`) and
//! the receiver's pairing information are never read.

use std::time::{Duration, Instant};

use crate::hardware::hidpp::{
    extended_rate, extended_rate_list, CONNECTION_WIRED, CONNECTION_WIRELESS, DEVICE_NAME,
    EXTENDED_REPORT_RATE, MODE_HOST, MODE_ONBOARD, ONBOARD_PROFILES, ROOT,
};

use super::wire::{GuardedIo, ScanIoError};
use super::{HidppSummary, ProbeOutcome, ProbeResult, Protocol, ScanCollection, ScanTarget};

const REPORT_ID: u8 = 0x11;
const REPORT_LEN: u16 = 20;

const DIRECT_INDEXES: [u8; 2] = [0xFF, 0x00];
const RECEIVER_SLOTS: std::ops::RangeInclusive<u8> = 1..=6;

const FEATURE_LIST: u16 = 0x0001;
const REPORT_RATE: u16 = 0x8060;

/// A live device sends this back.
const PING: u8 = 0x5A;
const TYPE_MOUSE: u8 = 3;
const TYPE_TRACKBALL: u8 = 5;
const TYPE_RECEIVER: u8 = 7;

/// Limits on what a device can make the scan read.
const MAX_NAME_BYTES: usize = 64;
const MAX_FEATURES: u8 = 127;
/// For one mouse. A request already sent when the time is up is still waited for.
const FEATURE_LIST_LIMIT: Duration = Duration::from_secs(10);

type Payload = [u8; 16];

/// What is at a device index.
enum Found {
    Mouse(ProbeResult),
    /// A device that did not say what it is, or a directly connected one that is not a mouse.
    NotConfirmed(ProbeResult),
    /// Nothing to report: a receiver, or something else than a mouse in one of its slots.
    Nothing,
}

/// Stops at the first collection with a mouse, because the others lead to the same devices. One
/// more result says so when a request failed or, failing that, when no mouse was found.
pub fn probe(io: &mut GuardedIo<'_>, target: &ScanTarget) -> Result<Vec<ProbeResult>, ScanIoError> {
    probe_with_list_limit(io, target, FEATURE_LIST_LIMIT)
}

/// `probe` with its own limit on the time spent on each mouse's feature list, for tests.
#[doc(hidden)]
pub fn probe_with_list_limit(
    io: &mut GuardedIo<'_>,
    target: &ScanTarget,
    list_limit: Duration,
) -> Result<Vec<ProbeResult>, ScanIoError> {
    let mut results = Vec::new();
    let mut first_col = None;
    let mut failed = None;
    let mut found_mouse = false;
    for col in target.collections.iter().filter(|c| is_hidpp(c)) {
        first_col.get_or_insert(col);
        found_mouse = sweep(io, col, list_limit, &mut results, &mut failed)?;
        if found_mouse {
            break;
        }
    }
    // A failure says more than silence, and is worth knowing even next to a mouse.
    if failed.is_none() && !found_mouse {
        failed = first_col.map(|col| result(col, ProbeOutcome::NoReply, Vec::new(), None));
    }
    results.extend(failed);
    Ok(results)
}

/// Vendor-specific, with output reports that can carry a long HID++ request.
fn is_hidpp(col: &ScanCollection) -> bool {
    col.read_error.is_none()
        && col.is_vendor_specific()
        && col.output_len >= REPORT_LEN
        && col.output_ids.contains(&REPORT_ID)
}

fn result(
    col: &ScanCollection,
    outcome: ProbeOutcome,
    replies: Vec<Vec<u8>>,
    hidpp: Option<HidppSummary>,
) -> ProbeResult {
    ProbeResult {
        protocol: Protocol::LogitechHidpp,
        interface: col.interface,
        collection: col.collection,
        outcome,
        replies,
        tested_on_hardware: false,
        app_has_code: false,
        hidpp,
    }
}

/// Checks every device index and returns whether a mouse was found. The first failed request is
/// kept in `failed`.
fn sweep(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    list_limit: Duration,
    results: &mut Vec<ProbeResult>,
    failed: &mut Option<ProbeResult>,
) -> Result<bool, ScanIoError> {
    let mut found_mouse = false;
    for index in DIRECT_INDEXES.into_iter().chain(RECEIVER_SLOTS) {
        match io.hidpp_request(col, index, ROOT, 1, [0, 0, PING]) {
            Ok(payload) if payload[2] == PING => {}
            Ok(_) | Err(ScanIoError::NoReply | ScanIoError::Hidpp(_)) => continue,
            Err(error) => {
                // One request can fail on its own. Other errors are about the whole collection.
                let only_this_one = matches!(error, ScanIoError::Transport(_));
                let outcome = ProbeOutcome::from_error(error)?;
                failed.get_or_insert_with(|| result(col, outcome, Vec::new(), None));
                if only_this_one {
                    continue;
                }
                break;
            }
        }
        let mut device = Device {
            io: &mut *io,
            col,
            index,
            list_limit,
            learned_extended_rate: false,
            replies: Vec::new(),
        };
        match device.read()? {
            Found::Mouse(mouse) => {
                results.push(mouse);
                found_mouse = true;
                // A wired mouse has no receiver slots to wait for.
                if DIRECT_INDEXES.contains(&index) {
                    break;
                }
            }
            Found::NotConfirmed(device) => results.push(device),
            Found::Nothing => {}
        }
    }
    Ok(found_mouse)
}

/// `None` for a read that failed but does not end the scan.
fn optional<T>(read: Result<T, ScanIoError>) -> Result<Option<T>, ScanIoError> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(error) => ProbeOutcome::from_error(error).map(|_| None),
    }
}

/// One device that answered a ping.
struct Device<'d, 'a> {
    io: &'d mut GuardedIo<'a>,
    col: &'d ScanCollection,
    index: u8,
    list_limit: Duration,
    /// The rate was read with `EXTENDED_REPORT_RATE`.
    learned_extended_rate: bool,
    /// Payloads in the order they were asked for, repeats included: they do not say what they
    /// answer, so the order is what explains them. There are never more than a few.
    replies: Vec<Vec<u8>>,
}

impl Device<'_, '_> {
    fn read(&mut self) -> Result<Found, ScanIoError> {
        let mut summary = HidppSummary {
            device_index: self.index,
            name: None,
            features: Vec::new(),
            features_complete: false,
            supported_rates: Vec::new(),
            onboard_profile: None,
        };
        match optional(self.device_type())?.flatten() {
            Some(TYPE_MOUSE | TYPE_TRACKBALL) => {}
            Some(other) if other != TYPE_RECEIVER && DIRECT_INDEXES.contains(&self.index) => {
                let note = format!("a device of type {other} answered, which is not a mouse");
                let outcome = ProbeOutcome::Answered { note };
                return Ok(Found::NotConfirmed(self.finish(outcome, summary)));
            }
            Some(_) => return Ok(Found::Nothing),
            None => {
                let note = "a device answered, but its type is unknown".to_string();
                let outcome = ProbeOutcome::Answered { note };
                return Ok(Found::NotConfirmed(self.finish(outcome, summary)));
            }
        }
        let outcome = match self.rate(&mut summary.supported_rates) {
            Ok(outcome) => outcome,
            // It is there: it has just said that it is a mouse.
            Err(ScanIoError::NoReply) => ProbeOutcome::Answered {
                note: "did not reply when asked for its report rate".to_string(),
            },
            // `GuardedIo` refuses a feature whose index is not plausible.
            Err(ScanIoError::NotAllowed) => ProbeOutcome::Unexpected,
            Err(error) => ProbeOutcome::from_error(error)?,
        };
        // Neither of these may lose the rate.
        summary.name = self.name()?;
        (summary.features, summary.features_complete) = self.features()?;
        if summary.features.contains(&ONBOARD_PROFILES) {
            summary.onboard_profile = optional(self.onboard_profile())?.flatten();
        }
        // The app drives the newer rate feature only.
        let app_has_code = self.learned_extended_rate;
        let mut mouse = self.finish(outcome, summary);
        mouse.app_has_code = app_has_code;
        Ok(Found::Mouse(mouse))
    }

    fn finish(&mut self, outcome: ProbeOutcome, summary: HidppSummary) -> ProbeResult {
        let replies = std::mem::take(&mut self.replies);
        result(self.col, outcome, replies, Some(summary))
    }

    fn ask(&mut self, feature: u16, function: u8, param: u8) -> Result<Payload, ScanIoError> {
        self.io
            .hidpp_request(self.col, self.index, feature, function, [param, 0, 0])
    }

    /// The feature's index, or 0 when the device does not have it.
    fn look_up(&mut self, feature: u16) -> Result<u8, ScanIoError> {
        let [high, low] = feature.to_be_bytes();
        let payload = self
            .io
            .hidpp_request(self.col, self.index, ROOT, 0, [high, low, 0])?;
        self.replies.push(payload.to_vec());
        Ok(payload[0])
    }

    /// `None` when the device has no feature that says it.
    fn device_type(&mut self) -> Result<Option<u8>, ScanIoError> {
        if self.look_up(DEVICE_NAME)? == 0 {
            return Ok(None);
        }
        let payload = self.ask(DEVICE_NAME, 2, 0)?;
        self.replies.push(payload.to_vec());
        Ok(Some(payload[0]))
    }

    /// Also fills `supported` when the device lists its rates.
    fn rate(&mut self, supported: &mut Vec<u32>) -> Result<ProbeOutcome, ScanIoError> {
        if self.look_up(REPORT_RATE)? == 0 {
            return match self.look_up(EXTENDED_REPORT_RATE)? {
                0 => Ok(ProbeOutcome::Answered {
                    note: "no report-rate feature was found".to_string(),
                }),
                1..=0x7F => self.extended_rate(supported),
                _ => Ok(ProbeOutcome::Unexpected),
            };
        }
        let payload = self.ask(REPORT_RATE, 1, 0)?;
        self.replies.push(payload.to_vec());
        if let Some(list) = optional(self.ask(REPORT_RATE, 0, 0))? {
            self.replies.push(list.to_vec());
            // Bit 0 stands for 1 ms, bit 1 for 2 ms and so on.
            let intervals = [8u8, 4, 2, 1].into_iter();
            let offered = intervals.filter(|ms| list[0] & (1 << (ms - 1)) != 0);
            *supported = offered.map(|ms| 1000 / u32::from(ms)).collect();
        }
        Ok(match payload[0] {
            ms @ (1 | 2 | 4 | 8) => ProbeOutcome::Rate {
                hz: 1000 / u32::from(ms),
            },
            _ => ProbeOutcome::Unexpected,
        })
    }

    fn extended_rate(&mut self, supported: &mut Vec<u32>) -> Result<ProbeOutcome, ScanIoError> {
        let connection = if DIRECT_INDEXES.contains(&self.index) {
            CONNECTION_WIRED
        } else {
            CONNECTION_WIRELESS
        };
        let payload = self.ask(EXTENDED_REPORT_RATE, 2, connection)?;
        self.replies.push(payload.to_vec());
        if let Some(list) = optional(self.ask(EXTENDED_REPORT_RATE, 1, 0))? {
            self.replies.push(list.to_vec());
            *supported = extended_rate_list(&list);
        }
        Ok(match extended_rate(payload[0]) {
            Some(hz) => {
                self.learned_extended_rate = true;
                ProbeOutcome::Rate { hz }
            }
            None => ProbeOutcome::Unexpected,
        })
    }

    fn onboard_profile(&mut self) -> Result<Option<bool>, ScanIoError> {
        if self.look_up(ONBOARD_PROFILES)? == 0 {
            return Ok(None);
        }
        let payload = self.ask(ONBOARD_PROFILES, 2, 0)?;
        self.replies.push(payload.to_vec());
        Ok(match payload[0] {
            MODE_ONBOARD => Some(true),
            MODE_HOST => Some(false),
            _ => None,
        })
    }

    /// As much of the name as could be read.
    fn name(&mut self) -> Result<Option<String>, ScanIoError> {
        let Some(length) = optional(self.ask(DEVICE_NAME, 0, 0))? else {
            return Ok(None);
        };
        let length = usize::from(length[0]).min(MAX_NAME_BYTES);
        let mut name = Vec::new();
        let mut previous = None;
        while name.len() < length {
            let Some(chunk) = optional(self.ask(DEVICE_NAME, 1, name.len() as u8))? else {
                break;
            };
            if chunk[0] == 0 || previous == Some(chunk) {
                break;
            }
            let wanted = chunk.len().min(length - name.len());
            name.extend_from_slice(&chunk[..wanted]);
            previous = Some(chunk);
        }
        let printable = |b: &u8| b.is_ascii_graphic() || *b == b' ';
        let name: String = name.into_iter().filter(printable).map(char::from).collect();
        let name = name.trim();
        Ok((!name.is_empty()).then(|| name.to_string()))
    }

    /// As much of the feature list as could be read, and whether that is all of it. The root
    /// feature is not in it.
    fn features(&mut self) -> Result<(Vec<u16>, bool), ScanIoError> {
        let started = Instant::now();
        let mut features = Vec::new();
        if !matches!(optional(self.look_up(FEATURE_LIST))?, Some(1..)) {
            return Ok((features, false));
        }
        let Some(count) = optional(self.ask(FEATURE_LIST, 0, 0))? else {
            return Ok((features, false));
        };
        let count = count[0];
        for index in 1..=count.min(MAX_FEATURES) {
            if started.elapsed() >= self.list_limit {
                break;
            }
            let Some(payload) = optional(self.ask(FEATURE_LIST, 1, index))? else {
                break;
            };
            let feature = u16::from_be_bytes([payload[0], payload[1]]);
            if feature == 0 || features.contains(&feature) {
                break;
            }
            features.push(feature);
        }
        // A device with this feature has at least one, so a count of 0 is not believed.
        let complete = count > 0 && features.len() == usize::from(count);
        Ok((features, complete))
    }
}
