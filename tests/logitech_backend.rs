//! The Logitech backend against a fake receiver laid out like the one in the first scan report.
//! An unscripted request is met with silence, which costs a second.

mod common;

use std::sync::Arc;

use common::scan_fixtures::{collection, hidpp, on_lookup, scripted_form, target};
use common::scripted_hid::ScriptedHid;
use razerautopollingrate::hardware::devices::{
    classify_known_mouse, MouseBackendKind, CRAZYLIGHT_VENDOR_ID, CRAZYLIGHT_WIRELESS_PID,
    LOGITECH_SUPERSTRIKE_NAME,
};
use razerautopollingrate::hardware::discovery::DiscoverySummary;
use razerautopollingrate::hardware::logitech_backend::{LogitechBackend, LogitechCache};
use razerautopollingrate::hardware::runtime::{BackendError, MouseBackend};
use razerautopollingrate::hardware::win_usb_enum::UsbDeviceSummary;

const VID: u16 = 0x046D;
const PID: u16 = 0xC54F;
const NAME: &str = "PRO X3 SUPERSTRIKE";

// Where the report says the mouse has each feature.
const NAME_AT: u8 = 0x03;
const RATE_AT: u8 = 0x1E;
const PROFILES_AT: u8 = 0x21;

fn path(interface: u8, col: u8) -> String {
    format!("\\\\?\\HID#VID_046D&PID_C54F&MI_{interface:02X}&COL{col:02}#7&1")
}

fn receiver() -> ScriptedHid {
    let mut short = collection(&path(2, 1), Some(2), Some(1), 0xFF43, 0x0301);
    (short.input_len, short.output_len) = (7, 7);
    let mut long = collection(&path(2, 2), Some(2), Some(2), 0xFF43, 0x0302);
    (long.input_len, long.output_len) = (20, 20);
    let mouse = collection(&path(0, 0), Some(0), None, 0x0001, 0x0002);
    let mut keyboard = collection(&path(1, 1), Some(1), Some(1), 0x0001, 0x0006);
    (keyboard.input_len, keyboard.output_len) = (17, 2);
    // Scripted replies go to whoever reads first, so the long reports' collection comes first.
    ScriptedHid::new(vec![target(
        VID,
        PID,
        "",
        vec![long, short, mouse, keyboard],
    )])
}

fn answer(hid: &ScriptedHid, at: u8, function: u8, params: &[u8], payload: &[u8]) {
    let function = (function << 4) | 0x0B;
    let request = [&[0x11, 1, at, function], params].concat();
    hid.on_output(&request, vec![hidpp(1, at, function, payload)]);
}

/// Scripts a mouse that says it is `name`, offers the rates in `mask` and reports each of
/// `codes` in turn when asked for its rate. The first matching script wins.
fn script_mouse(hid: &ScriptedHid, name: &str, mask: u8, codes: &[u8]) {
    for (feature, at) in [(0x0005, NAME_AT), (0x8061, RATE_AT), (0x8100, PROFILES_AT)] {
        on_lookup(hid, 1, feature, vec![hidpp(1, 0, 0x0B, &[at])]);
    }
    answer(hid, NAME_AT, 0, &[], &[name.len() as u8]);
    for (i, chunk) in name.as_bytes().chunks(16).enumerate() {
        answer(hid, NAME_AT, 1, &[i as u8 * 16], chunk);
    }
    answer(hid, RATE_AT, 1, &[], &[0, mask]);
    let turns = codes
        .iter()
        .map(|&code| vec![hidpp(1, RATE_AT, 0x2B, &[code])])
        .collect();
    hid.on_output_in_turn(&[0x11, 1, RATE_AT, 0x2B, 1], turns);
    // The cable's rate, which is not the one in use.
    answer(hid, RATE_AT, 2, &[0], &[0]);
}

fn on_set(hid: &ScriptedHid, code: u8, reply: Vec<u8>) {
    hid.on_output(&[0x11, 1, RATE_AT, 0x3B, code], vec![reply]);
}

fn accepted() -> Vec<u8> {
    hidpp(1, RATE_AT, 0x3B, &[])
}

fn refused(error: u8) -> Vec<u8> {
    hidpp(1, 0xFF, RATE_AT, &[0x3B, error])
}

/// The rate codes sent to the mouse.
fn writes(hid: &ScriptedHid) -> Vec<u8> {
    let sent = hid.sent();
    let set = sent.iter().map(|r| scripted_form(r));
    set.filter(|r| r[1..4] == [1, RATE_AT, 0x3B])
        .map(|r| r[4])
        .collect()
}

