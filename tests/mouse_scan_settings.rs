//! Reading the settings reports a mouse of any brand declares, against the fake device.

mod common;

use common::scan_fixtures::{fake, guarded, vendor_collection, wire_target};
use razerautopollingrate::hardware::scan::settings_reports::probe;
use razerautopollingrate::hardware::scan::wire::{CancelFlag, GuardedIo, ScanIoError};
use razerautopollingrate::hardware::scan::{ProbeOutcome, Protocol, ScanTarget};

/// An unknown brand whose vendor-specific collection declares reports 0x04 and 0x05.
fn unknown() -> ScanTarget {
    let mut t = wire_target(0x1038, 0x1234);
    t.collections[1].feature_ids = vec![0x04, 0x05];
    t
}

#[test]
fn reads_every_declared_report_and_sends_nothing() {
    let t = unknown();
    let hid = fake(&t);
    hid.on_feature(&[], &[0x04, 0x01, 0x02]);
    let results = probe(&mut guarded(&hid, &t), &t).unwrap();

    let [result] = &results[..] else {
        panic!("only the vendor-specific collection counts: {results:?}");
    };
    assert_eq!(result.protocol, Protocol::SettingsReports);
    assert_eq!(result.interface, Some(1));
    assert_eq!(
        result.outcome,
        ProbeOutcome::Answered {
            note: "Read 2 of 2 settings reports.".to_string()
        }
    );
    assert!(result.replies[0].starts_with(&[0x04, 0x01, 0x02]));
    assert!(hid.sent().is_empty());
    assert!(!hid.opened().contains(&t.collections[0].path));
}

#[test]
fn skips_collections_without_readable_reports() {
    let mut t = unknown();
    t.collections[1].feature_len = 0;
    t.collections.push(vendor_collection(0x1038, 0x1234, 2));
    t.collections[2].feature_len = 8;
    t.collections[2].read_error = Some(5);
    let hid = fake(&t);
    assert_eq!(probe(&mut guarded(&hid, &t), &t), Ok(Vec::new()));
    assert!(hid.opened().is_empty());
}

#[test]
fn refused_reads_are_a_failure_but_cancel_and_unplug_end_the_scan() {
    let t = unknown();
    let hid = fake(&t);
    hid.fail_with(5);
    let results = probe(&mut guarded(&hid, &t), &t).unwrap();
    assert!(matches!(results[0].outcome, ProbeOutcome::Failed { .. }));
    assert!(results[0].replies.is_empty());

    let hid = fake(&t);
    hid.fail_with(1167);
    let unplugged = probe(&mut guarded(&hid, &t), &t);
    assert_eq!(unplugged, Err(ScanIoError::Unplugged));

    let cancel = CancelFlag::default();
    cancel.cancel();
    let hid = fake(&t);
    let cancelled = probe(&mut GuardedIo::new(&hid, &t, cancel), &t);
    assert_eq!(cancelled, Err(ScanIoError::Cancelled));
}
