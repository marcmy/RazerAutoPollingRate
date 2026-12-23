//! Logitech HID++ reads against the fake device. An unscripted request is met with silence, which
//! costs 1.5 seconds, so the tests script an error reply for every device index nobody is at.

mod common;

use std::time::Duration;

use common::scan_fixtures::{
    fake, guarded, hidpp, on_lookup, scripted_form, vendor_collection, wire_target,
};
use common::scripted_hid::ScriptedHid;
use razerautopollingrate::hardware::scan::wire::{CancelFlag, GuardedIo, ScanIoError};
use razerautopollingrate::hardware::scan::{
    logitech, HidppSummary, ProbeOutcome, ProbeResult, Protocol, ScanTarget,
};

const DIRECT: u8 = 0xFF;
const ALL_INDEXES: [u8; 8] = [0xFF, 0, 1, 2, 3, 4, 5, 6];
const KEYBOARD: u8 = 0;
const MOUSE: u8 = 3;
const TRACKBALL: u8 = 5;
const RECEIVER: u8 = 7;

/// Feature set of an ordinary mouse. A feature's index is its position here plus one.
const FEATURES: [u16; 5] = [0x0001, 0x0003, 0x0005, 0x2201, 0x8060];
const NAME: &str = "G Pro X Superlight 2";

fn logitech_target() -> ScanTarget {
    wire_target(0x046D, 0xC094)
}

fn run(t: &ScanTarget, hid: &ScriptedHid) -> Vec<ProbeResult> {
    logitech::probe(&mut guarded(hid, t), t).unwrap()
}

/// The reply a device sends instead of an answer.
fn error_reply(device: u8, feature_index: u8, function: u8, code: u8) -> Vec<u8> {
    hidpp(device, 0xFF, feature_index, &[function, code])
}

/// What receivers say about a slot without a device.
fn script_empty(hid: &ScriptedHid, devices: &[u8]) {
    for &d in devices {
        let error = vec![0x10, d, 0x8F, 0x00, 0x1B, 0x08, 0x00];
        hid.on_output(&[0x11, d, 0x00, 0x1B], vec![error]);
    }
}

fn index_of(features: &[u16], feature: u16) -> u8 {
    let position = features.iter().position(|&f| f == feature);
    position.map_or(0, |p| p as u8 + 1)
}

/// Scripts a whole device. The first matching script wins, so a test overrides a reply by
/// scripting its own before calling this.
fn script_device(hid: &ScriptedHid, d: u8, device_type: u8, features: &[u16], rate: u8) {
    hid.on_output(&[0x11, d, 0, 0x1B], vec![hidpp(d, 0, 0x1B, &[4, 2, 0x5A])]);
    for feature in [0x0001, 0x0005, 0x8060, 0x8061, 0x8100] {
        let index = index_of(features, feature);
        on_lookup(hid, d, feature, vec![hidpp(d, 0, 0x0B, &[index])]);
    }
    let answer = |feature: u16, function: u8, params: &[u8], payload: &[u8]| {
        let index = index_of(features, feature);
        if index != 0 {
            let request = [&[0x11, d, index, function], params].concat();
            hid.on_output(&request, vec![hidpp(d, index, function, payload)]);
        }
    };
    answer(0x0005, 0x2B, &[], &[device_type]);
    answer(0x0005, 0x0B, &[], &[NAME.len() as u8]);
    for (i, chunk) in NAME.as_bytes().chunks(16).enumerate() {
        answer(0x0005, 0x1B, &[i as u8 * 16], chunk);
    }
    answer(0x0001, 0x0B, &[], &[features.len() as u8]);
    for (i, feature) in features.iter().enumerate() {
        answer(0x0001, 0x1B, &[i as u8 + 1], &feature.to_be_bytes());
    }
    answer(0x8060, 0x1B, &[], &[rate]);
    // 1, 2, 4 and 8 ms.
    answer(0x8060, 0x0B, &[], &[0x8B]);
}

/// A mouse that answers at 0xFF, as a wired one does.
fn script_wired(hid: &ScriptedHid, features: &[u16], rate: u8) {
    script_device(hid, DIRECT, MOUSE, features, rate);
}

fn sent(hid: &ScriptedHid) -> Vec<Vec<u8>> {
    hid.sent().iter().map(|r| scripted_form(r)).collect()
}

