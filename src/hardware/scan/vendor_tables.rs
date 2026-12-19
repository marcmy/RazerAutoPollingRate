//! Reads the polling rate of ASUS, SinoWealth and Roccat mice. The report layouts come from
//! libratbag (MIT, see `THIRD_PARTY_NOTICES.md`). None of this has been tried on real hardware.
//!
//! The tables here decide how a reply is decoded. What may be sent is decided in `wire.rs`.

use std::thread::sleep;
use std::time::Duration;

use super::wire::{GuardedIo, ScanIoError};
use super::{remember_reply, ProbeOutcome, ProbeResult, Protocol, ScanCollection, ScanTarget};

/// The rates behind an index, for all three brands.
const RATES: [u32; 4] = [125, 250, 500, 1000];
/// Between a feature request and its reply, and between two looks at a mouse that isn't ready.
const SHORT_WAIT: Duration = Duration::from_millis(10);

/// `None` stands for a reply too short to hold the index.
fn rate_at(index: Option<u8>) -> ProbeOutcome {
    index
        .and_then(|i| RATES.get(usize::from(i)))
        .map_or(ProbeOutcome::Unexpected, |&hz| ProbeOutcome::Rate { hz })
}

fn answered(note: impl Into<String>) -> ProbeOutcome {
    ProbeOutcome::Answered { note: note.into() }
}

fn result(
    protocol: Protocol,
    col: Option<&ScanCollection>,
    outcome: ProbeOutcome,
    replies: Vec<Vec<u8>>,
) -> ProbeResult {
    ProbeResult {
        protocol,
        interface: col.and_then(|c| c.interface),
        collection: col.and_then(|c| c.collection),
        outcome,
        replies,
        tested_on_hardware: false,
        app_has_code: false,
        hidpp: None,
    }
}

/// Runs `read` on each candidate until one gives a rate. A result names the collection its
/// candidate comes with.
fn probe_each<T>(
    io: &mut GuardedIo<'_>,
    protocol: Protocol,
    candidates: &[(&ScanCollection, T)],
    read: impl Fn(&mut GuardedIo<'_>, &T, &mut Vec<Vec<u8>>) -> Result<ProbeOutcome, ScanIoError>,
) -> Result<Vec<ProbeResult>, ScanIoError> {
    let mut results = Vec::new();
    for (col, candidate) in candidates {
        let mut replies = Vec::new();
        let outcome = read(io, candidate, &mut replies).or_else(ProbeOutcome::from_error)?;
        let found = matches!(outcome, ProbeOutcome::Rate { .. });
        results.push(result(protocol, Some(col), outcome, replies));
        if found {
            break;
        }
    }
    Ok(results)
}

/// For a listed mouse on which no interface has every report the read needs.
fn reports_missing(protocol: Protocol) -> Vec<ProbeResult> {
    let error = "The expected reports were not found".to_string();
    vec![result(
        protocol,
        None,
        ProbeOutcome::Failed { error },
        Vec::new(),
    )]
}

/// The collections of one interface. Windows can split its report IDs over several of them.
/// Those that could not be read are left out, and listed elsewhere in the report.
struct Interface<'a>(Vec<&'a ScanCollection>);

impl<'a> Interface<'a> {
    fn all(target: &'a ScanTarget) -> Vec<Self> {
        let mut interfaces: Vec<Self> = Vec::new();
        for col in target.collections.iter().filter(|c| c.read_error.is_none()) {
            match interfaces
                .iter_mut()
                .find(|i| i.0[0].interface == col.interface)
            {
                Some(interface) => interface.0.push(col),
                None => interfaces.push(Self(vec![col])),
            }
        }
        interfaces
    }

    fn declares(&self, report_id: u8) -> bool {
        self.0.iter().any(|c| c.feature_ids.contains(&report_id))
    }

    /// The collection that declares this feature report, if its reports are long enough.
    fn feature(&self, report_id: u8, min_len: usize) -> Option<&'a ScanCollection> {
        self.0
            .iter()
            .copied()
            .find(|c| c.feature_ids.contains(&report_id) && usize::from(c.feature_len) >= min_len)
    }
}

/// `command` followed by zeros, as long as the collection's reports.
fn padded(command: &[u8], report_len: u16) -> Vec<u8> {
    let mut request = command.to_vec();
    request.resize(usize::from(report_len).max(command.len()), 0);
    request
}