fn opened<'a>(
    hid: &'a ScriptedHid,
    cache: &Arc<LogitechCache>,
) -> Result<LogitechBackend<'a>, BackendError> {
    let mut backend = LogitechBackend::new(hid, Arc::clone(cache), PID);
    backend.discover()?;
    backend.open()?;
    Ok(backend)
}

fn error_of<T>(result: Result<T, BackendError>) -> String {
    result.err().expect("an error").to_string()
}

#[test]
fn reads_the_wireless_rate_and_the_rates_on_offer() {
    let hid = receiver();
    script_mouse(&hid, NAME, 0x7F, &[3]);

    let mut backend = opened(&hid, &Arc::default()).unwrap();

    assert_eq!(backend.get_polling_rate().unwrap(), 1000);
    assert_eq!(
        backend.supported_rates(),
        [125, 250, 500, 1000, 2000, 4000, 8000]
    );
    assert!(backend.is_8k_compatible() && backend.can_write());
    assert_eq!(backend.name(), Some(LOGITECH_SUPERSTRIKE_NAME));
    assert!(writes(&hid).is_empty());
    // Only the receiver's settings interface was touched.
    assert!(hid.opened().iter().all(|p| p.contains("MI_02")));
    assert!(hid.sent().iter().all(|r| r.len() == 20 && r[1] == 1));
}

#[test]
fn a_known_mouse_costs_one_request_per_check() {
    let hid = receiver();
    script_mouse(&hid, NAME, 0x7F, &[3]);
    let cache = Arc::default();
    opened(&hid, &cache).unwrap().get_polling_rate().unwrap();
    let before = hid.sent().len();

    opened(&hid, &cache).unwrap().get_polling_rate().unwrap();

    assert_eq!(hid.sent().len(), before + 1);
}

#[test]
fn sets_every_rate_and_reads_it_back() {
    for (code, hz) in [125, 250, 500, 1000, 2000, 4000, 8000]
        .into_iter()
        .enumerate()
    {
        let code = code as u8;
        let hid = receiver();
        // The old rate is still reported once after the change.
        script_mouse(&hid, NAME, 0x7F, &[(code + 1) % 7, (code + 1) % 7, code]);
        on_set(&hid, code, accepted());
        let mut backend = opened(&hid, &Arc::default()).unwrap();
        assert_ne!(backend.get_polling_rate().unwrap(), hz);

        assert_eq!(backend.set_polling_rate(hz).unwrap(), hz);

        assert_eq!(writes(&hid), [code]);
    }
}

#[test]
fn onboard_profile_is_explained_and_not_switched_off_or_retried() {
    let hid = receiver();
    script_mouse(&hid, NAME, 0x7F, &[3]);
    answer(&hid, PROFILES_AT, 2, &[], &[1]);
    on_set(&hid, 6, refused(0x02));
    on_set(&hid, 5, refused(0x02));
    let cache = Arc::default();

    let first = error_of(opened(&hid, &cache).unwrap().set_polling_rate(8000));
    let second = error_of(opened(&hid, &cache).unwrap().set_polling_rate(8000));

    assert!(first.contains("onboard memory profile"), "{first}");
    assert_eq!(first, second);
    assert_eq!(writes(&hid), [6]);
    // Another rate is tried at once.
    error_of(opened(&hid, &cache).unwrap().set_polling_rate(4000));
    assert_eq!(writes(&hid), [6, 5]);
    let mode_set = |r: &Vec<u8>| r[2] == PROFILES_AT && r[3] >> 4 != 2;
    assert!(!hid.sent().iter().any(mode_set));
}

#[test]
fn a_rate_that_does_not_stick_is_an_error() {
    let hid = receiver();
    script_mouse(&hid, NAME, 0x7F, &[3]);
    answer(&hid, PROFILES_AT, 2, &[], &[2]);
    on_set(&hid, 6, accepted());

    let error = error_of(
        opened(&hid, &Arc::default())
            .unwrap()
            .set_polling_rate(8000),
    );

    assert_eq!(
        error,
        "The mouse did not switch to 8000 Hz (it stays at 1000 Hz)"
    );
}

#[test]
fn a_rate_that_is_not_on_offer_is_never_sent() {
    let hid = receiver();
    script_mouse(&hid, NAME, 0x0F, &[3]);
    let mut backend = opened(&hid, &Arc::default()).unwrap();
    assert!(!backend.is_8k_compatible());

    for hz in [2000, 8000, 333] {
        assert!(error_of(backend.set_polling_rate(hz)).contains("does not offer"));
    }

    assert!(writes(&hid).is_empty());
}