fn summary(result: &ProbeResult) -> &HidppSummary {
    result.hidpp.as_ref().expect("a HID++ summary")
}

fn note(result: &ProbeResult) -> &str {
    match &result.outcome {
        ProbeOutcome::Answered { note } => note,
        other => panic!("expected a note, got {other:?}"),
    }
}

fn is_failed(result: &ProbeResult) -> bool {
    matches!(result.outcome, ProbeOutcome::Failed { .. }) && result.hidpp.is_none()
}

/// The payload a reply carries.
fn payload(bytes: &[u8]) -> Vec<u8> {
    hidpp(0, 0, 0, bytes)[4..].to_vec()
}

#[test]
fn hidpp_reads_rate_and_feature_list_for_a_wired_mouse() {
    let t = logitech_target();
    let hid = fake(&t);
    script_wired(&hid, &FEATURES, 1);

    let results = run(&t, &hid);

    let expected = ProbeResult {
        protocol: Protocol::LogitechHidpp,
        interface: Some(1),
        collection: None,
        outcome: ProbeOutcome::Rate { hz: 1000 },
        // Where 0x0005 is, the type, where 0x8060 is, the rate, the rates, where 0x0001 is.
        replies: [3, MOUSE, 5, 1, 0x8B, 1].map(|b| payload(&[b])).to_vec(),
        tested_on_hardware: false,
        app_has_code: false,
        hidpp: Some(HidppSummary {
            device_index: DIRECT,
            name: Some(NAME.to_string()),
            features: FEATURES.to_vec(),
            features_complete: true,
            supported_rates: vec![125, 250, 500, 1000],
            onboard_profile: None,
        }),
    };
    assert_eq!(results, [expected]);
    // A wired mouse does not wait for the receiver slots.
    assert!(hid.sent().iter().all(|r| r[1] == DIRECT));
}

#[test]
fn hidpp_reads_each_rate_and_rejects_other_values() {
    let t = logitech_target();
    for (ms, hz) in [(1, 1000), (2, 500), (4, 250), (8, 125)] {
        let hid = fake(&t);
        script_wired(&hid, &FEATURES, ms);
        assert_eq!(run(&t, &hid)[0].outcome, ProbeOutcome::Rate { hz });
    }
    for ms in [0, 3, 5, 16, 0xFF] {
        let hid = fake(&t);
        script_wired(&hid, &FEATURES, ms);
        let results = run(&t, &hid);
        assert_eq!(results[0].outcome, ProbeOutcome::Unexpected, "{ms} ms");
        assert_eq!(summary(&results[0]).name.as_deref(), Some(NAME));
    }
}

#[test]
fn hidpp_receiver_skips_the_keyboard_and_reads_the_mouse() {
    let t = logitech_target();
    let hid = fake(&t);
    script_empty(&hid, &[0xFF, 0, 3, 4, 5, 6]);
    script_device(&hid, 1, KEYBOARD, &FEATURES, 8);
    script_device(&hid, 2, MOUSE, &FEATURES, 2);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz: 500 });
    assert_eq!(summary(&results[0]).device_index, 2);
    // Ping, two lookups of 0x0005 and the type: nothing else was asked of the keyboard.
    assert_eq!(hid.sent().iter().filter(|r| r[1] == 1).count(), 4);
}

#[test]
fn hidpp_receiver_reports_every_mouse() {
    let t = logitech_target();
    let hid = fake(&t);
    script_empty(&hid, &[0, 2, 3, 4, 5]);
    // A receiver that speaks HID++ 2.0 itself is not a mouse.
    script_device(&hid, 0xFF, RECEIVER, &FEATURES, 1);
    script_device(&hid, 1, MOUSE, &FEATURES, 1);
    script_device(&hid, 6, MOUSE, &FEATURES, 8);

    let found: Vec<_> = run(&t, &hid)
        .iter()
        .map(|r| (summary(r).device_index, r.outcome.clone()))
        .collect();

    assert_eq!(
        found,
        [
            (1, ProbeOutcome::Rate { hz: 1000 }),
            (6, ProbeOutcome::Rate { hz: 125 })
        ]
    );
}