/// Reads a whole feature report and keeps it.
fn read_feature(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    report_id: u8,
    replies: &mut Vec<Vec<u8>>,
) -> Result<Vec<u8>, ScanIoError> {
    let reply = io.feature_get(col, report_id, usize::from(col.feature_len))?;
    remember_reply(replies, &reply);
    Ok(reply)
}

const ASUS_REPLY_TIMEOUT: Duration = Duration::from_millis(250);
const ASUS_GET_SETTINGS: [u8; 2] = [0x12, 0x04];
/// The mouse is asleep or away from its receiver, or it rejected the request.
const ASUS_ERROR: [u8; 2] = [0xFF, 0xAA];

/// How many debounce times the mouse can choose from.
const ASUS_DEBOUNCE_TIMES: u8 = 8;

/// Where a settings reply holds the rate, counted from the byte after the report ID.
struct AsusLayout {
    rate: usize,
    /// Newer models keep the rate in the low three bits of one byte, and what the byte after each
    /// setting holds is not known. On the others each setting takes two bytes, low byte first.
    masked: bool,
}

fn asus_layout(product_id: u16) -> Option<AsusLayout> {
    let (rate, masked) = match product_id {
        // Two DPI presets come first.
        0x1816 | 0x18CD | 0x1877 | 0x1845 | 0x1846 | 0x18B4 | 0x1847 => (8, false),
        // Four DPI presets come first.
        0x1958 | 0x18E3 | 0x18E5 | 0x1A18 | 0x1A1A | 0x1A92 | 0x1A66 | 0x1A68 | 0x195E | 0x1960
        | 0x195C | 0x1979 | 0x1977 | 0x1947 | 0x1949 | 0x18E1 | 0x1A9B | 0x1A03 | 0x1C56
        | 0x1C57 => (12, false),
        0x1A88 | 0x1AD7 => (12, true),
        _ => return None,
    };
    Some(AsusLayout { rate, masked })
}

impl AsusLayout {
    /// ASUS's own software can ask for the DPI values instead, and that reply starts the same.
    /// Debounce and angle snapping follow the rate, so they have to make sense too.
    fn fits(&self, payload: &[u8]) -> bool {
        let Some(&[_, _, debounce, _, snapping]) =
            payload.get(self.rate..).and_then(<[u8]>::first_chunk)
        else {
            return false;
        };
        let high_bytes_are_zero = [1, 3, 5]
            .iter()
            .all(|i| payload.get(self.rate + i) == Some(&0));
        (self.masked || high_bytes_are_zero) && debounce < ASUS_DEBOUNCE_TIMES && snapping <= 1
    }

    fn outcome(&self, payload: &[u8]) -> ProbeOutcome {
        let mask = if self.masked { 0x07 } else { 0xFF };
        rate_at(payload.get(self.rate).map(|byte| byte & mask))
    }
}

/// Every ASUS mouse is asked, but the rate is decoded only for models with a known layout.
pub fn probe_asus(
    io: &mut GuardedIo<'_>,
    target: &ScanTarget,
) -> Result<Vec<ProbeResult>, ScanIoError> {
    // The Omni receiver and the mice behind it use report ID 3.
    let report_id = match target.product_id {
        0x1ACE | 0x1AD7 => 0x03,
        _ => 0x00,
    };
    let [command, argument] = ASUS_GET_SETTINGS;
    let request = [report_id, command, argument];
    let suitable = |col: &&ScanCollection| {
        let declared = if col.output_ids.is_empty() {
            report_id == 0
        } else {
            col.output_ids.contains(&report_id)
        };
        col.read_error.is_none()
            && col.is_vendor_specific()
            && declared
            && usize::from(col.output_len) >= request.len()
    };
    let candidates: Vec<_> = target
        .collections
        .iter()
        .filter(suitable)
        .map(|col| (col, col))
        .collect();
    let layout = asus_layout(target.product_id);
    probe_each(io, Protocol::Asus, &candidates, |io, col, replies| {
        let request = padded(&request, col.output_len);
        let mut mismatched = false;
        let reply = io.output_exchange(col, &request, ASUS_REPLY_TIMEOUT, &mut |report| {
            remember_reply(replies, report);
            let Some(payload) = report.strip_prefix(&[report_id]) else {
                return false;
            };
            if payload.starts_with(&ASUS_ERROR) {
                return true;
            }
            // Replies to other commands are the brand's own software talking.
            if !payload.starts_with(&ASUS_GET_SETTINGS) {
                return false;
            }
            let fits = layout.as_ref().is_none_or(|l| l.fits(payload));
            mismatched |= !fits;
            fits
        });
        let reply = match reply {
            Err(ScanIoError::NoReply) if mismatched => return Ok(ProbeOutcome::Unexpected),
            other => other?,
        };
        let payload = &reply[1..];
        Ok(match &layout {
            _ if payload.starts_with(&ASUS_ERROR) && mismatched => ProbeOutcome::Unexpected,
            _ if payload.starts_with(&ASUS_ERROR) => ProbeOutcome::NoReply,
            Some(layout) => layout.outcome(payload),
            None => answered("The mouse sent its settings, but their layout is not known"),
        })
    })
}

