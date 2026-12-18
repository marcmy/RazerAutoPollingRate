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

/// Runs `read` on each suitable collection until one gives a rate.
fn probe_collections(
    io: &mut GuardedIo<'_>,
    target: &ScanTarget,
    protocol: Protocol,
    suitable: impl Fn(&ScanCollection) -> bool,
    read: impl Fn(
        &mut GuardedIo<'_>,
        &ScanCollection,
        &mut Vec<Vec<u8>>,
    ) -> Result<ProbeOutcome, ScanIoError>,
) -> Result<Vec<ProbeResult>, ScanIoError> {
    let mut results = Vec::new();
    for col in &target.collections {
        // Collections that could not be read are listed elsewhere in the report.
        if col.read_error.is_some() || !suitable(col) {
            continue;
        }
        let mut replies = Vec::new();
        let outcome = read(io, col, &mut replies).or_else(ProbeOutcome::from_error)?;
        let found = matches!(outcome, ProbeOutcome::Rate { .. });
        results.push(ProbeResult {
            protocol,
            interface: col.interface,
            collection: col.collection,
            outcome,
            replies,
            tested_on_hardware: false,
            app_has_code: false,
            hidpp: None,
        });
        if found {
            break;
        }
    }
    Ok(results)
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

/// Where a settings reply holds the rate index, counted from the byte after the report ID, and
/// which of its bits count.
fn asus_rate_field(product_id: u16) -> Option<(usize, u8)> {
    match product_id {
        // Two DPI presets come first.
        0x1816 | 0x18CD | 0x1877 | 0x1845 | 0x1846 | 0x18B4 | 0x1847 => Some((8, 0xFF)),
        // Four DPI presets come first.
        0x1958 | 0x18E3 | 0x18E5 | 0x1A18 | 0x1A1A | 0x1A92 | 0x1A66 | 0x1A68 | 0x195E | 0x1960
        | 0x195C | 0x1979 | 0x1977 | 0x1947 | 0x1949 | 0x18E1 | 0x1A9B | 0x1A03 | 0x1C56
        | 0x1C57 => Some((12, 0xFF)),
        0x1A88 | 0x1AD7 => Some((12, 0x07)),
        _ => None,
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
    let suitable = |col: &ScanCollection| {
        let declared = if col.output_ids.is_empty() {
            report_id == 0
        } else {
            col.output_ids.contains(&report_id)
        };
        col.is_vendor_specific() && declared && usize::from(col.output_len) >= request.len()
    };
    let field = asus_rate_field(target.product_id);
    probe_collections(io, target, Protocol::Asus, suitable, |io, col, replies| {
        let request = padded(&request, col.output_len);
        // Replies to other commands are the brand's own software talking.
        let payload = |report: &[u8]| {
            report
                .strip_prefix(&[report_id])
                .filter(|p| p.starts_with(&ASUS_GET_SETTINGS) || p.starts_with(&ASUS_ERROR))
                .map(<[u8]>::to_vec)
        };
        let reply = io.output_exchange(col, &request, ASUS_REPLY_TIMEOUT, &mut |report| {
            remember_reply(replies, report);
            payload(report).is_some()
        })?;
        let payload = payload(&reply).unwrap_or_default();
        if payload.starts_with(&ASUS_ERROR) {
            return Ok(ProbeOutcome::NoReply);
        }
        Ok(match field {
            Some((offset, mask)) => rate_at(payload.get(offset).map(|byte| byte & mask)),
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

/// How many profiles a listed product can have. Other products use these chips for other things,
/// so they are not asked.
fn sinowealth_profiles(vendor_id: u16, product_id: u16) -> Option<u8> {
    match (vendor_id, product_id) {
        (0x258A, 0x0051) => Some(2),
        (0x258A, 0x0027 | 0x0029 | 0x0033 | 0x0036 | 0x1007) | (0x3794, 0xA000) => Some(1),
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
    let config_report = |col: &ScanCollection| {
        [0x04, 0x06]
            .into_iter()
            .find(|id| col.feature_ids.contains(id))
    };
    let suitable = |col: &ScanCollection| {
        usize::from(col.feature_len) >= SINOWEALTH_MIN_CONFIG
            && col.feature_ids.contains(&SINOWEALTH_COMMAND_REPORT)
            && config_report(col).is_some()
    };
    probe_collections(
        io,
        target,
        Protocol::SinoWealth,
        suitable,
        |io, col, replies| {
            let Some(report_id) = config_report(col) else {
                return Ok(ProbeOutcome::NotSupported);
            };
            let command = [SINOWEALTH_COMMAND_REPORT, SINOWEALTH_GET_CONFIG, 0, 0, 0, 0];
            let request = padded(&command, col.feature_len);
            for _ in 0..SINOWEALTH_MAX_SENDS {
                io.feature_set(col, &request)?;
                sleep(SHORT_WAIT);
                let reply = read_feature(io, col, report_id, replies)?;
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
const ROCCAT_READY_TRIES: usize = 10;
const ROCCAT_BUSY_WAIT: Duration = Duration::from_millis(100);

/// Where a settings report holds the rate index, counted from the report ID.
fn roccat_rate_offset(product_id: u16) -> Option<usize> {
    match product_id {
        0x2E22 | 0x2DC2 | 0x2DBE | 0x2DCB => Some(19),
        0x2E24 => Some(18),
        _ => None,
    }
}

/// Reads the settings of the profile in use. The mouse has to be told which profile to show, and
/// naming the one already in use changes nothing.
pub fn probe_roccat(
    io: &mut GuardedIo<'_>,
    target: &ScanTarget,
) -> Result<Vec<ProbeResult>, ScanIoError> {
    let Some(rate_offset) = roccat_rate_offset(target.product_id) else {
        return Ok(Vec::new());
    };
    let suitable = |col: &ScanCollection| {
        let needed = [
            ROCCAT_SELECT_REPORT,
            ROCCAT_PROFILE_REPORT,
            ROCCAT_SETTINGS_REPORT,
        ];
        col.feature_len >= 3 && needed.iter().all(|id| col.feature_ids.contains(id))
    };
    probe_collections(
        io,
        target,
        Protocol::Roccat,
        suitable,
        |io, col, replies| {
            let active = read_feature(io, col, ROCCAT_PROFILE_REPORT, replies)?;
            let profile = match active[..] {
                [ROCCAT_PROFILE_REPORT, _, profile @ 0..=ROCCAT_LAST_PROFILE, ..] => profile,
                _ => return Ok(ProbeOutcome::Unexpected),
            };
            let command = [ROCCAT_SELECT_REPORT, profile, ROCCAT_SELECT_SETTINGS];
            io.feature_set(col, &padded(&command, col.feature_len))?;
            if let Some(problem) = roccat_wait_ready(io, col, replies)? {
                return Ok(problem);
            }
            let settings = read_feature(io, col, ROCCAT_SETTINGS_REPORT, replies)?;
            Ok(match settings[..] {
                [ROCCAT_SETTINGS_REPORT, _, shown, ..] if shown == profile => {
                    rate_at(settings.get(rate_offset).copied())
                }
                _ => ProbeOutcome::Unexpected,
            })
        },
    )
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