#[test]
fn hidpp_ignores_replies_meant_for_other_software() {
    let t = logitech_target();
    let hid = fake(&t);
    let rate_index = index_of(&FEATURES, 0x8060);
    hid.on_output(
        &[0x11, DIRECT, rate_index, 0x1B],
        vec![
            hidpp(DIRECT, rate_index, 0x11, &[8]),
            hidpp(DIRECT, rate_index, 0x1B, &[2]),
        ],
    );
    script_wired(&hid, &FEATURES, 1);

    let results = run(&t, &hid);

    assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz: 500 });
    assert!(!results[0].replies.contains(&payload(&[8])));
}

/// Scripts the newer rate feature: 125 to 8000 Hz wirelessly, up to 1000 Hz by cable.
fn script_extended_rate(hid: &ScriptedHid, d: u8, index: u8, wired: u8, wireless: u8) {
    let list = if d == DIRECT { 0x0F } else { 0x7F };
    hid.on_output(
        &[0x11, d, index, 0x1B],
        vec![hidpp(d, index, 0x1B, &[0, list])],
    );
    for (connection, code) in [(0, wired), (1, wireless)] {
        let request = [0x11, d, index, 0x2B, connection];
        hid.on_output(&request, vec![hidpp(d, index, 0x2B, &[code])]);
    }
}

#[test]
fn hidpp_8061_is_read_for_the_connection_in_use() {
    let t = logitech_target();
    let features = [0x0001, 0x0005, 0x8061, 0x8100];
    for (d, hz, highest) in [(DIRECT, 1000, 1000), (1, 4000, 8000)] {
        for (mode, onboard) in [(1, Some(true)), (2, Some(false)), (0, None)] {
            let hid = fake(&t);
            script_extended_rate(&hid, d, 3, 3, 5);
            hid.on_output(&[0x11, d, 4, 0x2B], vec![hidpp(d, 4, 0x2B, &[mode])]);
            script_device(&hid, d, MOUSE, &features, 1);
            script_empty(&hid, &ALL_INDEXES);

            let results = run(&t, &hid);

            assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz });
            assert!(results[0].app_has_code && !results[0].tested_on_hardware);
            let summary = summary(&results[0]);
            assert_eq!(summary.supported_rates.last(), Some(&highest));
            assert_eq!(summary.onboard_profile, onboard);
            // Neither the rate (function 3) nor the profile mode (function 1) was set.
            for request in sent(&hid) {
                assert_ne!(request[2..4], [3, 0x3B]);
                assert_ne!(request[2..4], [4, 0x1B]);
            }
        }
    }
}

#[test]
fn hidpp_8061_without_a_usable_rate_is_unexpected() {
    let t = logitech_target();
    let hid = fake(&t);
    script_extended_rate(&hid, DIRECT, 3, 7, 7);
    script_wired(&hid, &[0x0001, 0x0005, 0x8061], 1);

    let results = run(&t, &hid);

    assert_eq!(results[0].outcome, ProbeOutcome::Unexpected);
    assert!(!results[0].app_has_code);
}

#[test]
fn hidpp_prefers_8060_and_says_when_there_is_no_rate_feature() {
    let t = logitech_target();
    let hid = fake(&t);
    script_wired(&hid, &[0x0001, 0x0005, 0x8061, 0x8060], 4);
    assert_eq!(run(&t, &hid)[0].outcome, ProbeOutcome::Rate { hz: 250 });

    let hid = fake(&t);
    script_wired(&hid, &[0x0001, 0x0005], 1);
    assert_eq!(note(&run(&t, &hid)[0]), "no report-rate feature was found");
}

#[test]
fn hidpp_implausible_feature_index_is_unexpected() {
    let t = logitech_target();
    for feature in [0x8060, 0x8061] {
        let hid = fake(&t);
        on_lookup(&hid, DIRECT, feature, vec![hidpp(DIRECT, 0, 0x0B, &[0x80])]);
        script_wired(&hid, &[0x0001, 0x0005], 1);
        let results = run(&t, &hid);
        assert_eq!(results[0].outcome, ProbeOutcome::Unexpected);
        assert!(hid.sent().iter().all(|r| r[2] != 0x80));
    }
}