const SINOWEALTH_COMMAND_REPORT: u8 = 0x05;
const SINOWEALTH_GET_CONFIG: u8 = 0x11;
const SINOWEALTH_MAX_SENDS: usize = 3;
/// The shortest and longest configuration these mice send.
const SINOWEALTH_MIN_CONFIG: usize = 123;
const SINOWEALTH_MAX_CONFIG: usize = 167;

/// How many profiles a listed product can have. One of the mice sold as 1007 has a second mode,
/// which libratbag leaves out because it is empty on a new mouse. Other products use these chips
/// for other things, so they are not asked.
fn sinowealth_profiles(vendor_id: u16, product_id: u16) -> Option<u8> {
    match (vendor_id, product_id) {
        (0x258A, 0x0051 | 0x1007) => Some(2),
        (0x258A, 0x0027 | 0x0029 | 0x0033 | 0x0036) | (0x3794, 0xA000) => Some(1),
        _ => None,
    }
}

/// `HidD_GetFeature` gives no byte count, only a buffer as long as the collection's reports, so
/// the length of the configuration itself can't be checked. What lies past the longest one must
/// still be zero.
fn is_sinowealth_config(reply: &[u8], report_id: u8) -> bool {
    reply.starts_with(&[report_id, SINOWEALTH_GET_CONFIG])
        && reply.iter().skip(SINOWEALTH_MAX_CONFIG).all(|&b| b == 0)
}

pub fn probe_sinowealth(
    io: &mut GuardedIo<'_>,
    target: &ScanTarget,
) -> Result<Vec<ProbeResult>, ScanIoError> {
    let Some(profiles) = sinowealth_profiles(target.vendor_id, target.product_id) else {
        return Ok(Vec::new());
    };
    let command = [SINOWEALTH_COMMAND_REPORT, SINOWEALTH_GET_CONFIG, 0, 0, 0, 0];
    let candidates: Vec<_> = Interface::all(target)
        .iter()
        .filter_map(|interface| {
            let command_col = interface.feature(SINOWEALTH_COMMAND_REPORT, command.len())?;
            let report_id = if interface.declares(0x04) { 0x04 } else { 0x06 };
            let config_col = interface.feature(report_id, SINOWEALTH_MIN_CONFIG)?;
            Some((config_col, (command_col, config_col, report_id)))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(reports_missing(Protocol::SinoWealth));
    }
    probe_each(
        io,
        Protocol::SinoWealth,
        &candidates,
        |io, &(command_col, config_col, report_id), replies| {
            let request = padded(&command, command_col.feature_len);
            for _ in 0..SINOWEALTH_MAX_SENDS {
                io.feature_set(command_col, &request)?;
                sleep(SHORT_WAIT);
                let reply = read_feature(io, config_col, report_id, replies)?;
                if !is_sinowealth_config(&reply, report_id) {
                    continue;
                }
                // Indexes start at 1. The high bits are other settings.
                let index = reply.get(10).and_then(|byte| (byte & 0x0F).checked_sub(1));
                return Ok(match rate_at(index) {
                    // The command reads the first profile, which may not be the one in use.
                    ProbeOutcome::Rate { hz } if profiles > 1 => answered(format!(
                        "The first profile's stored rate is {hz} Hz, but this mouse can have \
                         two profiles and another may be in use"
                    )),
                    outcome => outcome,
                });
            }
            Ok(ProbeOutcome::Unexpected)
        },
    )
}

const ROCCAT_SELECT_REPORT: u8 = 0x04;
const ROCCAT_PROFILE_REPORT: u8 = 0x05;
const ROCCAT_SETTINGS_REPORT: u8 = 0x06;
const ROCCAT_SELECT_SETTINGS: u8 = 0x80;
const ROCCAT_LAST_PROFILE: u8 = 4;
/// The commands and the checks use three bytes.
const ROCCAT_MIN_LEN: usize = 3;
const ROCCAT_READY_TRIES: usize = 10;
const ROCCAT_BUSY_WAIT: Duration = Duration::from_millis(100);

struct RoccatLayout {
    /// The second byte of a settings report.
    marker: u8,
    /// Where a settings report holds the rate index, counted from the report ID.
    rate: usize,
}

fn roccat_layout(product_id: u16) -> Option<RoccatLayout> {
    let (marker, rate) = match product_id {
        0x2E22 | 0x2DC2 | 0x2DBE | 0x2DCB => (0x2B, 19),
        0x2E24 => (0x29, 18),
        _ => return None,
    };
    Some(RoccatLayout { marker, rate })
}

/// The collections that hold the three reports the read uses.
struct RoccatReports<'a> {
    select: &'a ScanCollection,
    profile: &'a ScanCollection,
    settings: &'a ScanCollection,
}