#[test]
fn another_mouse_on_the_same_receiver_is_named_and_left_alone() {
    let hid = receiver();
    script_mouse(&hid, "PRO X SUPERLIGHT 2", 0x7F, &[3]);
    let cache = Arc::default();

    let error = error_of(opened(&hid, &cache));
    let sent = hid.sent().len();
    let again = error_of(opened(&hid, &cache));

    assert_eq!(error, "PRO X SUPERLIGHT 2 is not supported yet");
    assert_eq!(error, again);
    assert_eq!(hid.sent().len(), sent, "it was asked again");
    assert!(hid.sent().iter().all(|r| r[2] != RATE_AT));
}

#[test]
fn a_mouse_swapped_since_the_last_check_is_not_written_to() {
    let hid = receiver();
    script_mouse(&hid, NAME, 0x7F, &[3]);
    let mut backend = opened(&hid, &Arc::default()).unwrap();
    hid.clear_output_replies();
    script_mouse(&hid, "PRO X SUPERLIGHT 2", 0x7F, &[3]);

    assert!(error_of(backend.set_polling_rate(500)).contains("not supported yet"));

    assert!(writes(&hid).is_empty());
}

#[test]
fn a_sleeping_mouse_is_reported_and_recovers() {
    let hid = receiver();
    // What the receiver says for a mouse that is out of reach, on its short-report collection.
    let away = vec![0x10, 1, 0x8F, 0x00, 0x0B, 0x04, 0x00];
    hid.on_output_from(&path(2, 1), &[0x11, 1, 0x00, 0x0B], vec![away]);
    let cache = Arc::default();
    assert!(error_of(opened(&hid, &cache)).contains("asleep or switched off"));

    hid.clear_output_replies();
    script_mouse(&hid, NAME, 0x7F, &[4]);
    let mut backend = opened(&hid, &cache).unwrap();
    assert_eq!(backend.get_polling_rate().unwrap(), 2000);

    hid.clear_output_replies();
    assert!(error_of(backend.get_polling_rate()).contains("did not answer"));
}

#[test]
fn an_unknown_rate_value_is_an_error() {
    let hid = receiver();
    script_mouse(&hid, NAME, 0x7F, &[7]);
    let mut backend = opened(&hid, &Arc::default()).unwrap();
    assert!(error_of(backend.get_polling_rate()).contains("0x07"));
}

#[test]
fn logitech_comes_after_razer_and_pulsar() {
    let usb = |vendor_id, product_id| UsbDeviceSummary {
        vendor_id,
        product_id,
        serial_number: None,
    };
    let pulsar = usb(CRAZYLIGHT_VENDOR_ID, CRAZYLIGHT_WIRELESS_PID);
    let alone = DiscoverySummary::classify(&[usb(VID, PID)]);
    let fallback = alone.fallback_mouse().unwrap();
    assert_eq!(fallback.backend, MouseBackendKind::Logitech);
    assert!(alone.connection_token(&fallback).is_some());
    assert_eq!(alone.available_mice(), [fallback]);

    let both = DiscoverySummary::classify(&[usb(VID, PID), pulsar]);
    assert_eq!(
        both.fallback_mouse().unwrap().backend,
        MouseBackendKind::Pulsar
    );
    assert_eq!(classify_known_mouse(VID, 0xC547, None), None);
}

const DPI_AT: u8 = 0x1D;

/// Scripts a mouse on a 4000 Hz onboard profile that refuses 500 Hz once, then takes it.
/// `rates`, `dpis` and `modes` are what it reports in turn.
fn script_override(hid: &ScriptedHid, rates: &[u8], dpis: &[u16], modes: &[u8]) {
    let in_turn = |at: u8, function: u8, payloads: Vec<Vec<u8>>| {
        let turns = payloads.iter().map(|p| vec![hidpp(1, at, function, p)]);
        hid.on_output_in_turn(&[0x11, 1, at, function], turns.collect());
    };
    let dpi = |v: &u16| {
        let [h, l] = v.to_be_bytes();
        vec![0, h, l, 0x03, 0x20, h, l, 0x03, 0x20, 2]
    };
    in_turn(DPI_AT, 0x5B, dpis.iter().map(dpi).collect());
    in_turn(DPI_AT, 0x6B, vec![vec![]]);
    in_turn(PROFILES_AT, 0x2B, modes.iter().map(|&m| vec![m]).collect());
    in_turn(PROFILES_AT, 0x1B, vec![vec![]]);
    on_lookup(hid, 1, 0x2202, vec![hidpp(1, 0, 0x0B, &[DPI_AT])]);
    hid.on_output_in_turn(
        &[0x11, 1, RATE_AT, 0x3B, 2],
        vec![vec![refused(0x02)], vec![accepted()]],
    );
    script_mouse(hid, NAME, 0x7F, rates);
}