#[test]
fn hidpp_never_reads_the_unit_id_feature() {
    let t = logitech_target();
    let hid = fake(&t);
    script_wired(&hid, &FEATURES, 1);

    let results = run(&t, &hid);

    assert!(summary(&results[0]).features.contains(&0x0003));
    let unit_id_index = index_of(&FEATURES, 0x0003);
    for request in sent(&hid) {
        assert_ne!(request[2], unit_id_index, "asked 0x0003: {request:02X?}");
        let looks_up_unit_id = request[2..6] == [0x00, 0x0B, 0x00, 0x03];
        assert!(!looks_up_unit_id, "looked up 0x0003: {request:02X?}");
    }
}

#[test]
fn hidpp_device_of_unknown_type_is_noted_and_not_read_further() {
    let t = logitech_target();
    let type_index = index_of(&FEATURES, 0x0005);
    let type_error = error_reply(DIRECT, type_index, 0x2B, 0x05);
    for (features, override_type) in [(&[0x0001, 0x8060][..], false), (&FEATURES[..], true)] {
        let hid = fake(&t);
        if override_type {
            let request = [0x11, DIRECT, type_index, 0x2B];
            hid.on_output(&request, vec![type_error.clone()]);
        }
        script_wired(&hid, features, 1);
        // It might be a receiver, so the slots are still checked.
        script_empty(&hid, &[0, 1, 2, 4, 5, 6]);
        script_device(&hid, 3, MOUSE, &FEATURES, 1);

        let results = run(&t, &hid);

        assert_eq!(results.len(), 2);
        assert!(note(&results[0]).contains("type is unknown"));
        assert!(!summary(&results[0]).features_complete);
        let unknown = summary(&results[0]);
        assert_eq!((unknown.device_index, &unknown.name), (DIRECT, &None));
        assert_eq!(results[1].outcome, ProbeOutcome::Rate { hz: 1000 });
        let looked_up_rate = |r: &Vec<u8>| r[..6] == [0x11, DIRECT, 0x00, 0x0B, 0x80, 0x60];
        assert!(!sent(&hid).iter().any(looked_up_rate));
    }
}

#[test]
fn hidpp_without_a_mouse_is_one_no_reply() {
    let mut t = logitech_target();
    let mut second = t.collections[1].clone();
    second.path = second.path.replace("&MI_01", "&MI_02");
    second.interface = Some(2);
    t.collections.push(second);
    let hid = fake(&t);
    script_empty(&hid, &ALL_INDEXES);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].outcome, ProbeOutcome::NoReply);
    assert_eq!((results[0].interface, &results[0].hidpp), (Some(1), &None));
    let pinged: Vec<u8> = hid.sent().iter().map(|r| r[1]).collect();
    assert_eq!(pinged, [ALL_INDEXES, ALL_INDEXES].concat());
}

#[test]
fn hidpp_silent_index_and_wrong_ping_echo_are_passed_over() {
    let t = logitech_target();
    let hid = fake(&t);
    // 0xFF never answers, 0x00 echoes another value.
    hid.on_output(&[0x11, 0, 0, 0x1B], vec![hidpp(0, 0, 0x1B, &[4, 2, 0x5B])]);
    script_empty(&hid, &[2, 3, 4, 5, 6]);
    script_device(&hid, 1, MOUSE, &FEATURES, 1);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 1);
    assert_eq!(summary(&results[0]).device_index, 1);
}

#[test]
fn hidpp_needs_a_suitable_collection() {
    let good = logitech_target();
    let unsuitable: [fn(&mut ScanTarget); 4] = [
        |t| t.collections[1].usage_page = 0x000C,
        |t| t.collections[1].output_len = 19,
        |t| t.collections[1].output_ids = vec![0x10],
        |t| t.collections[1].read_error = Some(5),
    ];
    for spoil in unsuitable {
        let mut t = good.clone();
        spoil(&mut t);
        let hid = fake(&t);
        assert_eq!(run(&t, &hid), []);
        assert!(hid.opened().is_empty() && hid.sent().is_empty());
    }
}

#[test]
fn hidpp_unanswered_rate_lookup_stops_with_that_device() {
    let t = logitech_target();
    let hid = fake(&t);
    on_lookup(&hid, DIRECT, 0x8060, vec![]);
    script_wired(&hid, &FEATURES, 1);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 1);
    assert_eq!(
        note(&results[0]),
        "did not reply when asked for its report rate"
    );
    assert_eq!(summary(&results[0]).device_index, DIRECT);
    // The last three sends are the tries of the unanswered lookup.
    let sent = sent(&hid);
    let ask = hidpp(DIRECT, 0, 0x0B, &[0x80, 0x60]);
    assert!(sent.ends_with(&[ask.clone(), ask.clone(), ask]));
}

