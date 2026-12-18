//! Reads a Pulsar mouse's stored polling rate. Only reads are sent: the active profile, then two
//! bytes at address 0.

use std::time::Duration;

use crate::hardware::devices::pulsar_device_spec;
use crate::hardware::pulsar_protocol::{
    build_command_packet, build_memory_read_packet, decode_polling_rate,
    parse_active_profile_reply, parse_memory_read_reply, value_complement, CMD_GET_ACTIVE_PROFILE,
    CMD_READ_MEMORY, POLLING_RATE_ADDRESS, REPORT_ID, REPORT_SIZE,
};

use super::wire::{GuardedIo, ScanIoError};
use super::{remember_reply, ProbeOutcome, ProbeResult, Protocol, ScanCollection, ScanTarget};

const REPLY_TIMEOUT: Duration = Duration::from_millis(250);

/// Vendor-specific, with 17-byte input and output reports that use report ID 8.
fn is_pulsar_collection(col: &ScanCollection) -> bool {
    col.read_error.is_none()
        && col.is_vendor_specific()
        && usize::from(col.input_len) == REPORT_SIZE
        && usize::from(col.output_len) == REPORT_SIZE
        && col.input_ids.contains(&REPORT_ID)
        && col.output_ids.contains(&REPORT_ID)
}

/// Stops at the first collection that gives a rate.
pub fn probe(io: &mut GuardedIo<'_>, target: &ScanTarget) -> Result<Vec<ProbeResult>, ScanIoError> {
    let tested_on_hardware = pulsar_device_spec(target.product_id).is_some();
    let mut results = Vec::new();
    for col in target
        .collections
        .iter()
        .filter(|c| is_pulsar_collection(c))
    {
        let (outcome, replies) = read_rate(io, col)?;
        let found = matches!(outcome, ProbeOutcome::Rate { .. });
        results.push(ProbeResult {
            protocol: Protocol::PulsarNordic,
            interface: col.interface,
            collection: col.collection,
            outcome,
            replies,
            tested_on_hardware,
            app_has_code: false,
            hidpp: None,
        });
        if found {
            break;
        }
    }
    Ok(results)
}

fn read_rate(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
) -> Result<(ProbeOutcome, Vec<Vec<u8>>), ScanIoError> {
    let mut replies = Vec::new();
    let profile = build_command_packet(CMD_GET_ACTIVE_PROFILE);
    if let Err(error) = exchange(io, col, &profile, &mut replies, &|r| {
        parse_active_profile_reply(r).is_ok()
    }) {
        return Ok((
            outcome_of(error, &replies, CMD_GET_ACTIVE_PROFILE, None)?,
            replies,
        ));
    }

    let Ok(read) = build_memory_read_packet(POLLING_RATE_ADDRESS, 2) else {
        let error = "The polling rate read could not be built".to_string();
        return Ok((ProbeOutcome::Failed { error }, replies));
    };
    let reply = match exchange(io, col, &read, &mut replies, &|r| {
        parse_memory_read_reply(r, POLLING_RATE_ADDRESS, 2).is_ok()
    }) {
        Ok(reply) => reply,
        Err(error) => {
            let outcome = outcome_of(error, &replies, CMD_READ_MEMORY, Some(POLLING_RATE_ADDRESS))?;
            return Ok((outcome, replies));
        }
    };
    let outcome = match parse_memory_read_reply(&reply, POLLING_RATE_ADDRESS, 2).as_deref() {
        // The mouse stores each value next to its complement.
        Ok(&[value, complement]) if complement == value_complement(value) => {
            decode_polling_rate(value)
                .map_or(ProbeOutcome::Unexpected, |hz| ProbeOutcome::Rate { hz })
        }
        _ => ProbeOutcome::Unexpected,
    };
    Ok((outcome, replies))
}

/// Like `ProbeOutcome::from_error`, except that an unanswered command is `Unexpected` when the
/// mouse did reply to it with something that failed its checks (a bad checksum or length). Replies
/// to other commands, or to other addresses, are somebody else's traffic.
fn outcome_of(
    error: ScanIoError,
    heard: &[Vec<u8>],
    command: u8,
    address: Option<u16>,
) -> Result<ProbeOutcome, ScanIoError> {
    let to_us = |r: &Vec<u8>| {
        r.first() == Some(&REPORT_ID)
            && r.get(1) == Some(&command)
            && address.is_none_or(|a| r.get(3..5).is_some_and(|b| b == a.to_be_bytes()))
    };
    if error == ScanIoError::NoReply && heard.iter().any(to_us) {
        return Ok(ProbeOutcome::Unexpected);
    }
    ProbeOutcome::from_error(error)
}

/// Sends `request` and keeps every report heard, but accepts only an answer to it. Traffic from
/// Pulsar's own software answers other commands or addresses, so `answers` rejects it.
fn exchange(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    request: &[u8],
    replies: &mut Vec<Vec<u8>>,
    answers: &dyn Fn(&[u8]) -> bool,
) -> Result<Vec<u8>, ScanIoError> {
    io.output_exchange(col, request, REPLY_TIMEOUT, &mut |report| {
        remember_reply(replies, report);
        answers(report)
    })
}
