//! Reads a Logitech mouse's polling rate, name and feature list over HID++ 2.0.
//!
//! A wired mouse answers at device index `0xFF` or `0x00`. A receiver carries up to six devices at
//! `1..=6`, not all of them mice. `GuardedIo` does the framing and the retries, and refuses a
//! device once its feature lookups can no longer be trusted. Its unit ID (feature `0x0003`) and
//! the receiver's pairing information are never read.

use super::wire::{GuardedIo, ScanIoError};
use super::{HidppSummary, ProbeOutcome, ProbeResult, Protocol, ScanCollection, ScanTarget};

const REPORT_ID: u8 = 0x11;
const REPORT_LEN: u16 = 20;

const DIRECT_INDEXES: [u8; 2] = [0xFF, 0x00];
const RECEIVER_SLOTS: std::ops::RangeInclusive<u8> = 1..=6;

const ROOT: u16 = 0x0000;
const FEATURE_LIST: u16 = 0x0001;
const DEVICE_NAME: u16 = 0x0005;
const REPORT_RATE: u16 = 0x8060;
const NEWER_REPORT_RATE: u16 = 0x8061;

/// A live device sends this back.
const PING: u8 = 0x5A;
const TYPE_MOUSE: u8 = 3;

/// Limits on what a device can make the scan read.
const MAX_NAME_BYTES: usize = 64;
const MAX_FEATURES: u8 = 127;

type Payload = [u8; 16];

/// What is at a device index.
enum Found {
    Mouse(ProbeResult),
    /// It answered, but did not say what it is.
    UnknownType(ProbeResult),
    /// Nothing, or a device that is not a mouse.
    Nothing,
}

/// Stops at the first collection with a mouse, because the others lead to the same devices. If no
/// device gave a result, there is one result that says so.
pub fn probe(io: &mut GuardedIo<'_>, target: &ScanTarget) -> Result<Vec<ProbeResult>, ScanIoError> {
    let mut results = Vec::new();
    let mut nothing: Option<ProbeResult> = None;
    for col in target.collections.iter().filter(|c| is_hidpp(c)) {
        let (found_mouse, failure) = sweep(io, col, &mut results)?;
        if found_mouse {
            break;
        }
        // A collection that could not be used says more than one that stayed silent.
        if nothing.is_none() || failure.is_some() {
            let outcome = failure.unwrap_or(ProbeOutcome::NoReply);
            nothing = Some(result(col, outcome, Vec::new(), None));
        }
    }
    if results.is_empty() {
        results.extend(nothing);
    }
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

/// Checks every device index. Returns whether a mouse was found, and the failure that ended the
/// sweep early, if any.
fn sweep(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    results: &mut Vec<ProbeResult>,
) -> Result<(bool, Option<ProbeOutcome>), ScanIoError> {
    let mut found_mouse = false;
    for index in DIRECT_INDEXES.into_iter().chain(RECEIVER_SLOTS) {
        match io.hidpp_request(col, index, ROOT, 1, [0, 0, PING]) {
            Ok(payload) if payload[2] == PING => {}
            Ok(_) | Err(ScanIoError::NoReply) => continue,
            Err(error) if is_error_reply(&error) => continue,
            // The collection itself is unusable, so the other indexes would fail too.
            Err(error) => return Ok((found_mouse, Some(ProbeOutcome::from_error(error)?))),
        }
        let mut device = Device {
            io: &mut *io,
            col,
            index,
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
            Found::UnknownType(device) => results.push(device),
            Found::Nothing => {}
        }
    }
    Ok((found_mouse, None))
}

/// True when a device answered with a HID++ error, rather than the request failing on the way.
/// `GuardedIo` tells the two apart only in the text.
fn is_error_reply(error: &ScanIoError) -> bool {
    matches!(error, ScanIoError::Transport(text) if text.starts_with("HID++ error"))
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
        };
        match optional(self.device_type())?.flatten() {
            Some(TYPE_MOUSE) => {}
            Some(_) => return Ok(Found::Nothing),
            None => {
                let note = "a device answered, but its type is unknown".to_string();
                let outcome = ProbeOutcome::Answered { note };
                return Ok(Found::UnknownType(self.finish(outcome, summary)));
            }
        }
        let outcome = match self.rate() {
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
        summary.features = self.features()?;
        Ok(Found::Mouse(self.finish(outcome, summary)))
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

    fn rate(&mut self) -> Result<ProbeOutcome, ScanIoError> {
        if self.look_up(REPORT_RATE)? == 0 {
            let note = match self.look_up(NEWER_REPORT_RATE)? {
                0 => "no report-rate feature was found",
                1..=0x7F => "has the newer report-rate feature 0x8061",
                _ => return Ok(ProbeOutcome::Unexpected),
            };
            return Ok(ProbeOutcome::Answered {
                note: note.to_string(),
            });
        }
        let payload = self.ask(REPORT_RATE, 1, 0)?;
        self.replies.push(payload.to_vec());
        Ok(match payload[0] {
            ms @ (1 | 2 | 4 | 8) => ProbeOutcome::Rate {
                hz: 1000 / u32::from(ms),
            },
            _ => ProbeOutcome::Unexpected,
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

    /// As much of the feature list as could be read. The root feature is not in it.
    fn features(&mut self) -> Result<Vec<u16>, ScanIoError> {
        let mut features = Vec::new();
        if !matches!(optional(self.look_up(FEATURE_LIST))?, Some(1..)) {
            return Ok(features);
        }
        let Some(count) = optional(self.ask(FEATURE_LIST, 0, 0))? else {
            return Ok(features);
        };
        for index in 1..=count[0].min(MAX_FEATURES) {
            let Some(payload) = optional(self.ask(FEATURE_LIST, 1, index))? else {
                break;
            };
            let feature = u16::from_be_bytes([payload[0], payload[1]]);
            if feature == 0 || features.contains(&feature) {
                break;
            }
            features.push(feature);
        }
        Ok(features)
    }
}