#[test]
fn hidpp_error_reply_to_the_rate_read_is_failed_and_the_rest_is_still_read() {
    let t = logitech_target();
    let hid = fake(&t);
    let index = index_of(&FEATURES, 0x8060);
    let error = error_reply(DIRECT, index, 0x1B, 0x05);
    hid.on_output(&[0x11, DIRECT, index, 0x1B], vec![error]);
    script_wired(&hid, &FEATURES, 1);

    let results = run(&t, &hid);

    let error = "HID++ error 0x05".to_string();
    assert_eq!(results[0].outcome, ProbeOutcome::Failed { error });
    assert_eq!(summary(&results[0]).features, FEATURES);
}

#[test]
fn hidpp_failing_name_and_feature_list_do_not_lose_the_rate() {
    let t = logitech_target();
    let name_index = index_of(&FEATURES, 0x0005);
    let hid = fake(&t);
    let name_error = error_reply(DIRECT, name_index, 0x0B, 0x05);
    hid.on_output(&[0x11, DIRECT, name_index, 0x0B], vec![name_error]);
    // 0x0001 claims the rate feature's index, so nothing more can be asked.
    let same_index = index_of(&FEATURES, 0x8060);
    on_lookup(
        &hid,
        DIRECT,
        0x0001,
        vec![hidpp(DIRECT, 0, 0x0B, &[same_index])],
    );
    script_wired(&hid, &FEATURES, 1);

    let results = run(&t, &hid);

    assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz: 1000 });
    let summary = summary(&results[0]);
    assert_eq!((&summary.name, summary.features.len()), (&None, 0));
    assert!(!summary.features_complete);
}

/// Scripts a mouse whose name and feature list are `name_chunk` and `feature` for each offset or
/// index, and which claims 255 of both.
fn run_endless(name_chunk: fn(u8) -> Vec<u8>, feature: fn(u8) -> u16) -> HidppSummary {
    let t = logitech_target();
    let hid = fake(&t);
    let (name, list) = (index_of(&FEATURES, 0x0005), index_of(&FEATURES, 0x0001));
    let on = |index: u8, function: u8, param: &[u8], payload: &[u8]| {
        let request = [&[0x11, DIRECT, index, function], param].concat();
        hid.on_output(&request, vec![hidpp(DIRECT, index, function, payload)]);
    };
    on(name, 0x0B, &[], &[0xFF]);
    on(list, 0x0B, &[], &[0xFF]);
    for offset in (0..=0xF0).step_by(16) {
        on(name, 0x1B, &[offset], &name_chunk(offset));
    }
    for index in 0..=0xFF {
        on(list, 0x1B, &[index], &feature(index).to_be_bytes());
    }
    script_wired(&hid, &FEATURES, 1);
    let results = run(&t, &hid);
    assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz: 1000 });
    summary(&results[0]).clone()
}

#[test]
fn hidpp_name_and_feature_list_are_bounded() {
    let found = run_endless(
        |offset| vec![b'A' + offset / 16; 16],
        |i| 0x4000 + u16::from(i),
    );
    let expected: String = ['A', 'B', 'C', 'D']
        .map(|c| c.to_string().repeat(16))
        .concat();
    assert_eq!(found.name, Some(expected));
    assert_eq!(found.features.len(), 127);
    assert!(!found.features_complete);
}

#[test]
fn hidpp_name_and_feature_list_stop_at_repeated_or_empty_answers() {
    // The same answer whatever is asked.
    let found = run_endless(|_| b"Same old answer!".to_vec(), |_| 0x4000);
    assert_eq!(found.name.as_deref(), Some("Same old answer!"));
    assert_eq!(found.features, [0x4000]);
    assert!(!found.features_complete);

    // Nothing after the second one, then more.
    let found = run_endless(
        |offset| {
            if offset == 16 {
                vec![]
            } else {
                vec![b'A' + offset / 16; 16]
            }
        },
        |i| if i == 3 { 0 } else { 0x4000 + u16::from(i) },
    );
    assert_eq!(found.name, Some("A".repeat(16)));
    assert_eq!(found.features, [0x4001, 0x4002]);
    assert!(!found.features_complete);
}

