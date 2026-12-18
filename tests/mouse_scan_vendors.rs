//! ASUS, SinoWealth and Roccat reads against the fake device.

mod common;

use std::time::{Duration, Instant};

use common::scan_fixtures::{collection, fake, guarded, mouse_path, padded, target};
use common::scripted_hid::ScriptedHid;
use razerautopollingrate::hardware::scan::vendor_tables::{
    probe_asus, probe_roccat, probe_sinowealth,
};
use razerautopollingrate::hardware::scan::wire::{CancelFlag, GuardedIo, ScanIoError};
use razerautopollingrate::hardware::scan::{
    ProbeOutcome, ProbeResult, Protocol, ScanCollection, ScanTarget,
};

const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;

fn rate(hz: u32) -> ProbeOutcome {
    ProbeOutcome::Rate { hz }
}

/// A standard mouse collection, then a vendor-specific one for the test to shape.
fn two_collections(vid: u16, pid: u16, shape: impl Fn(&mut ScanCollection)) -> ScanTarget {
    let mouse = collection(&mouse_path(vid, pid, 0, "7&1"), Some(0), None, 0x01, 0x02);
    let mut vendor = collection(&mouse_path(vid, pid, 1, "7&1"), Some(1), None, 0xFF01, 1);
    shape(&mut vendor);
    target(vid, pid, "S1", vec![mouse, vendor])
}

/// Puts a second vendor-specific collection, like the first, behind it.
fn add_third(t: &mut ScanTarget) {
    let mut third = t.collections[1].clone();
    third.path = mouse_path(t.vendor_id, t.product_id, 2, "7&1");
    third.interface = Some(2);
    t.collections.push(third);
}

/// The only result, after checking what is the same for every one of these brands.
fn only(results: Vec<ProbeResult>, protocol: Protocol) -> ProbeResult {
    assert_eq!(results.len(), 1, "{results:?}");
    let result = results.into_iter().next().unwrap();
    assert_eq!(result.protocol, protocol);
    assert_eq!((result.interface, result.collection), (Some(1), None));
    assert!(!result.tested_on_hardware && !result.app_has_code && result.hidpp.is_none());
    result
}

