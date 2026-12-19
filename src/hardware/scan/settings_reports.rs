//! Reads the settings reports a mouse of any brand declares, without knowing what they mean.
//!
//! This is a standard USB request that reads and changes nothing. It names only report IDs the
//! mouse itself lists, and only on vendor-specific collections.

use std::time::{Duration, Instant};

use super::wire::{GuardedIo, ScanIoError};
use super::{remember_reply, ProbeOutcome, ProbeResult, Protocol, ScanCollection, ScanTarget};

/// No further read starts after this, for a mouse that is slow to refuse each one.
const MAX_TIME: Duration = Duration::from_secs(10);

/// The collections that have settings reports to read.
pub(super) fn readable(target: &ScanTarget) -> impl Iterator<Item = &ScanCollection> {
    target
        .collections
        .iter()
        .filter(|c| c.is_vendor_specific() && c.read_error.is_none() && c.feature_len > 0)
}

/// Reads every declared settings report once. One result per collection that has any.
pub fn probe(io: &mut GuardedIo<'_>, target: &ScanTarget) -> Result<Vec<ProbeResult>, ScanIoError> {
    let deadline = Instant::now() + MAX_TIME;
    readable(target)
        .map(|col| read_collection(io, col, deadline))
        .collect()
}

fn read_collection(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    deadline: Instant,
) -> Result<ProbeResult, ScanIoError> {
    // A collection that declares no report IDs has one report, with ID 0.
    let ids = match col.feature_ids.as_slice() {
        [] => &[0],
        ids => ids,
    };
    let mut replies = Vec::new();
    let mut read = 0;
    let mut not_read = Vec::new();
    let mut last_error = None;
    for &id in ids {
        if Instant::now() >= deadline {
            not_read.push(id);
            last_error = last_error.or_else(|| Some("Out of time".to_string()));
            continue;
        }
        match io.feature_get(col, id, usize::from(col.feature_len)) {
            Ok(reply) => {
                read += 1;
                remember_reply(&mut replies, &reply);
            }
            Err(e @ (ScanIoError::Cancelled | ScanIoError::Unplugged)) => return Err(e),
            Err(e) => {
                not_read.push(id);
                last_error = Some(e.to_string());
            }
        }
    }
    let mut note = format!("Read {read} of {} settings reports.", ids.len());
    if !not_read.is_empty() {
        let not_read: Vec<String> = not_read.iter().map(|id| format!("{id:02X}")).collect();
        note.push_str(&format!(" Not read: {}.", not_read.join(" ")));
    }
    let outcome = match last_error {
        Some(error) if read == 0 => ProbeOutcome::Failed { error },
        Some(error) => ProbeOutcome::Answered {
            note: format!("{note} Last error: {error}"),
        },
        None => ProbeOutcome::Answered { note },
    };
    Ok(ProbeResult {
        protocol: Protocol::SettingsReports,
        interface: col.interface,
        collection: col.collection,
        outcome,
        replies,
        tested_on_hardware: false,
        app_has_code: false,
        hidpp: None,
    })
}