#[test]
fn hidpp_name_keeps_only_printable_characters() {
    let found = run_endless(|_| b" G\x1b[\xFFPro\n\x7F X ".to_vec(), |_| 0);
    assert_eq!(found.name.as_deref(), Some("G[Pro X"));
    let found = run_endless(|_| b"\x01\x02".to_vec(), |_| 0);
    assert_eq!(found.name, None);
}

#[test]
fn hidpp_cancel_and_unplug_end_the_scan_but_an_unusable_collection_is_failed() {
    let t = logitech_target();
    let hid = fake(&t);
    let cancel = CancelFlag::default();
    cancel.cancel();
    let mut io = GuardedIo::new(&hid, &t, cancel);
    assert_eq!(logitech::probe(&mut io, &t), Err(ScanIoError::Cancelled));
    assert!(hid.sent().is_empty());

    hid.fail_with(1167);
    let unplugged = logitech::probe(&mut guarded(&hid, &t), &t);
    assert_eq!(unplugged, Err(ScanIoError::Unplugged));

    let fail: [fn(&ScriptedHid, &str); 2] = [
        |hid, path| hid.fail_open_with(path, 5),
        |hid, _| hid.fail_send_with(5),
    ];
    for fail in fail {
        let hid = fake(&t);
        fail(&hid, &t.collections[1].path);
        let results = run(&t, &hid);
        assert_eq!(results.len(), 1);
        assert!(matches!(results[0].outcome, ProbeOutcome::Failed { .. }));
    }
}

#[test]
fn hidpp_stops_at_the_first_collection_with_a_mouse() {
    let mut t = logitech_target();
    let mut second = vendor_collection(0x046D, 0xC094, 2);
    second.output_len = 20;
    second.output_ids = vec![0x11];
    // The first collection cannot be opened, the second and third can.
    t.collections.push(second.clone());
    second.path = second.path.replace("&MI_02", "&MI_03");
    second.interface = Some(3);
    t.collections.push(second);
    let hid = fake(&t);
    hid.fail_open_with(&t.collections[1].path, 5);
    script_wired(&hid, &FEATURES, 1);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 2);
    assert_eq!(results[0].interface, Some(2));
    assert!(matches!(results[0].outcome, ProbeOutcome::Rate { .. }));
    assert_eq!(results[1].interface, Some(1));
    assert!(is_failed(&results[1]));
    assert!(!hid.opened().contains(&t.collections[3].path));
}

#[test]
fn hidpp_one_failing_index_is_reported_and_does_not_hide_a_later_mouse() {
    let t = logitech_target();
    let hid = fake(&t);
    hid.fail_request_with(&[0x11, 0xFF, 0, 0x1B], 5);
    // Only the first failure is reported.
    hid.fail_request_with(&[0x11, 0, 0, 0x1B], 87);
    script_empty(&hid, &[1, 3, 4, 5, 6]);
    script_device(&hid, 2, MOUSE, &FEATURES, 1);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 2);
    assert_eq!(summary(&results[0]).device_index, 2);
    assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz: 1000 });
    let failed = &results[1];
    assert!(is_failed(failed));
    assert!(matches!(&failed.outcome, ProbeOutcome::Failed { error } if error.contains("=5)")));
}

#[test]
fn hidpp_failure_after_a_mouse_is_still_reported_and_the_sweep_goes_on() {
    let t = logitech_target();
    let hid = fake(&t);
    script_empty(&hid, &[0xFF, 0, 3, 4, 5]);
    script_device(&hid, 1, MOUSE, &FEATURES, 1);
    hid.fail_request_with(&[0x11, 2, 0, 0x1B], 5);
    script_device(&hid, 6, MOUSE, &FEATURES, 2);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 3);
    assert_eq!(summary(&results[0]).device_index, 1);
    assert_eq!(summary(&results[1]).device_index, 6);
    assert!(is_failed(&results[2]));
}