fn overriding<'a>(
    hid: &'a ScriptedHid,
    cache: &Arc<LogitechCache>,
    g_hub: fn() -> bool,
) -> LogitechBackend<'a> {
    let mut backend =
        LogitechBackend::new(hid, Arc::clone(cache), PID).overriding_onboard_profile(true, g_hub);
    backend.discover().unwrap();
    backend.open().unwrap();
    backend
}

/// The parameters of every request to one function.
fn asked(hid: &ScriptedHid, at: u8, function: u8) -> Vec<Vec<u8>> {
    let sent = hid.sent();
    let to_it = sent.iter().filter(|r| r[2] == at && r[3] >> 4 == function);
    to_it.map(|r| r[4..10].to_vec()).collect()
}

fn modes_set(hid: &ScriptedHid) -> Vec<u8> {
    asked(hid, PROFILES_AT, 1).iter().map(|p| p[0]).collect()
}

#[test]
fn with_permission_the_profile_is_off_only_while_another_rate_is_needed() {
    let hid = receiver();
    // Profile rate, 500 Hz after the change, then the profile's again.
    script_override(&hid, &[5, 2, 5], &[800], &[1, 2, 1]);
    let cache = Arc::default();

    let mut backend = overriding(&hid, &cache, || false);
    assert_eq!(backend.set_polling_rate(500).unwrap(), 500);
    assert_eq!(modes_set(&hid), [2]);
    // The DPI had not changed, so it was not written.
    assert!(asked(&hid, DPI_AT, 6).is_empty());

    let mut backend = overriding(&hid, &cache, || false);
    assert_eq!(backend.set_polling_rate(4000).unwrap(), 4000);
    assert_eq!(modes_set(&hid), [2, 1]);
    // The profile brought its rate back by itself.
    assert_eq!(writes(&hid), [2, 2]);
}

#[test]
fn a_dpi_that_changes_with_the_profile_is_put_back() {
    let hid = receiver();
    script_override(&hid, &[5, 2], &[800, 1600, 800], &[1, 2]);

    let mut backend = overriding(&hid, &Arc::default(), || false);

    assert_eq!(backend.set_polling_rate(500).unwrap(), 500);
    assert_eq!(asked(&hid, DPI_AT, 6), [[0, 0x03, 0x20, 0x03, 0x20, 2]]);
}

#[test]
fn a_dpi_that_cannot_be_kept_gives_the_profile_back_and_is_not_retried() {
    let hid = receiver();
    script_override(&hid, &[5], &[800, 1600], &[1, 2, 1]);

    let mut backend = overriding(&hid, &Arc::default(), || false);

    for _ in 0..2 {
        assert!(error_of(backend.set_polling_rate(500)).contains("did not keep its DPI"));
    }
    assert_eq!(modes_set(&hid), [2, 1]);
}

#[test]
fn the_profile_is_restored_once_when_the_app_lets_go() {
    let hid = receiver();
    script_override(&hid, &[5, 2], &[800], &[1, 2, 1]);
    let cache = Arc::default();
    let restore = || LogitechBackend::new(&hid, Arc::clone(&cache), PID).restore_onboard_profile();
    restore().unwrap();
    assert!(hid.sent().is_empty(), "nothing had been switched off");

    let mut backend = overriding(&hid, &cache, || false);
    backend.set_polling_rate(500).unwrap();
    restore().unwrap();
    restore().unwrap();

    assert_eq!(modes_set(&hid), [2, 1]);
}

#[test]
fn a_g_hub_started_since_keeps_control() {
    let hid = receiver();
    script_override(&hid, &[5, 2], &[800], &[1, 2]);
    let cache = Arc::default();
    overriding(&hid, &cache, || false)
        .set_polling_rate(500)
        .unwrap();

    LogitechBackend::new(&hid, cache, PID)
        .overriding_onboard_profile(true, || true)
        .restore_onboard_profile()
        .unwrap();

    assert_eq!(modes_set(&hid), [2]);
}