fn note(outcome: &ProbeOutcome) -> &str {
    match outcome {
        ProbeOutcome::Answered { note } => note,
        other => panic!("expected Answered, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// ASUS
// ---------------------------------------------------------------------------------------------

const ASUS_REQUEST: [u8; 3] = [0x00, 0x12, 0x04];
const ASUS_OFFSET_8: [u16; 7] = [0x1816, 0x18CD, 0x1877, 0x1845, 0x1846, 0x18B4, 0x1847];
const ASUS_OFFSET_12: [u16; 20] = [
    0x1958, 0x18E3, 0x18E5, 0x1A18, 0x1A1A, 0x1A92, 0x1A66, 0x1A68, 0x195E, 0x1960, 0x195C, 0x1979,
    0x1977, 0x1947, 0x1949, 0x18E1, 0x1A9B, 0x1A03, 0x1C56, 0x1C57,
];

/// A made-up settings reply in the Gladius II layout. Two DPI values follow the header, then the rate index (2).
#[rustfmt::skip]
const GLADIUS_REPLY: [u8; 65] = [
    0x00, // report ID
    0x12, 0x04, 0x00, 0x00, 0x0F, 0x00, 0x1F, 0x00,
    0x02, 0x00, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

/// A made-up settings reply in the Keris layout. Four DPI values follow the header, then the rate index (3).
#[rustfmt::skip]
const KERIS_REPLY: [u8; 65] = [
    0x00, // report ID
    0x12, 0x04, 0x00, 0x00, 0x07, 0x00, 0x0F, 0x00, 0x1F, 0x00, 0x3F, 0x00,
    0x03, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

fn asus_target(pid: u16) -> ScanTarget {
    two_collections(0x0B05, pid, |c| {
        (c.input_len, c.output_len) = (65, 65);
    })
}

/// Mice behind the Omni receiver use report ID 3 and one byte less.
fn omni_target(pid: u16) -> ScanTarget {
    two_collections(0x0B05, pid, |c| {
        (c.input_len, c.output_len) = (64, 64);
        c.input_ids = vec![0x03];
        c.output_ids = vec![0x03];
    })
}

fn asus(t: &ScanTarget, replies: &[&[u8]]) -> (ProbeResult, Vec<Vec<u8>>) {
    let hid = fake(t);
    let replies = replies.iter().map(|r| r.to_vec()).collect();
    hid.on_output(&[], replies);
    let results = probe_asus(&mut guarded(&hid, t), t).unwrap();
    (only(results, Protocol::Asus), hid.sent())
}

#[test]
fn asus_listed_models_decode_and_unlisted_models_are_clues() {
    for pid in ASUS_OFFSET_8 {
        let (result, sent) = asus(&asus_target(pid), &[&GLADIUS_REPLY]);
        assert_eq!(result.outcome, rate(500), "{pid:04X}");
        assert_eq!(result.replies, [GLADIUS_REPLY.to_vec()]);
        assert_eq!(sent, [padded(&ASUS_REQUEST, 65)]);
    }
    for pid in ASUS_OFFSET_12 {
        let (result, _) = asus(&asus_target(pid), &[&KERIS_REPLY]);
        assert_eq!(result.outcome, rate(1000), "{pid:04X}");
    }

    // A model nobody has listed, even though a rate could be guessed.
    let (result, _) = asus(&asus_target(0x1BAD), &[&KERIS_REPLY]);
    assert!(note(&result.outcome).contains("not known"));
    assert_eq!(result.replies, [KERIS_REPLY.to_vec()]);
}

#[test]
fn asus_newer_models_keep_the_rate_in_the_low_three_bits() {
    let mut wired = KERIS_REPLY;
    wired[13] = 0xF9;
    let (result, _) = asus(&asus_target(0x1A88), &[&wired]);
    assert_eq!(result.outcome, rate(250));

    // The same bits are not masked on the older models.
    let (result, _) = asus(&asus_target(0x195C), &[&wired]);
    assert_eq!(result.outcome, ProbeOutcome::Unexpected);

    let mut omni = wired[..64].to_vec();
    omni[0] = 0x03;
    let (result, sent) = asus(&omni_target(0x1AD7), &[&omni]);
    assert_eq!(result.outcome, rate(250));
    assert_eq!(sent, [padded(&[0x03, 0x12, 0x04], 64)]);

    // The receiver itself does not say which mouse is behind it.
    let (result, _) = asus(&omni_target(0x1ACE), &[&omni]);
    note(&result.outcome);
}

#[test]
fn asus_sleeping_mouse_reports_no_reply() {
    let asleep = padded(&[0x00, 0xFF, 0xAA], 65);
    let (result, sent) = asus(&asus_target(0x195C), &[&asleep]);
    assert_eq!(result.outcome, ProbeOutcome::NoReply);
    assert_eq!(result.replies, [asleep]);
    assert_eq!(sent.len(), 1);
}

#[test]
fn asus_replies_to_other_commands_are_never_a_rate() {
    // Button data, which the brand's own software may be asking for.
    let mut foreign = KERIS_REPLY;
    foreign[2] = 0x05;
    let (result, sent) = asus(&asus_target(0x195C), &[&foreign, &KERIS_REPLY]);
    assert_eq!(result.outcome, rate(1000));
    assert_eq!(result.replies, [foreign.to_vec(), KERIS_REPLY.to_vec()]);
    assert_eq!(sent.len(), 1);

    // Nothing but such replies, and one under another report ID.
    let mut other_id = KERIS_REPLY;
    other_id[0] = 0x07;
    let (result, sent) = asus(&asus_target(0x195C), &[&foreign, &other_id]);
    assert_eq!(result.outcome, ProbeOutcome::NoReply);
    assert_eq!(result.replies, [foreign.to_vec(), other_id.to_vec()]);
    assert_eq!(sent.len(), 3);
}

#[test]
fn asus_short_replies_and_bad_indexes_are_unexpected() {
    let (result, _) = asus(&asus_target(0x195C), &[&KERIS_REPLY[..13]]);
    assert_eq!(result.outcome, ProbeOutcome::Unexpected);
    let (result, _) = asus(&asus_target(0x1845), &[&GLADIUS_REPLY[..3]]);
    assert_eq!(result.outcome, ProbeOutcome::Unexpected);

    let mut bad = KERIS_REPLY;
    bad[13] = 4;
    let (result, _) = asus(&asus_target(0x195C), &[&bad]);
    assert_eq!(result.outcome, ProbeOutcome::Unexpected);
}

#[test]
fn asus_uses_only_suitable_collections_and_stops_at_the_first_rate() {
    let mut t = asus_target(0x195C);
    add_third(&mut t);
    let (result, sent) = asus(&t, &[&KERIS_REPLY]);
    assert_eq!(result.outcome, rate(1000));
    assert_eq!(sent.len(), 1);

    // Not read, wrong report ID, not vendor-specific, no output reports.
    let unsuitable: [fn(&mut ScanCollection); 4] = [
        |c| c.read_error = Some(5),
        |c| c.output_ids = vec![0x03],
        |c| c.usage_page = 0x0C,
        |c| c.output_len = 0,
    ];
    for spoil in unsuitable {
        let mut t = asus_target(0x195C);
        spoil(&mut t.collections[1]);
        let hid = fake(&t);
        assert_eq!(probe_asus(&mut guarded(&hid, &t), &t), Ok(Vec::new()));
        assert!(hid.sent().is_empty() && hid.opened().is_empty());
    }
}

// ---------------------------------------------------------------------------------------------
// SinoWealth
// ---------------------------------------------------------------------------------------------

const SINO_LEN: u16 = 520;
/// Where a config report can no longer hold anything.
const SINO_TAIL: usize = 167;

/// A made-up 131-byte config report. Byte 10 is `0x03`: flags 0, rate index 3.
#[rustfmt::skip]
const SINO_REPLY: [u8; 131] = [
    0x04, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x03, 0x24, 0xF0,
    0x03, 0x07, 0x0F, 0x1F, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xFF, 0xFF, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0xFF, 0x00, 0xFF, 0xFF, 0x00, 0xFF,
    0x00, 0x40, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x01, 0x42, 0x01, 0x40, 0xFF, 0x00, 0x00, 0x42, 0x07,
    0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF,
    0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x42, 0x42, 0x40, 0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF, 0x00, 0xFF,
    0x00, 0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x42, 0xFF, 0x00, 0x00, 0x00, 0x00, 0xFF, 0x42, 0x42, 0x42,
    0xFF, 0x00, 0x00, 0x01, 0x00, 0x00,
];

fn sino_target(vid: u16, pid: u16) -> ScanTarget {
    two_collections(vid, pid, |c| {
        c.feature_len = SINO_LEN;
        c.feature_ids = vec![0x04, 0x05];
    })
}

fn sino(t: &ScanTarget, hid: &ScriptedHid) -> ProbeResult {
    let results = probe_sinowealth(&mut guarded(hid, t), t).unwrap();
    only(results, Protocol::SinoWealth)
}

/// What a wired Model O gives for this reply.
fn sino_outcome(reply: &[u8]) -> ProbeOutcome {
    let t = sino_target(0x258A, 0x0036);
    let hid = fake(&t);
    hid.on_feature_read(0x04, vec![reply.to_vec()]);
    sino(&t, &hid).outcome
}

#[test]
fn sinowealth_reads_rate_and_unlisted_product_sends_nothing() {
    for (vid, pid) in [
        (0x258A, 0x0027),
        (0x258A, 0x0029),
        (0x258A, 0x0033),
        (0x258A, 0x0036),
        (0x258A, 0x1007),
        (0x3794, 0xA000),
    ] {
        let t = sino_target(vid, pid);
        let hid = fake(&t);
        hid.on_feature_read(0x04, vec![SINO_REPLY.to_vec()]);
        let result = sino(&t, &hid);
        assert_eq!(result.outcome, rate(500), "{vid:04X}:{pid:04X}");
        assert_eq!(result.replies, [padded(&SINO_REPLY, 520)]);
        assert_eq!(hid.sent(), [padded(&[0x05, 0x11], 520)]);
        assert_eq!(hid.feature_read_lengths(), [520]);
    }
    for (vid, pid) in [(0x258A, 0x0012), (0x3794, 0x0036)] {
        let t = sino_target(vid, pid);
        let hid = fake(&t);
        let results = probe_sinowealth(&mut guarded(&hid, &t), &t);
        assert_eq!(results, Ok(Vec::new()));
        assert!(hid.sent().is_empty() && hid.opened().is_empty());
    }
}

#[test]
fn sinowealth_mouse_with_two_profiles_gives_a_clue_not_a_rate() {
    let t = sino_target(0x258A, 0x0051);
    let hid = fake(&t);
    hid.on_feature_read(0x04, vec![SINO_REPLY.to_vec()]);
    let result = sino(&t, &hid);
    let note = note(&result.outcome);
    assert!(
        note.contains("500 Hz") && note.contains("two profiles"),
        "{note}"
    );

    let mut bad = SINO_REPLY;
    bad[10] = 0x05;
    let hid = fake(&t);
    hid.on_feature_read(0x04, vec![bad.to_vec()]);
    assert_eq!(sino(&t, &hid).outcome, ProbeOutcome::Unexpected);
}

#[test]
fn sinowealth_reads_report_6_only_when_4_is_not_declared() {
    let mut reply = SINO_REPLY;
    reply[0] = 0x06;
    let mut t = sino_target(0x258A, 0x0036);
    t.collections[1].feature_ids = vec![0x05, 0x06];
    let hid = fake(&t);
    hid.on_feature_read(0x06, vec![reply.to_vec()]);
    assert_eq!(sino(&t, &hid).outcome, rate(500));
    assert_eq!(hid.feature_read_ids(), [0x06]);

    t.collections[1].feature_ids = vec![0x04, 0x05, 0x06];
    let hid = fake(&t);
    hid.on_feature_read(0x04, vec![SINO_REPLY.to_vec()]);
    assert_eq!(sino(&t, &hid).outcome, rate(500));
    assert_eq!(hid.feature_read_ids(), [0x04]);
}

#[test]
fn sinowealth_decodes_only_the_low_bits_and_known_indexes() {
    for (byte, expected) in [
        (0x01, rate(125)),
        (0x82, rate(250)),
        (0xF4, rate(1000)),
        (0x00, ProbeOutcome::Unexpected),
        (0x05, ProbeOutcome::Unexpected),
        (0x10, ProbeOutcome::Unexpected),
    ] {
        let mut reply = SINO_REPLY;
        reply[10] = byte;
        assert_eq!(sino_outcome(&reply), expected, "{byte:02X}");
    }
}

#[test]
fn sinowealth_wrong_headers_tails_and_short_replies_are_unexpected() {
    let mut longest = padded(&SINO_REPLY, SINO_TAIL);
    longest[SINO_TAIL - 1] = 0x01;
    assert_eq!(sino_outcome(&longest), rate(500));

    let mut tail = padded(&SINO_REPLY, SINO_TAIL + 1);
    tail[SINO_TAIL] = 0x01;
    let mut other_id = SINO_REPLY.to_vec();
    other_id[0] = 0x06;
    let mut other_command = SINO_REPLY.to_vec();
    other_command[1] = 0x12;
    // Windows fills the rest of a short reply with zeros.
    let short = SINO_REPLY[..8].to_vec();
    for reply in [tail, other_id, other_command, short] {
        assert_eq!(sino_outcome(&reply), ProbeOutcome::Unexpected, "{reply:?}");
    }
}

#[test]
fn sinowealth_asks_again_after_a_foreign_reply_but_at_most_three_times() {
    let t = sino_target(0x258A, 0x0036);
    let mut foreign = SINO_REPLY;
    foreign[1] = 0x12;
    let hid = fake(&t);
    hid.on_feature_read(0x04, vec![foreign.to_vec(), SINO_REPLY.to_vec()]);
    let result = sino(&t, &hid);
    assert_eq!(result.outcome, rate(500));
    assert_eq!(
        result.replies,
        [padded(&foreign, 520), padded(&SINO_REPLY, 520)]
    );
    assert_eq!(hid.sent().len(), 2);

    let hid = fake(&t);
    hid.on_feature_read(0x04, vec![foreign.to_vec()]);
    let result = sino(&t, &hid);
    assert_eq!(result.outcome, ProbeOutcome::Unexpected);
    assert_eq!(result.replies, [padded(&foreign, 520)]);
    assert_eq!(hid.sent().len(), 3);
}

#[test]
fn sinowealth_uses_only_suitable_collections_and_stops_at_the_first_rate() {
    let mut t = sino_target(0x258A, 0x0036);
    add_third(&mut t);
    let hid = fake(&t);
    hid.on_feature_read(0x04, vec![SINO_REPLY.to_vec()]);
    assert_eq!(sino(&t, &hid).outcome, rate(500));
    assert_eq!(hid.sent().len(), 1);

    let mut t = sino_target(0x258A, 0x0036);
    t.collections[1].feature_len = 123;
    let hid = fake(&t);
    hid.on_feature_read(0x04, vec![SINO_REPLY.to_vec()]);
    assert_eq!(sino(&t, &hid).outcome, rate(500));

    let unsuitable: [fn(&mut ScanCollection); 4] = [
        |c| c.feature_len = 122,
        |c| c.read_error = Some(5),
        |c| c.feature_ids = vec![0x04],
        |c| c.feature_ids = vec![0x05],
    ];
    for spoil in unsuitable {
        let mut t = sino_target(0x258A, 0x0036);
        spoil(&mut t.collections[1]);
        let hid = fake(&t);
        let results = probe_sinowealth(&mut guarded(&hid, &t), &t);
        assert_eq!(results, Ok(Vec::new()));
        assert!(hid.sent().is_empty());
    }
}

// ---------------------------------------------------------------------------------------------
// Roccat
// ---------------------------------------------------------------------------------------------

/// The longest report of these mice, which holds a macro.
const ROCCAT_LEN: usize = 2082;
const READY: [u8; 3] = [0x04, 0x01, 0x00];
const REJECTED: [u8; 3] = [0x04, 0x02, 0x00];
const BUSY: [u8; 3] = [0x04, 0x03, 0x00];

/// Made-up Kone XTD settings of profile 3. Byte 19 is the rate index (2).
#[rustfmt::skip]
const KONE_XTD_REPLY: [u8; 43] = [
    0x06, 0x2B, 0x03, 0x00, 0x06, 0x06, 0x1F, 0x08, 0x10, 0x20, 0x40, 0xA4, 0x01, 0x08, 0x10, 0x20,
    0x40, 0xA4, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFC, 0x02,
];

/// Made-up Kone EMP settings of profile 3. Byte 18 is the rate index (1).
#[rustfmt::skip]
const KONE_EMP_REPLY: [u8; 41] = [
    0x06, 0x29, 0x03, 0x00, 0x06, 0x06, 0x1F, 0x03, 0x07, 0x0F, 0x1F, 0x3F, 0x03, 0x07, 0x0F, 0x1F,
    0x3F, 0x02, 0x01, 0x0F, 0x00, 0x01, 0x02, 0x0E, 0x00, 0x48, 0xFF, 0x0E, 0x00, 0x48, 0xFF, 0x0E,
    0x00, 0x48, 0xFF, 0x0E, 0x00, 0x48, 0xFF, 0x00, 0x00,
];

fn roccat_target(pid: u16) -> ScanTarget {
    two_collections(0x1E7D, pid, |c| {
        c.feature_len = ROCCAT_LEN as u16;
        c.feature_ids = vec![0x04, 0x05, 0x06, 0x07, 0x08];
    })
}

/// Scripts the active profile, the replies to "ready?" and the settings.
fn script_roccat(hid: &ScriptedHid, profile: u8, status: &[[u8; 3]], settings: &[u8]) {
    hid.on_feature_read(0x05, vec![vec![0x05, 0x03, profile]]);
    hid.on_feature_read(0x04, status.iter().map(|s| s.to_vec()).collect());
    hid.on_feature_read(0x06, vec![settings.to_vec()]);
}

fn roccat(t: &ScanTarget, hid: &ScriptedHid) -> ProbeResult {
    let results = probe_roccat(&mut guarded(hid, t), t).unwrap();
    only(results, Protocol::Roccat)
}

#[test]
fn roccat_reads_the_profile_already_in_use() {
    let models: [(u16, &[u8], u32); 5] = [
        (0x2E22, &KONE_XTD_REPLY, 500),
        (0x2DC2, &KONE_XTD_REPLY, 500),
        (0x2DBE, &KONE_XTD_REPLY, 500),
        (0x2DCB, &KONE_XTD_REPLY, 500),
        (0x2E24, &KONE_EMP_REPLY, 250),
    ];
    for (pid, settings, hz) in models {
        let t = roccat_target(pid);
        let hid = fake(&t);
        script_roccat(&hid, 3, &[READY], settings);
        let result = roccat(&t, &hid);
        assert_eq!(result.outcome, rate(hz), "{pid:04X}");
        assert_eq!(hid.sent(), [padded(&[0x04, 0x03, 0x80], ROCCAT_LEN)]);
        assert_eq!(hid.feature_read_ids(), [0x05, 0x04, 0x06]);
        assert_eq!(hid.feature_read_lengths(), [ROCCAT_LEN; 3]);
        // Only the first KB of each reply is kept.
        let kept = [&[0x05, 0x03, 0x03], READY.as_slice(), settings].map(|r| padded(r, 1024));
        assert_eq!(result.replies, kept);
    }

    let t = roccat_target(0x2E23);
    let hid = fake(&t);
    assert_eq!(probe_roccat(&mut guarded(&hid, &t), &t), Ok(Vec::new()));
    assert!(hid.sent().is_empty() && hid.opened().is_empty());
}

#[test]
fn roccat_profile_out_of_range_sends_nothing() {
    let t = roccat_target(0x2E22);
    for active in [[0x05, 0x03, 0x05], [0x05, 0x03, 0xFF], [0x07, 0x03, 0x03]] {
        let hid = fake(&t);
        hid.on_feature_read(0x05, vec![active.to_vec()]);
        assert_eq!(roccat(&t, &hid).outcome, ProbeOutcome::Unexpected);
        assert!(hid.sent().is_empty());
        assert_eq!(hid.feature_read_ids(), [0x05]);
    }
}

#[test]
fn roccat_waits_until_the_mouse_is_ready() {
    let t = roccat_target(0x2E22);
    let hid = fake(&t);
    script_roccat(&hid, 3, &[[0x04, 0x00, 0x00], BUSY, READY], &KONE_XTD_REPLY);
    let started = Instant::now();
    assert_eq!(roccat(&t, &hid).outcome, rate(500));
    // A busy mouse gets 100 ms.
    assert!(started.elapsed() >= Duration::from_millis(100));
    assert_eq!(hid.feature_read_ids(), [0x05, 0x04, 0x04, 0x04, 0x06]);
    assert_eq!(hid.sent().len(), 1);
}

#[test]
fn roccat_rejected_or_never_ready_reads_no_settings() {
    let t = roccat_target(0x2E22);
    let hid = fake(&t);
    script_roccat(&hid, 3, &[REJECTED], &KONE_XTD_REPLY);
    assert!(note(&roccat(&t, &hid).outcome).contains("rejected"));
    assert_eq!(hid.feature_read_ids(), [0x05, 0x04]);

    let hid = fake(&t);
    script_roccat(&hid, 3, &[[0x04, 0x00, 0x00]], &KONE_XTD_REPLY);
    assert!(note(&roccat(&t, &hid).outcome).contains("ready"));
    let reads = hid.feature_read_ids();
    assert_eq!(reads, [vec![0x05], vec![0x04; 10]].concat());
    assert_eq!(hid.sent().len(), 1);
}

#[test]
fn roccat_bad_settings_are_unexpected() {
    let changed = |index: usize, value: u8| {
        let mut reply = KONE_XTD_REPLY.to_vec();
        reply[index] = value;
        reply
    };
    // Another report, another profile, a rate index outside the table.
    for settings in [changed(0, 0x07), changed(2, 0x02), changed(19, 0x04)] {
        let t = roccat_target(0x2E22);
        let hid = fake(&t);
        script_roccat(&hid, 3, &[READY], &settings);
        let result = roccat(&t, &hid);
        assert_eq!(result.outcome, ProbeOutcome::Unexpected);
        assert_eq!(result.replies.last(), Some(&padded(&settings, 1024)));
    }

    // Reports too short to hold the rate.
    let mut t = roccat_target(0x2E22);
    t.collections[1].feature_len = 19;
    let hid = fake(&t);
    script_roccat(&hid, 3, &[READY], &KONE_XTD_REPLY);
    assert_eq!(roccat(&t, &hid).outcome, ProbeOutcome::Unexpected);
}

#[test]
fn roccat_skips_unsuitable_collections() {
    let unsuitable: [fn(&mut ScanCollection); 3] = [
        |c| c.read_error = Some(5),
        |c| c.feature_ids = vec![0x04, 0x05],
        |c| c.feature_len = 2,
    ];
    for spoil in unsuitable {
        let mut t = roccat_target(0x2E22);
        spoil(&mut t.collections[1]);
        let hid = fake(&t);
        assert_eq!(probe_roccat(&mut guarded(&hid, &t), &t), Ok(Vec::new()));
        assert!(hid.opened().is_empty());
    }
}

// ---------------------------------------------------------------------------------------------
// All three
// ---------------------------------------------------------------------------------------------

type Probe = fn(&mut GuardedIo<'_>, &ScanTarget) -> Result<Vec<ProbeResult>, ScanIoError>;

fn each_brand() -> [(Probe, ScanTarget); 3] {
    [
        (probe_asus, asus_target(0x195C)),
        (probe_sinowealth, sino_target(0x258A, 0x0036)),
        (probe_roccat, roccat_target(0x2E22)),
    ]
}

#[test]
fn only_cancelling_and_unplugging_end_the_scan() {
    for (probe, t) in each_brand() {
        let cancel = CancelFlag::default();
        cancel.cancel();
        let hid = fake(&t);
        let result = probe(&mut GuardedIo::new(&hid, &t, cancel), &t);
        assert_eq!(result, Err(ScanIoError::Cancelled));
        assert!(hid.sent().is_empty());

        let hid = fake(&t);
        hid.fail_with(ERROR_DEVICE_NOT_CONNECTED);
        let result = probe(&mut guarded(&hid, &t), &t);
        assert_eq!(result, Err(ScanIoError::Unplugged));

        let hid = fake(&t);
        hid.fail_with(5);
        let results = probe(&mut guarded(&hid, &t), &t).unwrap();
        assert_eq!(results.len(), 1);
        assert!(matches!(results[0].outcome, ProbeOutcome::Failed { .. }));
    }
}

#[test]
fn cancelling_stops_retries_and_waits() {
    // The mouse is busy: no second "ready?".
    let t = roccat_target(0x2E22);
    let hid = fake(&t);
    let cancel = CancelFlag::default();
    script_roccat(&hid, 3, &[BUSY], &KONE_XTD_REPLY);
    hid.cancel_on_feature_read(0x04, &cancel);
    let result = probe_roccat(&mut GuardedIo::new(&hid, &t, cancel), &t);
    assert_eq!(result, Err(ScanIoError::Cancelled));
    assert_eq!(hid.feature_read_ids(), [0x05, 0x04]);

    // The reply is not ours: no second send.
    let t = sino_target(0x258A, 0x0036);
    let hid = fake(&t);
    let cancel = CancelFlag::default();
    hid.on_feature_read(0x04, vec![vec![0x04, 0x12]]);
    hid.cancel_on_feature_read(0x04, &cancel);
    let result = probe_sinowealth(&mut GuardedIo::new(&hid, &t, cancel), &t);
    assert_eq!(result, Err(ScanIoError::Cancelled));
    assert_eq!(hid.sent().len(), 1);
}
