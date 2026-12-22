//! Reads a Razer mouse's polling rate with the two known read commands: the current HyperPolling
//! one (`0xC0`), then, only if no collection gave a rate, the classic one (`0x8E`).
//!
//! `GuardedIo` tries each send once, so the retries are here. Every wait is at most 100 ms and is
//! followed by a read that checks for cancellation, so a cancel is noticed within a second.

use std::thread::sleep;
use std::time::Duration;

use crate::config::rates::get_rate_for_report_byte;
use crate::hardware::devices::razer_device_spec;
use crate::hardware::razer_reports::{get_razer_report, RAZER_REPORT_LENGTH};

use super::wire::{GuardedIo, ScanIoError};
use super::{remember_reply, ProbeOutcome, ProbeResult, Protocol, ScanCollection, ScanTarget};

/// A feature report is the report ID followed by the 90-byte report. A collection may declare a
/// longer one, and then the whole length is sent and read.
const MIN_FEATURE_LEN: usize = RAZER_REPORT_LENGTH + 1;
/// The transaction ID both requests use. A reply that echoes another one is not ours.
const TRANSACTION_ID: u8 = 0x1F;
/// The mouse needs a moment before its reply is there.
const REPLY_WAIT: Duration = Duration::from_millis(100);
const BUSY_WAIT: Duration = Duration::from_millis(50);
/// At most this many sends per command and collection.
const MAX_SENDS: usize = 3;
/// A busy mouse is read again, without a new send, until it has been read this many times.
const MAX_READS: usize = 4;

const STATUS_BUSY: u8 = 1;
const STATUS_OK: u8 = 2;
const STATUS_NOT_SUPPORTED: u8 = 5;

#[derive(Clone, Copy)]
enum Command {
    /// HyperPolling: byte 9 of the reply is a rate code.
    Current,
    /// Byte 9 of the reply is the polling interval in milliseconds.
    Classic,
}

impl Command {
    fn id(self) -> u8 {
        match self {
            Self::Current => 0xC0,
            Self::Classic => 0x8E,
        }
    }

    fn protocol(self) -> Protocol {
        match self {
            Self::Current => Protocol::RazerHyperPolling,
            Self::Classic => Protocol::RazerClassic,
        }
    }

    /// The first argument of the request, which the reply is expected to echo.
    fn argument(self) -> u8 {
        match self {
            Self::Current => 0x00,
            Self::Classic => 0x01,
        }
    }

    /// The feature report to send: the report ID, then the same report the allowlist holds,
    /// padded with zeros to the collection's report length.
    fn request(self, len: usize) -> Vec<u8> {
        let report = match self {
            Self::Current => get_razer_report(TRANSACTION_ID, 0x00, 0xC0, 0x01, self.argument(), 0),
            Self::Classic => get_razer_report(TRANSACTION_ID, 0x00, 0x8E, 0x02, self.argument(), 0),
        };
        let mut request = [&[0x00], report.as_slice()].concat();
        request.resize(len.max(MIN_FEATURE_LEN), 0);
        request
    }

    fn outcome(self, value: u8) -> ProbeOutcome {
        let hz = match self {
            Self::Current => get_rate_for_report_byte(value),
            Self::Classic => match value {
                1 | 2 | 4 | 8 => Some(1000 / u32::from(value)),
                _ => None,
            },
        };
        hz.map_or(ProbeOutcome::Unexpected, |hz| ProbeOutcome::Rate { hz })
    }
}

/// What a reply says, once it is known to answer the command.
enum Reply {
    Busy,
    NotSupported,
    Value(u8),
    /// Answers the command, but echoes another transaction ID or first argument than the request
    /// had. Another program's reply to the same command looks like this, and so might a mouse
    /// that does not echo them.
    NotEchoed,
    /// Wrong length, an echo of another command, a bad checksum or an unknown status.
    Invalid,
}

fn check(command: Command, feature_report: &[u8]) -> Reply {
    let Some(report) = feature_report
        .strip_prefix(&[0x00])
        .and_then(|r| r.get(..RAZER_REPORT_LENGTH))
    else {
        return Reply::Invalid;
    };
    let checksum = report[2..88].iter().fold(0, |crc, byte| crc ^ byte);
    // Bytes 6 and 7 echo the command class and ID. Another program's reply echoes its own.
    if report[6..8] != [0x00, command.id()] || report[88] != checksum {
        return Reply::Invalid;
    }
    if !matches!(report[0], STATUS_OK | STATUS_BUSY | STATUS_NOT_SUPPORTED) {
        return Reply::Invalid;
    }
    if report[1] != TRANSACTION_ID || report[8] != command.argument() {
        return Reply::NotEchoed;
    }
    match report[0] {
        STATUS_OK => Reply::Value(report[9]),
        STATUS_BUSY => Reply::Busy,
        _ => Reply::NotSupported,
    }
}