#[test]
fn hidpp_untyped_device_does_not_hide_that_no_mouse_replied() {
    let t = logitech_target();
    for failing in [false, true] {
        let hid = fake(&t);
        // A receiver without 0x0005, and the mouse in slot 1 asleep or out of reach.
        script_device(&hid, 0xFF, RECEIVER, &[0x0001], 1);
        if failing {
            hid.fail_request_with(&[0x11, 1, 0, 0x1B], 5);
        }
        script_empty(&hid, &[0, 2, 3, 4, 5, 6]);

        let results = run(&t, &hid);

        assert_eq!(results.len(), 2);
        assert!(note(&results[0]).contains("type is unknown"));
        if failing {
            assert!(is_failed(&results[1]));
        } else {
            assert_eq!(results[1].outcome, ProbeOutcome::NoReply);
            assert_eq!(results[1].hidpp, None);
        }
    }
}

#[test]
fn hidpp_trackball_is_read_like_a_mouse() {
    let t = logitech_target();
    let hid = fake(&t);
    script_device(&hid, DIRECT, TRACKBALL, &FEATURES, 8);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz: 125 });
    assert_eq!(summary(&results[0]).name.as_deref(), Some(NAME));
    // It ends the sweep, as a wired mouse does.
    assert!(hid.sent().iter().all(|r| r[1] == DIRECT));
}

#[test]
fn hidpp_direct_device_that_is_not_a_mouse_is_named_by_its_type_number() {
    let t = logitech_target();
    for index in [0xFF, 0x00] {
        let hid = fake(&t);
        script_device(&hid, index, KEYBOARD, &FEATURES, 1);
        // Slots are still checked, and the keyboard in one is skipped.
        script_device(&hid, 1, KEYBOARD, &FEATURES, 1);
        script_empty(&hid, &ALL_INDEXES);

        let results = run(&t, &hid);

        assert_eq!(results.len(), 2);
        assert_eq!(
            note(&results[0]),
            "a device of type 0 answered, which is not a mouse"
        );
        assert_eq!(summary(&results[0]).device_index, index);
        assert_eq!(results[1].outcome, ProbeOutcome::NoReply);
        assert!(hid.sent().iter().any(|r| r[1] == 6));
    }
}

#[test]
fn hidpp_receiver_itself_is_skipped_without_a_result() {
    let t = logitech_target();
    let hid = fake(&t);
    script_device(&hid, 0xFF, RECEIVER, &FEATURES, 1);
    script_empty(&hid, &ALL_INDEXES);

    let results = run(&t, &hid);

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].outcome, ProbeOutcome::NoReply);
}

#[test]
fn hidpp_feature_list_stops_at_its_time_limit_and_keeps_what_was_read() {
    let t = logitech_target();
    let probe = |hid: &ScriptedHid, limit: u64| {
        let limit = Duration::from_millis(limit);
        logitech::probe_with_list_limit(&mut guarded(hid, &t), &t, limit).unwrap()
    };
    let hid = fake(&t);
    // The third feature comes only after the first try's half second, past the limit.
    let request = [0x11, DIRECT, 1, 0x1B, 3];
    let third = hidpp(DIRECT, 1, 0x1B, &FEATURES[2].to_be_bytes());
    hid.on_output_in_turn(&request, vec![vec![], vec![third]]);
    script_wired(&hid, &FEATURES, 1);

    let results = probe(&hid, 450);

    assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz: 1000 });
    assert_eq!(summary(&results[0]).features, FEATURES[..3]);
    assert!(!summary(&results[0]).features_complete);

    let hid = fake(&t);
    script_wired(&hid, &FEATURES, 1);
    let results = probe(&hid, 0);
    assert_eq!(results[0].outcome, ProbeOutcome::Rate { hz: 1000 });
    assert!(summary(&results[0]).features.is_empty());
    assert!(!summary(&results[0]).features_complete);
}

#[test]
fn hidpp_feature_list_cut_short_by_an_error_is_incomplete() {
    let t = logitech_target();
    let hid = fake(&t);
    let error = error_reply(DIRECT, 1, 0x1B, 0x02);
    hid.on_output(&[0x11, DIRECT, 1, 0x1B, 5], vec![error]);
    script_wired(&hid, &FEATURES, 1);

    let results = run(&t, &hid);

    assert_eq!(summary(&results[0]).features, FEATURES[..4]);
    assert!(!summary(&results[0]).features_complete);
}