/// Reads the settings of the profile in use. The mouse has to be told which profile to show, and
/// naming the one already in use changes nothing.
pub fn probe_roccat(
    io: &mut GuardedIo<'_>,
    target: &ScanTarget,
) -> Result<Vec<ProbeResult>, ScanIoError> {
    let Some(layout) = roccat_layout(target.product_id) else {
        return Ok(Vec::new());
    };
    let candidates: Vec<_> = Interface::all(target)
        .iter()
        .filter_map(|interface| {
            let reports = RoccatReports {
                select: interface.feature(ROCCAT_SELECT_REPORT, ROCCAT_MIN_LEN)?,
                profile: interface.feature(ROCCAT_PROFILE_REPORT, ROCCAT_MIN_LEN)?,
                settings: interface.feature(ROCCAT_SETTINGS_REPORT, ROCCAT_MIN_LEN)?,
            };
            Some((reports.settings, reports))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(reports_missing(Protocol::Roccat));
    }
    probe_each(io, Protocol::Roccat, &candidates, |io, reports, replies| {
        // Windows reports success and fills in the report ID even when the mouse sent nothing, so
        // an empty reply must not pass for profile 0 or rate index 0.
        let active = read_feature(io, reports.profile, ROCCAT_PROFILE_REPORT, replies)?;
        let profile = match active[..] {
            [ROCCAT_PROFILE_REPORT, ref rest @ ..] if rest.iter().all(|&b| b == 0) => {
                return Ok(ProbeOutcome::Unexpected)
            }
            [ROCCAT_PROFILE_REPORT, _, profile @ 0..=ROCCAT_LAST_PROFILE, ..] => profile,
            _ => return Ok(ProbeOutcome::Unexpected),
        };
        let command = [ROCCAT_SELECT_REPORT, profile, ROCCAT_SELECT_SETTINGS];
        let request = padded(&command, reports.select.feature_len);
        io.feature_set(reports.select, &request)?;
        if let Some(problem) = roccat_wait_ready(io, reports.select, replies)? {
            return Ok(problem);
        }
        let settings = read_feature(io, reports.settings, ROCCAT_SETTINGS_REPORT, replies)?;
        if !settings.starts_with(&[ROCCAT_SETTINGS_REPORT, layout.marker, profile]) {
            return Ok(ProbeOutcome::Unexpected);
        }
        Ok(rate_at(settings.get(layout.rate).copied()))
    })
}

/// `None` once the mouse is ready, otherwise what went wrong. Takes about a second at most. Each
/// wait is followed by a read, which checks for cancellation.
fn roccat_wait_ready(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    replies: &mut Vec<Vec<u8>>,
) -> Result<Option<ProbeOutcome>, ScanIoError> {
    let mut wait = SHORT_WAIT;
    for _ in 0..ROCCAT_READY_TRIES {
        sleep(wait);
        let status = read_feature(io, col, ROCCAT_SELECT_REPORT, replies)?;
        wait = match status[..] {
            [ROCCAT_SELECT_REPORT, 1, ..] => return Ok(None),
            [ROCCAT_SELECT_REPORT, 2, ..] => {
                return Ok(Some(answered("The mouse rejected the request")))
            }
            [ROCCAT_SELECT_REPORT, 3, ..] => ROCCAT_BUSY_WAIT,
            [ROCCAT_SELECT_REPORT, ..] => SHORT_WAIT,
            _ => return Ok(Some(ProbeOutcome::Unexpected)),
        };
    }
    Ok(Some(answered("The mouse never said it was ready")))
}