/// Command `0xC0` on every suitable collection first, then `0x8E` on each. Stops at the first
/// rate.
pub fn probe(io: &mut GuardedIo<'_>, target: &ScanTarget) -> Result<Vec<ProbeResult>, ScanIoError> {
    // Collections that could not be read are listed elsewhere in the report.
    let suitable: Vec<&ScanCollection> = target
        .collections
        .iter()
        .filter(|c| c.read_error.is_none() && usize::from(c.feature_len) >= MIN_FEATURE_LEN)
        .collect();
    // Only the HyperPolling read on mice the app already drives has been tried on hardware.
    let known_product = razer_device_spec(target.product_id).is_some();
    let mut results = Vec::new();
    for command in [Command::Current, Command::Classic] {
        for &col in &suitable {
            let (outcome, replies) = read_rate(io, col, command)?;
            let found = matches!(outcome, ProbeOutcome::Rate { .. });
            results.push(ProbeResult {
                protocol: command.protocol(),
                interface: col.interface,
                collection: col.collection,
                outcome,
                replies,
                tested_on_hardware: matches!(command, Command::Current) && known_product,
                app_has_code: matches!(command, Command::Current),
                hidpp: None,
            });
            if found {
                return Ok(results);
            }
        }
    }
    Ok(results)
}

/// How one send went.
enum Step {
    Done(ProbeOutcome),
    /// Worth sending again.
    Retry(ProbeOutcome),
}

fn read_rate(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    command: Command,
) -> Result<(ProbeOutcome, Vec<Vec<u8>>), ScanIoError> {
    let request = command.request(usize::from(col.feature_len));
    let mut replies = Vec::new();
    let mut outcome = ProbeOutcome::NoReply;
    for _ in 0..MAX_SENDS {
        match send_and_read(io, col, command, &request, &mut replies)? {
            Step::Done(done) => return Ok((done, replies)),
            // Keep the most informative of the replies seen.
            Step::Retry(last) if rank(&last) >= rank(&outcome) => outcome = last,
            Step::Retry(_) => {}
        }
    }
    Ok((outcome, replies))
}

fn rank(outcome: &ProbeOutcome) -> u8 {
    match outcome {
        ProbeOutcome::Answered { .. } => 2,
        ProbeOutcome::Unexpected => 1,
        _ => 0,
    }
}

fn send_and_read(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    command: Command,
    request: &[u8],
    replies: &mut Vec<Vec<u8>>,
) -> Result<Step, ScanIoError> {
    let settle = |error| {
        Ok(match ProbeOutcome::from_error(error)? {
            ProbeOutcome::NoReply => Step::Retry(ProbeOutcome::NoReply),
            other => Step::Done(other),
        })
    };
    if let Err(error) = io.feature_set(col, request) {
        return settle(error);
    }
    sleep(REPLY_WAIT);
    for read in 0..MAX_READS {
        let reply = match io.feature_get(col, 0x00, request.len()) {
            Ok(reply) => reply,
            Err(error) => return settle(error),
        };
        remember_reply(replies, &reply);
        match check(command, &reply) {
            Reply::Value(value) => return Ok(Step::Done(command.outcome(value))),
            Reply::NotSupported => return Ok(Step::Done(ProbeOutcome::NotSupported)),
            Reply::Invalid => return Ok(Step::Retry(ProbeOutcome::Unexpected)),
            Reply::NotEchoed => {
                return Ok(Step::Retry(ProbeOutcome::Answered {
                    note: "The reply's transaction ID or argument did not match the request, \
                           so its value was not used"
                        .to_string(),
                }))
            }
            // Busy means read again, not send again.
            Reply::Busy if read + 1 < MAX_READS => sleep(BUSY_WAIT),
            Reply::Busy => {}
        }
    }
    Ok(Step::Done(ProbeOutcome::Answered {
        note: "The mouse stayed busy".to_string(),
    }))
}
