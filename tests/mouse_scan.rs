mod common;

use std::time::{Duration, Instant};

use common::scripted_hid::ScriptedHid;
use razerautopollingrate::hardware::pulsar_protocol::{
    build_command_packet, build_memory_read_packet, build_memory_write_packet,
};
use razerautopollingrate::hardware::razer_reports::get_razer_report;
use razerautopollingrate::hardware::scan::layout::{list_scan_targets, same_device_path};
use razerautopollingrate::hardware::scan::wire::{CancelFlag, GuardedIo, ScanIoError};
use razerautopollingrate::hardware::scan::{ScanCollection, ScanConnection, ScanTarget};
use razerautopollingrate::hardware::win_hid::{
    open_feature_handle_with_fallback, FeatureAccessMode, HidError, HidOpenFailure, HidPlatform,
};

const GUID_A: &str = "{4d1e55b2-f16f-11cf-88cb-001111000030}";

fn collection(
    path: &str,
    interface: Option<u8>,
    collection: Option<u8>,
    usage_page: u16,
    usage: u16,
) -> ScanCollection {
    ScanCollection {
        path: path.to_string(),
        interface,
        collection,
        usage_page,
        usage,
        input_len: 8,
        output_len: 0,
        feature_len: 0,
        input_ids: Vec::new(),
        output_ids: Vec::new(),
        feature_ids: Vec::new(),
        read_error: None,
    }
}

fn target(vid: u16, pid: u16, serial: &str, collections: Vec<ScanCollection>) -> ScanTarget {
    ScanTarget {
        vendor_id: vid,
        product_id: pid,
        product_name: Some("Test Mouse".to_string()),
        manufacturer: Some("Test Maker".to_string()),
        firmware_version: Some(0x0102),
        connection: ScanConnection::Unknown,
        collections,
        serial_number: Some(serial.to_string()),
        duplicate: false,
    }
}

fn mouse_path(vid: u16, pid: u16, mi: u8, instance: &str) -> String {
    format!("\\\\?\\HID#VID_{vid:04X}&PID_{pid:04X}&MI_{mi:02X}#{instance}#{GUID_A}")
}

fn logitech(instance: &str, serial: &str) -> ScanTarget {
    target(
        0x046D,
        0xC094,
        serial,
        vec![
            collection(
                &mouse_path(0x046D, 0xC094, 0, instance),
                Some(0),
                None,
                0x01,
                0x02,
            ),
            collection(
                &mouse_path(0x046D, 0xC094, 1, instance),
                Some(1),
                None,
                0xFF00,
                0x02,
            ),
        ],
    )
}

#[test]
fn lists_only_devices_that_have_a_mouse_collection() {
    let keyboard = target(
        0x1234,
        0x5678,
        "K1",
        vec![collection(
            &mouse_path(0x1234, 0x5678, 0, "7&2&0&0000"),
            Some(0),
            None,
            0x01,
            0x06,
        )],
    );
    let hid = ScriptedHid::new(vec![logitech("7&1&0&0000", "S1"), keyboard]);

    let targets = list_scan_targets(&hid).unwrap();

    assert_eq!(targets.len(), 1);
    assert_eq!(
        (targets[0].vendor_id, targets[0].product_id),
        (0x046D, 0xC094)
    );
    assert_eq!(targets[0].collections.len(), 2);
    assert!(!targets[0].duplicate);
    assert_eq!(targets[0].serial_number.as_deref(), Some("S1"));
}

#[test]
fn groups_collections_and_parses_interface_and_collection() {
    let mut vendor = collection(
        "\\\\?\\HID#VID_046D&PID_C094&MI_01&Col02#7&1&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}",
        None,
        None,
        0xFF00,
        0x02,
    );
    vendor.input_len = 20;
    vendor.output_len = 20;
    vendor.feature_len = 7;
    vendor.input_ids = vec![0x11];
    vendor.output_ids = vec![0x10, 0x11];
    vendor.feature_ids = vec![0x05];
    let mouse = collection(
        "\\\\?\\HID#VID_046D&PID_C094&MI_00#7&1&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
        None,
        None,
        0x01,
        0x02,
    );
    let hid = ScriptedHid::new(vec![target(0x046D, 0xC094, "S1", vec![mouse, vendor])]);

    let targets = list_scan_targets(&hid).unwrap();

    assert_eq!(targets.len(), 1);
    let t = &targets[0];
    assert_eq!(t.product_name.as_deref(), Some("Test Mouse"));
    assert_eq!(t.manufacturer.as_deref(), Some("Test Maker"));
    assert_eq!(t.firmware_version, Some(0x0102));
    let v = t
        .collections
        .iter()
        .find(|c| c.usage_page == 0xFF00)
        .unwrap();
    assert_eq!((v.interface, v.collection), (Some(1), Some(2)));
    assert_eq!((v.input_len, v.output_len, v.feature_len), (20, 20, 7));
    assert_eq!(v.input_ids, vec![0x11]);
    assert_eq!(v.output_ids, vec![0x10, 0x11]);
    assert_eq!(v.feature_ids, vec![0x05]);
    assert!(v.is_vendor_specific());
    let m = t.collections.iter().find(|c| c.usage_page == 0x01).unwrap();
    assert_eq!((m.interface, m.collection), (Some(0), None));
    assert!(!m.is_vendor_specific());
}

#[test]
fn two_identical_mice_are_flagged_as_duplicate() {
    let hid = ScriptedHid::new(vec![
        logitech("7&1&0&0000", "S1"),
        logitech("7&9&0&0000", "S2"),
    ]);

    let targets = list_scan_targets(&hid).unwrap();

    assert_eq!(targets.len(), 1);
    assert!(targets[0].duplicate);
    assert_eq!(targets[0].collections.len(), 2);
}

#[test]
fn mice_with_different_ids_are_not_duplicates() {
    let hid = ScriptedHid::new(vec![
        logitech("7&1&0&0000", "S1"),
        target(
            0x046D,
            0xC08B,
            "S2",
            vec![collection(
                &mouse_path(0x046D, 0xC08B, 0, "7&3&0&0000"),
                Some(0),
                None,
                0x01,
                0x02,
            )],
        ),
    ]);

    let targets = list_scan_targets(&hid).unwrap();

    assert_eq!(targets.len(), 2);
    assert!(targets.iter().all(|t| !t.duplicate));
}

#[test]
fn connection_is_inferred_from_the_path() {
    let usb = logitech("7&1&0&0000", "S1");
    let bluetooth = target(
        0x046D,
        0xB023,
        "S2",
        vec![collection(
            "\\\\?\\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002046d_PID&b023#8&1#{4d1e55b2-f16f-11cf-88cb-001111000030}",
            None,
            None,
            0x01,
            0x02,
        )],
    );
    let hid = ScriptedHid::new(vec![usb, bluetooth]);

    let targets = list_scan_targets(&hid).unwrap();

    let by_pid = |pid| targets.iter().find(|t| t.product_id == pid).unwrap();
    assert_eq!(by_pid(0xC094).connection, ScanConnection::Usb);
    assert_eq!(by_pid(0xB023).connection, ScanConnection::Bluetooth);
}

#[test]
fn raw_input_and_setupapi_paths_match() {
    let raw_input = "\\\\?\\HID#VID_046D&PID_C094&MI_00#7&1#{guid-a}";
    let setupapi = "\\\\?\\hid#vid_046d&pid_c094&mi_00#7&1#{guid-b}";
    assert!(same_device_path(raw_input, setupapi));
    assert!(!same_device_path(
        raw_input,
        "\\\\?\\HID#VID_046D&PID_C094&MI_01#7&1#{guid-a}"
    ));
    assert!(!same_device_path(
        raw_input,
        "\\\\?\\HID#VID_046D&PID_C094&MI_00#7&2#{guid-a}"
    ));
}

#[test]
fn scripted_hid_tells_the_two_output_paths_apart_and_replays_replies() {
    let hid = ScriptedHid::new(vec![logitech("7&1&0&0000", "S1")]);
    let path = mouse_path(0x046D, 0xC094, 1, "7&1&0&0000");
    hid.on_output(&[0x10, 0x01], vec![vec![0x11, 0x01, 0xAA]]);
    let mut input = hid.open_input(&path).unwrap();

    hid.write_output_report(&path, &[0x10, 0x01, 0x00], 500)
        .unwrap();
    hid.send_output_report(&path, &[0x20]).unwrap();

    assert_eq!(hid.sent(), vec![vec![0x10, 0x01, 0x00], vec![0x20]]);
    assert_eq!(
        hid.sent_by_write_output_report(),
        vec![vec![0x10, 0x01, 0x00]]
    );
    assert_eq!(hid.sent_by_send_output_report(), vec![vec![0x20]]);
    assert_eq!(hid.opened().len(), 3);
    let mut buf = [0u8; 8];
    assert_eq!(input.read_timeout(&mut buf, 100).unwrap(), 3);
    assert_eq!(&buf[..3], &[0x11, 0x01, 0xAA]);
    assert!(matches!(
        input.read_timeout(&mut buf, 100),
        Err(HidError::Timeout(100))
    ));
}

#[test]
fn scripted_hid_feature_replies_follow_the_request_and_failures_carry_the_code() {
    let hid = ScriptedHid::new(vec![logitech("7&1&0&0000", "S1")]);
    let path = mouse_path(0x046D, 0xC094, 1, "7&1&0&0000");
    hid.on_feature(&[0x05, 0x01], &[0x05, 0x01, 0x42]);
    let mut feature = hid.open_feature(&path).unwrap();
    feature.send_feature_report(&[0x05, 0x01, 0x00]).unwrap();
    assert_eq!(
        feature.get_feature_report(0x05, 3).unwrap(),
        vec![0x05, 0x01, 0x42]
    );

    hid.fail_with(1167);
    match hid.write_output_report(&path, &[0x10], 100) {
        Err(HidError::Win32 { code, .. }) => assert_eq!(code, 1167),
        other => panic!("expected Win32 error, got {other:?}"),
    }
    assert!(hid.sent_by_write_output_report().is_empty());
}

#[test]
fn win32_errors_display_like_the_old_message() {
    let text = "HID ReadFile failed (Win32Error=23)";
    let err = HidError::Win32 {
        context: text.to_string(),
        code: 23,
    };
    assert_eq!(err.to_string(), text);
    assert_eq!(
        err.to_string(),
        HidError::Message(text.to_string()).to_string()
    );
}

#[test]
fn collection_numbers_are_hexadecimal() {
    let mut cols = Vec::new();
    for (n, name) in [(0x0A, "Col0A"), (0x10, "Col10")] {
        cols.push((
            n,
            collection(
                &format!("\\\\?\\HID#VID_1234&PID_5678&MI_00&{name}#7&1#{GUID_A}"),
                None,
                None,
                0x01,
                0x02,
            ),
        ));
    }
    let hid = ScriptedHid::new(vec![target(
        0x1234,
        0x5678,
        "S",
        cols.iter().map(|(_, c)| c.clone()).collect(),
    )]);

    let targets = list_scan_targets(&hid).unwrap();

    let found: Vec<Option<u8>> = targets[0]
        .collections
        .iter()
        .map(|c| c.collection)
        .collect();
    assert_eq!(found, vec![Some(0x0A), Some(0x10)]);
}

#[test]
fn one_mouse_with_col0a_and_col0b_is_not_a_duplicate() {
    let make = |name: &str| {
        collection(
            &format!("\\\\?\\HID#VID_1234&PID_5678&MI_00&{name}#7&1#{GUID_A}"),
            None,
            None,
            0x01,
            0x02,
        )
    };
    let hid = ScriptedHid::new(vec![target(
        0x1234,
        0x5678,
        "S",
        vec![make("Col0A"), make("Col0B")],
    )]);

    let targets = list_scan_targets(&hid).unwrap();

    assert!(!targets[0].duplicate);
    assert_eq!(targets[0].collections.len(), 2);
}

#[test]
fn successful_reads_leave_read_error_empty() {
    let hid = ScriptedHid::new(vec![logitech("7&1&0&0000", "S1")]);
    let targets = list_scan_targets(&hid).unwrap();
    assert!(targets[0]
        .collections
        .iter()
        .all(|c| c.read_error.is_none()));
}

#[test]
fn failed_inspect_is_recorded_as_a_code_and_the_collection_stays_listed() {
    let hid = ScriptedHid::new(vec![logitech("7&1&0&0000", "S1")]);
    hid.fail_inspect_with(1167);
    let targets = list_scan_targets(&hid).unwrap();
    assert_eq!(targets[0].collections.len(), 2);
    assert!(targets[0]
        .collections
        .iter()
        .all(|c| c.read_error == Some(1167)));
}

#[test]
fn failed_describe_is_recorded_as_a_code_and_the_collection_stays_listed() {
    let hid = ScriptedHid::new(vec![logitech("7&1&0&0000", "S1")]);
    hid.fail_describe_with(433);
    let targets = list_scan_targets(&hid).unwrap();
    assert_eq!(targets[0].collections.len(), 2);
    assert!(targets[0]
        .collections
        .iter()
        .all(|c| c.read_error == Some(433)));
}

#[test]
fn a_failure_without_a_code_is_recorded_as_zero() {
    // The fake has no scripted collection for this path, so its errors are plain messages.
    let hid = ScriptedHid::new(vec![logitech("7&1&0&0000", "S1")]);
    let mut infos = hid.enumerate(0, 0).unwrap();
    assert_eq!(infos.len(), 2);
    infos.clear();
    let ghost = ScriptedGhost(hid);
    let targets = list_scan_targets(&ghost).unwrap();
    assert!(targets[0]
        .collections
        .iter()
        .all(|c| c.read_error == Some(0)));
}

/// Enumerates devices but cannot read any of them, with errors that carry no code.
struct ScriptedGhost(ScriptedHid);

impl HidPlatform for ScriptedGhost {
    fn enumerate(
        &self,
        v: u16,
        p: u16,
    ) -> Result<Vec<razerautopollingrate::hardware::win_hid::HidDeviceInfo>, HidError> {
        self.0.enumerate(v, p)
    }
    fn inspect_caps(
        &self,
        _path: &str,
    ) -> Result<razerautopollingrate::hardware::win_hid::HidCaps, HidError> {
        Err(HidError::Message("no code".to_string()))
    }
    fn open_input(
        &self,
        path: &str,
    ) -> Result<Box<dyn razerautopollingrate::hardware::win_hid::HidInputHandle>, HidError> {
        self.0.open_input(path)
    }
    fn send_output_report(&self, path: &str, report: &[u8]) -> Result<(), HidError> {
        self.0.send_output_report(path, report)
    }
    fn open_feature(
        &self,
        path: &str,
    ) -> Result<Box<dyn razerautopollingrate::hardware::win_hid::HidFeatureHandle>, HidError> {
        self.0.open_feature(path)
    }
    fn close_all_output_handles(&self) {}
}

// ============================================================================
// Guarded sending
// ============================================================================

const SHORT: Duration = Duration::from_millis(20);

/// A mouse with a standard mouse collection (index 0) and a vendor-specific one (index 1) that
/// declares every report ID the allowlist uses.
fn wire_target(vid: u16, pid: u16) -> ScanTarget {
    let mut mouse = collection(&mouse_path(vid, pid, 0, "7&1"), Some(0), None, 0x01, 0x02);
    mouse.feature_len = 91;
    let mut vendor = vendor_collection(vid, pid, 1);
    vendor.output_len = 100;
    vendor.feature_len = 100;
    vendor.output_ids = vec![0x00, 0x03, 0x08, 0x10, 0x11];
    vendor.feature_ids = vec![0x00, 0x04, 0x05];
    target(vid, pid, "S1", vec![mouse, vendor])
}

fn vendor_collection(vid: u16, pid: u16, mi: u8) -> ScanCollection {
    let mut c = collection(&mouse_path(vid, pid, mi, "7&1"), Some(mi), None, 0xFF00, 1);
    c.input_len = 64;
    c
}

fn guarded<'a>(hid: &'a ScriptedHid, target: &'a ScanTarget) -> GuardedIo<'a> {
    GuardedIo::new(hid, target, CancelFlag::default())
}

fn fake(target: &ScanTarget) -> ScriptedHid {
    ScriptedHid::new(vec![target.clone()])
}

fn assert_untouched(hid: &ScriptedHid) {
    assert!(hid.opened().is_empty(), "opened {:?}", hid.opened());
    assert!(hid.sent().is_empty(), "sent {:02X?}", hid.sent());
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Feature,
    Output,
}

fn try_send(
    hid: &ScriptedHid,
    target: &ScanTarget,
    kind: Kind,
    request: &[u8],
) -> Result<(), ScanIoError> {
    let col = &target.collections[1];
    let mut io = guarded(hid, target);
    match kind {
        Kind::Feature => io.feature_set(col, request),
        Kind::Output => io
            .output_exchange(col, request, SHORT, &mut |_| true)
            .map(|_| ()),
    }
}

fn assert_allowed(vid: u16, pid: u16, kind: Kind, request: &[u8]) {
    let t = wire_target(vid, pid);
    let hid = fake(&t);
    hid.on_output(&[], vec![vec![0x01]]);
    assert_eq!(
        try_send(&hid, &t, kind, request),
        Ok(()),
        "{vid:04X}:{pid:04X} {request:02X?}"
    );
    assert_eq!(hid.sent(), vec![request.to_vec()]);
}

fn assert_refused(vid: u16, pid: u16, kind: Kind, request: &[u8]) {
    let t = wire_target(vid, pid);
    let hid = fake(&t);
    hid.on_output(&[], vec![vec![0x01]]);
    assert_eq!(
        try_send(&hid, &t, kind, request),
        Err(ScanIoError::NotAllowed),
        "{vid:04X}:{pid:04X} {kind:?} {request:02X?}"
    );
    assert_untouched(&hid);
}

fn razer_request(class: u8, id: u8, size: u8, arg0: u8) -> Vec<u8> {
    let mut request = vec![0x00];
    request.extend(get_razer_report(0x1F, class, id, size, arg0, 0));
    request
}

fn padded(command: &[u8], len: usize) -> Vec<u8> {
    let mut request = command.to_vec();
    request.resize(len, 0);
    request
}

#[test]
fn allowlist_accepts_each_documented_request_and_nothing_adjacent() {
    use Kind::{Feature, Output};
    struct Row {
        ids: Vec<(u16, u16)>,
        near_miss: (u16, u16),
        kind: Kind,
        request: Vec<u8>,
        /// Length of the command without its padding.
        command_len: usize,
    }
    let razer = vec![(0x1532, 0x00C1), (0x1532, 0xFFFF)];
    let pulsar = vec![(0x3710, 0x5406), (0x3710, 0x9999)];
    let mut sinowealth: Vec<(u16, u16)> = [0x0027, 0x0029, 0x0033, 0x0036, 0x0051, 0x1007]
        .map(|pid| (0x258A, pid))
        .to_vec();
    sinowealth.push((0x3794, 0xA000));
    let roccat: Vec<(u16, u16)> = [0x2E22, 0x2DC2, 0x2DBE, 0x2DCB, 0x2E24]
        .map(|pid| (0x1E7D, pid))
        .to_vec();

    let mut rows = vec![
        Row {
            ids: razer.clone(),
            near_miss: (0x1533, 0x00C1),
            kind: Feature,
            request: razer_request(0x00, 0xC0, 0x01, 0x00),
            command_len: 91,
        },
        Row {
            ids: razer,
            near_miss: (0x1533, 0x00C1),
            kind: Feature,
            request: razer_request(0x00, 0x8E, 0x02, 0x01),
            command_len: 91,
        },
        Row {
            ids: pulsar.clone(),
            near_miss: (0x3711, 0x5406),
            kind: Output,
            request: build_command_packet(0x0E).to_vec(),
            command_len: 17,
        },
        Row {
            ids: pulsar,
            near_miss: (0x3711, 0x5406),
            kind: Output,
            request: build_memory_read_packet(0x0000, 2).unwrap().to_vec(),
            command_len: 17,
        },
        Row {
            ids: vec![(0x0B05, 0x1958), (0x0B05, 0x1816)],
            near_miss: (0x0B05, 0x1ACE),
            kind: Output,
            request: padded(&[0x00, 0x12, 0x04], 65),
            command_len: 3,
        },
        Row {
            ids: vec![(0x0B05, 0x1ACE), (0x0B05, 0x1AD7)],
            near_miss: (0x0B05, 0x1ACF),
            kind: Output,
            request: padded(&[0x03, 0x12, 0x04], 64),
            command_len: 3,
        },
        Row {
            ids: sinowealth.clone(),
            near_miss: (0x258A, 0x0012),
            kind: Feature,
            request: vec![0x05, 0x11, 0, 0, 0, 0],
            command_len: 6,
        },
        Row {
            ids: sinowealth,
            near_miss: (0x3794, 0x0036),
            kind: Feature,
            request: vec![0x05, 0x11, 0, 0, 0, 0],
            command_len: 6,
        },
    ];
    rows.extend((0..=4).map(|profile| Row {
        ids: roccat.clone(),
        near_miss: (0x1E7D, 0x2E23),
        kind: Feature,
        request: vec![0x04, profile, 0x80],
        command_len: 3,
    }));

    for row in rows {
        let (kind, request) = (row.kind, &row.request);
        for (vid, pid) in row.ids {
            assert_allowed(vid, pid, kind, request);
            // Zero padding up to the collection's own report length is fine, data is not.
            assert_allowed(vid, pid, kind, &padded(request, 100));
            let mut dirty = padded(request, 100);
            dirty[99] = 1;
            assert_refused(vid, pid, kind, &dirty);

            assert_allowed(vid, pid, kind, &request[..row.command_len]);
            assert_refused(vid, pid, kind, &request[..row.command_len - 1]);
            assert_refused(vid, pid, kind, &[]);
            let other_kind = if kind == Feature { Output } else { Feature };
            assert_refused(vid, pid, other_kind, request);
            for i in 0..request.len() {
                // Roccat's profile byte has five allowed values; 0x40 leaves all of them.
                let mut changed = request.clone();
                changed[i] ^= 0x40;
                assert_refused(vid, pid, kind, &changed);
            }
        }
        assert_refused(row.near_miss.0, row.near_miss.1, kind, request);
    }
    assert_refused(0x1E7D, 0x2E22, Feature, &[0x04, 0x05, 0x80]);
}

#[test]
fn valid_checksums_do_not_make_other_commands_allowed() {
    // Setters that pair with the two allowed Razer reads.
    for request in [
        razer_request(0x00, 0x40, 0x01, 0x01),
        razer_request(0x00, 0x0E, 0x02, 0x01),
    ] {
        assert_refused(0x1532, 0x00C1, Kind::Feature, &request);
    }
    for packet in [
        build_memory_write_packet(0x0000, &[0x01, 0x54]).unwrap(),
        build_memory_read_packet(0x0000, 3).unwrap(),
        build_memory_read_packet(0x00B5, 2).unwrap(),
        build_command_packet(0x07),
    ] {
        assert_refused(0x3710, 0x5406, Kind::Output, &packet);
    }
}

#[test]
fn firmware_update_command_is_never_allowed() {
    for pid in [0x0027, 0x0029, 0x0033, 0x0036, 0x0051, 0x1007] {
        for kind in [Kind::Feature, Kind::Output] {
            assert_refused(0x258A, pid, kind, &[0x05, 0x75, 0, 0, 0, 0]);
        }
    }
}

#[test]
fn unknown_vendor_can_send_nothing() {
    for request in [
        razer_request(0x00, 0xC0, 0x01, 0x00),
        build_command_packet(0x0E).to_vec(),
        padded(&[0x00, 0x12, 0x04], 65),
        vec![0x05, 0x11, 0, 0, 0, 0],
        vec![0x04, 0x00, 0x80],
    ] {
        assert_refused(0x1038, 0x1234, Kind::Feature, &request);
        assert_refused(0x1038, 0x1234, Kind::Output, &request);
    }
    let t = wire_target(0x1038, 0x1234);
    let hid = fake(&t);
    assert_eq!(
        guarded(&hid, &t).hidpp_request(&t.collections[1], 0xFF, 0x0000, 1, [0, 0, 0x5A]),
        Err(ScanIoError::NotAllowed)
    );
    assert_untouched(&hid);
}

#[test]
fn only_the_targets_own_collections_are_used() {
    let other_mouse = wire_target(0x1532, 0x00B3);
    for vid in [0x1532, 0x3710, 0x046D] {
        let picked = wire_target(vid, 0x00C1);
        let hid = ScriptedHid::new(vec![picked.clone(), other_mouse.clone()]);
        let mut io = guarded(&hid, &picked);
        // The right path with invented facts is not one of the target's collections either.
        let mut forged = picked.collections[0].clone();
        forged.usage_page = 0xFF00;
        forged.output_len = 100;
        forged.output_ids = vec![0x08, 0x11];

        for col in [&other_mouse.collections[1], &forged] {
            assert_eq!(
                io.feature_set(col, &razer_request(0x00, 0xC0, 0x01, 0x00)),
                Err(ScanIoError::NotAllowed)
            );
            assert_eq!(io.feature_get(col, 0, 91), Err(ScanIoError::NotAllowed));
            assert_eq!(
                io.output_exchange(col, &build_command_packet(0x0E), SHORT, &mut |_| true),
                Err(ScanIoError::NotAllowed)
            );
            assert_eq!(
                io.hidpp_request(col, 0xFF, 0x0000, 1, [0, 0, 0x5A]),
                Err(ScanIoError::NotAllowed)
            );
        }
        assert_untouched(&hid);
    }
}

#[test]
fn output_reports_go_only_to_vendor_collections_and_features_to_any() {
    let mut t = wire_target(0x3710, 0x9999);
    t.collections[0].output_len = 17;
    t.collections[0].output_ids = vec![0x08];
    let hid = fake(&t);
    assert_eq!(
        guarded(&hid, &t).output_exchange(
            &t.collections[0],
            &build_command_packet(0x0E),
            SHORT,
            &mut |_| true
        ),
        Err(ScanIoError::NotAllowed)
    );
    assert_untouched(&hid);

    let t = wire_target(0x1532, 0x00C1);
    let hid = fake(&t);
    guarded(&hid, &t)
        .feature_set(&t.collections[0], &razer_request(0x00, 0xC0, 0x01, 0x00))
        .unwrap();
    assert_eq!(hid.sent().len(), 1);
}

#[test]
fn requests_the_collection_cannot_carry_are_refused() {
    let refused = |change: &dyn Fn(&mut ScanCollection)| {
        for (vid, kind, request) in [
            (0x1532, Kind::Feature, razer_request(0x00, 0xC0, 0x01, 0x00)),
            (0x3710, Kind::Output, build_command_packet(0x0E).to_vec()),
        ] {
            let mut t = wire_target(vid, 0x9999);
            change(&mut t.collections[1]);
            let hid = fake(&t);
            assert_eq!(
                try_send(&hid, &t, kind, &request),
                Err(ScanIoError::NotAllowed)
            );
            assert_untouched(&hid);
        }
    };
    // The mouse could receive the command cut short.
    refused(&|c| {
        c.feature_len = 8;
        c.output_len = 8;
    });
    refused(&|c| {
        c.feature_ids = vec![0x05];
        c.output_ids = vec![0x05];
    });
    // The layout could not be read, so nothing says what this collection accepts.
    refused(&|c| c.read_error = Some(0));
}

#[test]
fn undeclared_feature_report_is_not_read() {
    let mut t = wire_target(0x1E7D, 0x2E22);
    t.collections.push(vendor_collection(0x1E7D, 0x2E22, 2));
    t.collections[2].read_error = Some(5);
    let hid = fake(&t);
    hid.on_feature(&[], &[0x05, 0x06, 0x03]);
    let mut io = guarded(&hid, &t);

    // Not declared; declares no IDs, so only 0; IDs could not be read.
    for (col, id) in [(1, 0x06), (0, 0x05), (2, 0x00)] {
        assert_eq!(
            io.feature_get(&t.collections[col], id, 3),
            Err(ScanIoError::NotAllowed)
        );
    }
    assert_untouched(&hid);

    assert!(io.feature_get(&t.collections[0], 0x00, 3).is_ok());
    assert_eq!(
        io.feature_get(&t.collections[1], 0x05, 3),
        Ok(vec![0x05, 0x06, 0x03])
    );
    assert!(hid.sent().is_empty());
}

#[test]
fn listeners_open_first_and_only_on_vendor_collections() {
    let mut t = wire_target(0x3710, 0x9999);
    let keyboard_path = mouse_path(0x3710, 0x9999, 2, "7&1");
    t.collections
        .push(collection(&keyboard_path, Some(2), None, 0x01, 0x06));
    t.collections.push(vendor_collection(0x3710, 0x9999, 3));
    let hid = fake(&t);
    hid.on_output(&[0x08], vec![vec![0x08, 0x0E]]);

    try_send(&hid, &t, Kind::Output, &build_command_packet(0x0E)).unwrap();

    let (vendor, second) = (&t.collections[1].path, &t.collections[3].path);
    // The last one is the send.
    assert_eq!(hid.opened(), [vendor, second, vendor].map(String::clone));
}

#[test]
fn one_unusable_listener_does_not_stop_the_others() {
    let mut t = wire_target(0x3710, 0x9999);
    t.collections.push(vendor_collection(0x3710, 0x9999, 3));
    let (first, second) = (&t.collections[1].path, &t.collections[2].path);
    let request = build_command_packet(0x0E);
    let device = || {
        let hid = fake(&t);
        hid.on_output(&[0x08], vec![vec![0x08, 0x0E]]);
        hid
    };

    let hid = device();
    hid.fail_open_with(first, 5);
    assert_eq!(try_send(&hid, &t, Kind::Output, &request), Ok(()));

    let hid = device();
    hid.fail_read_with(first, 5);
    assert_eq!(try_send(&hid, &t, Kind::Output, &request), Ok(()));

    let hid = device();
    hid.fail_open_with(first, 5);
    hid.fail_open_with(second, 5);
    assert!(matches!(
        try_send(&hid, &t, Kind::Output, &request),
        Err(ScanIoError::Open(_))
    ));
    assert!(hid.sent().is_empty());

    let hid = device();
    hid.fail_open_with(second, 1167);
    assert_eq!(
        try_send(&hid, &t, Kind::Output, &request),
        Err(ScanIoError::Unplugged)
    );
    assert!(hid.sent().is_empty());

    let hid = device();
    hid.fail_read_with(first, 5);
    hid.fail_read_with(second, 5);
    assert!(matches!(
        try_send(&hid, &t, Kind::Output, &request),
        Err(ScanIoError::Transport(_))
    ));
    assert_eq!(hid.sent().len(), 1);
}

#[test]
fn unfamiliar_mice_use_write_file() {
    for (vid, pid, request) in [
        (0x0B05, 0x1958, padded(&[0x00, 0x12, 0x04], 65)),
        (0x3710, 0x9999, build_command_packet(0x0E).to_vec()),
    ] {
        let t = wire_target(vid, pid);
        let hid = fake(&t);
        hid.on_output(&[], vec![vec![0x01]]);
        try_send(&hid, &t, Kind::Output, &request).unwrap();
        assert_eq!(hid.sent_by_write_output_report(), vec![request]);
        assert!(hid.sent_by_send_output_report().is_empty());
    }

    // Logitech, here with a product ID that is a known Pulsar one.
    let t = wire_target(0x046D, 0x5406);
    let hid = fake(&t);
    hid.on_output(&[0x11, 0xFF, 0x00, 0x1B], vec![hidpp(0xFF, 0, 0x1B, &[4])]);
    guarded(&hid, &t)
        .hidpp_request(&t.collections[1], 0xFF, 0x0000, 1, [0, 0, 0x5A])
        .unwrap();
    assert_eq!(hid.sent_by_write_output_report().len(), 1);
    assert!(hid.sent_by_send_output_report().is_empty());

    // Mice the app already drives keep the transport it already uses for them.
    for pid in [0x5406, 0x3414, 0x3524] {
        let t = wire_target(0x3710, pid);
        let hid = fake(&t);
        hid.on_output(&[], vec![vec![0x01]]);
        let request = build_command_packet(0x0E);
        try_send(&hid, &t, Kind::Output, &request).unwrap();
        assert_eq!(hid.sent_by_send_output_report(), vec![request.to_vec()]);
        assert!(hid.sent_by_write_output_report().is_empty());
    }
}

#[test]
fn gives_up_after_three_tries_then_reports_no_reply() {
    let t = wire_target(0x3710, 0x9999);
    let hid = fake(&t);
    // Something answers every time, but never what was asked for.
    hid.on_output(&[], vec![vec![0x08, 0x04]]);
    let request = build_command_packet(0x0E);
    let mut seen = 0;
    let started = Instant::now();

    let result =
        guarded(&hid, &t).output_exchange(&t.collections[1], &request, SHORT, &mut |reply| {
            seen += 1;
            reply.starts_with(&[0x08, 0x0E])
        });

    assert_eq!(result, Err(ScanIoError::NoReply));
    assert_eq!(hid.sent(), vec![request.to_vec(); 3]);
    assert_eq!(seen, 3);
    assert!(started.elapsed() >= SHORT * 3);
}

#[test]
fn a_reply_to_a_later_try_is_returned_without_further_sends() {
    let t = wire_target(0x3710, 0x9999);
    let hid = fake(&t);
    hid.stay_silent_for(1);
    hid.on_output(&[], vec![vec![0x08, 0x04], vec![0x08, 0x0E]]);
    let result = guarded(&hid, &t).output_exchange(
        &t.collections[1],
        &build_command_packet(0x0E),
        SHORT,
        &mut |reply| reply.starts_with(&[0x08, 0x0E]),
    );
    assert_eq!(result, Ok(vec![0x08, 0x0E]));
    assert_eq!(hid.sent().len(), 2);
}

#[test]
fn cancel_stops_before_the_next_send() {
    // Cancelled during the first try: no second send.
    let t = wire_target(0x3710, 0x9999);
    let hid = fake(&t);
    hid.on_output(&[], vec![vec![0x08, 0x04]]);
    let cancel = CancelFlag::default();
    let mut io = GuardedIo::new(&hid, &t, cancel.clone());
    let request = build_command_packet(0x0E);
    let result = io.output_exchange(&t.collections[1], &request, SHORT, &mut |_| {
        cancel.cancel();
        false
    });
    assert_eq!(result, Err(ScanIoError::Cancelled));
    assert_eq!(hid.sent().len(), 1);
    assert!(cancel.is_cancelled());

    // Already cancelled: nothing is sent or opened at all.
    let opened = hid.opened().len();
    let result = io.output_exchange(&t.collections[1], &request, SHORT, &mut |_| true);
    assert_eq!(result, Err(ScanIoError::Cancelled));
    assert_eq!(hid.sent().len(), 1);
    assert_eq!(hid.opened().len(), opened);

    let t = wire_target(0x258A, 0x0036);
    let hid = fake(&t);
    let mut io = GuardedIo::new(&hid, &t, cancel);
    let col = &t.collections[1];
    assert_eq!(
        io.feature_set(col, &[0x05, 0x11, 0, 0, 0, 0]),
        Err(ScanIoError::Cancelled)
    );
    assert_eq!(io.feature_get(col, 0x04, 100), Err(ScanIoError::Cancelled));
    assert_untouched(&hid);
}

#[test]
fn cancel_interrupts_a_long_wait() {
    let t = wire_target(0x3710, 0x9999);
    let hid = fake(&t);
    let cancel = CancelFlag::default();
    let remote = cancel.clone();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        remote.cancel();
    });
    let started = Instant::now();
    let result = GuardedIo::new(&hid, &t, cancel).output_exchange(
        &t.collections[1],
        &build_command_packet(0x0E),
        Duration::from_secs(5),
        &mut |_| true,
    );
    canceller.join().unwrap();
    assert_eq!(result, Err(ScanIoError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn unplugged_mouse_is_reported_as_unplugged() {
    let request = build_command_packet(0x0E);
    for code in [1167, 433, 2] {
        for pid in [0x5406, 0x9999] {
            let t = wire_target(0x3710, pid);
            let hid = fake(&t);
            hid.fail_with(code);
            assert_eq!(
                try_send(&hid, &t, Kind::Output, &request),
                Err(ScanIoError::Unplugged)
            );

            // Unplugged while waiting for the reply.
            let hid = fake(&t);
            hid.fail_read_with(&t.collections[1].path, code);
            assert_eq!(
                try_send(&hid, &t, Kind::Output, &request),
                Err(ScanIoError::Unplugged)
            );
            assert_eq!(hid.sent().len(), 1);

            // Unplugged between opening the listener and sending.
            let hid = fake(&t);
            hid.fail_send_with(code);
            assert_eq!(
                try_send(&hid, &t, Kind::Output, &request),
                Err(ScanIoError::Unplugged)
            );
        }

        let t = wire_target(0x258A, 0x0036);
        let hid = fake(&t);
        hid.fail_with(code);
        let mut io = guarded(&hid, &t);
        let col = &t.collections[1];
        assert_eq!(
            io.feature_set(col, &[0x05, 0x11, 0, 0, 0, 0]),
            Err(ScanIoError::Unplugged)
        );
        assert_eq!(io.feature_get(col, 0x04, 100), Err(ScanIoError::Unplugged));
    }

    // Any other code is an ordinary failure.
    let t = wire_target(0x258A, 0x0036);
    let hid = fake(&t);
    hid.fail_with(5);
    assert!(matches!(
        guarded(&hid, &t).feature_get(&t.collections[1], 0x04, 100),
        Err(ScanIoError::Open(_))
    ));
}

#[test]
fn unplugged_code_survives_the_query_only_fallback() {
    let err = open_feature_handle_with_fallback(|mode| {
        let code = match mode {
            FeatureAccessMode::ReadWrite => 5,
            FeatureAccessMode::QueryOnly => 1167,
        };
        Err::<usize, _>(HidOpenFailure {
            retry_query_only: mode == FeatureAccessMode::ReadWrite,
            error: HidError::Win32 {
                context: format!("code {code}"),
                code,
            },
        })
    })
    .unwrap_err();
    assert!(matches!(err, HidError::Win32 { code: 1167, .. }));
    assert_eq!(
        err.to_string(),
        "code 5 (query-only fallback also failed: code 1167)"
    );
}

/// A 20-byte HID++ long report. Software ID 0x0B in `function` stands for the one the request
/// used: the fake device and `scripted_form` translate it.
fn hidpp(device: u8, feature_index: u8, function: u8, payload: &[u8]) -> Vec<u8> {
    let mut report = vec![0x11, device, feature_index, function];
    report.extend(payload);
    padded(&report, 20)
}

/// A sent HID++ request as scripts write it, with its software ID replaced by 0x0B.
fn scripted_form(request: &[u8]) -> Vec<u8> {
    assert_ne!(request[3] & 0x0F, 0, "software ID 0 marks notifications");
    let mut request = request.to_vec();
    request[3] = (request[3] & 0xF0) | 0x0B;
    request
}

/// Scripts the root feature's answer to "which index has this feature?".
fn on_lookup(hid: &ScriptedHid, device: u8, feature: u16, replies: Vec<Vec<u8>>) {
    let [hi, lo] = feature.to_be_bytes();
    hid.on_output(&[0x11, device, 0x00, 0x0B, hi, lo], replies);
}

fn lookup(
    io: &mut GuardedIo<'_>,
    col: &ScanCollection,
    device: u8,
    feature: u16,
) -> Result<[u8; 16], ScanIoError> {
    let [hi, lo] = feature.to_be_bytes();
    io.hidpp_request(col, device, 0x0000, 0, [hi, lo, 0])
}

#[test]
fn hidpp_request_uses_the_index_learned_from_the_mouse() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[9])]);
    hid.on_output(&[0x11, 1, 9, 0x1B], vec![hidpp(1, 9, 0x1B, &[2])]);
    let mut io = guarded(&hid, &t);

    assert_eq!(lookup(&mut io, col, 1, 0x8060).unwrap()[0], 9);
    assert_eq!(
        io.hidpp_request(col, 1, 0x8060, 1, [0; 3]).unwrap()[..2],
        [2, 0]
    );
    let sent: Vec<_> = hid.sent().iter().map(|r| scripted_form(r)).collect();
    let ask_root = hidpp(1, 0, 0x0B, &[0x80, 0x60]);
    assert_eq!(sent, [ask_root.clone(), ask_root, hidpp(1, 9, 0x1B, &[])]);
}

#[test]
fn hidpp_setter_is_rejected() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    let features = [(0x0001, 1), (0x0005, 2), (0x8060, 9), (0x8061, 10)];
    for (feature, index) in features {
        on_lookup(&hid, 1, feature, vec![hidpp(1, 0, 0x0B, &[index])]);
    }
    let mut io = guarded(&hid, &t);
    for (feature, _) in features {
        lookup(&mut io, col, 1, feature).unwrap();
    }
    let (sent, opened) = (hid.sent().len(), hid.opened().len());

    // Every function outside the table, including ones that do not fit the 4-bit field.
    for (feature, first_refused) in [
        (0x0000, 2),
        (0x0001, 2),
        (0x0005, 3),
        (0x8060, 2),
        (0x8061, 0),
        (0x0003, 0),
    ] {
        for function in first_refused..=u8::MAX {
            assert_eq!(
                io.hidpp_request(col, 1, feature, function, [0; 3]),
                Err(ScanIoError::NotAllowed),
                "{feature:04X} function {function}"
            );
        }
    }
    // Parameters a function does not take are padding, and padding must be zero.
    for (feature, function, params) in [
        (0x0000, 0, [0x80, 0x60, 1]),
        (0x0000, 1, [1, 0, 0x5A]),
        (0x0000, 1, [0, 1, 0x5A]),
        (0x0001, 0, [1, 0, 0]),
        (0x0001, 1, [1, 1, 0]),
        (0x0005, 0, [1, 0, 0]),
        (0x0005, 1, [1, 0, 1]),
        (0x0005, 2, [1, 0, 0]),
        (0x8060, 0, [1, 0, 0]),
        (0x8060, 1, [1, 0, 0]),
    ] {
        assert_eq!(
            io.hidpp_request(col, 1, feature, function, params),
            Err(ScanIoError::NotAllowed),
            "{feature:04X} function {function} {params:?}"
        );
    }
    for device in [7, 8, 0x80, 0xFE] {
        assert_eq!(
            io.hidpp_request(col, device, 0x0000, 1, [0, 0, 0x5A]),
            Err(ScanIoError::NotAllowed)
        );
    }
    assert_eq!((hid.sent().len(), hid.opened().len()), (sent, opened));
}

#[test]
fn every_documented_hidpp_request_is_sent() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    for device in [0xFF, 0, 1, 2, 3, 4, 5, 6] {
        let hid = fake(&t);
        let mut io = guarded(&hid, &t);
        for (feature, index) in [(0x0001, 1), (0x0005, 2), (0x8060, 9)] {
            on_lookup(
                &hid,
                device,
                feature,
                vec![hidpp(device, 0, 0x0B, &[index])],
            );
            lookup(&mut io, col, device, feature).unwrap();
        }
        for (feature, index, function, params) in [
            (0x0000, 0, 1, [0, 0, 0x5A]),
            (0x0001, 1, 0, [0, 0, 0]),
            (0x0001, 1, 1, [7, 0, 0]),
            (0x0005, 2, 0, [0, 0, 0]),
            (0x0005, 2, 1, [16, 0, 0]),
            (0x0005, 2, 2, [0, 0, 0]),
            (0x8060, 9, 0, [0, 0, 0]),
            (0x8060, 9, 1, [0, 0, 0]),
        ] {
            let request = hidpp(device, index, (function << 4) | 0x0B, &params);
            hid.on_output(&request, vec![request.clone()]);
            io.hidpp_request(col, device, feature, function, params)
                .unwrap();
            assert_eq!(scripted_form(hid.sent().last().unwrap()), request);
        }
    }
}

#[test]
fn raw_hidpp_requests_are_refused() {
    // Even ones hidpp_request would send: it alone tracks what each index means.
    for request in [
        hidpp(0xFF, 0, 0x1B, &[0, 0, 0x5A]),
        hidpp(0xFF, 0, 0x0B, &[0x80, 0x60]),
        hidpp(0xFF, 9, 0x2B, &[1]),
        vec![0x10, 0xFF, 0x80, 0x00, 0, 0, 0],
    ] {
        assert_refused(0x046D, 0xC094, Kind::Output, &request);
        assert_refused(0x046D, 0xC094, Kind::Feature, &request);
    }
}

#[test]
fn unlearned_hidpp_index_is_rejected() {
    let mut t = wire_target(0x046D, 0xC094);
    let mut second = t.collections[1].clone();
    second.path = mouse_path(0x046D, 0xC094, 2, "7&1");
    second.interface = Some(2);
    t.collections.push(second);
    let col = &t.collections[1];
    let assert_unknown =
        |io: &mut GuardedIo<'_>, col: &ScanCollection, device: u8, feature: u16| {
            assert_eq!(
                io.hidpp_request(col, device, feature, 0, [0; 3]),
                Err(ScanIoError::NotAllowed)
            );
        };

    let hid = fake(&t);
    on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[9])]);
    on_lookup(&hid, 2, 0x8060, vec![hidpp(2, 0, 0x0B, &[0])]);
    on_lookup(&hid, 3, 0x8060, vec![hidpp(3, 0, 0x0B, &[0x80])]);
    let mut io = guarded(&hid, &t);
    assert_unknown(&mut io, col, 1, 0x8060);
    assert_untouched(&hid);

    lookup(&mut io, col, 1, 0x8060).unwrap();
    // Another device index, another collection and another feature were not asked.
    assert_unknown(&mut io, col, 0xFF, 0x8060);
    assert_unknown(&mut io, &t.collections[2], 1, 0x8060);
    assert_unknown(&mut io, col, 1, 0x0005);
    // Index 0 means the feature is absent.
    assert_eq!(lookup(&mut io, col, 2, 0x8060).unwrap()[0], 0);
    assert_unknown(&mut io, col, 2, 0x8060);
    // From 0x80 up, older receivers read this byte as a register command.
    lookup(&mut io, col, 3, 0x8060).unwrap();
    assert_unknown(&mut io, col, 3, 0x8060);
    // Only an index that could be learned is asked for twice.
    assert_eq!(hid.sent().len(), 4);

    // What one scan learned is not carried into another.
    assert_unknown(&mut guarded(&hid, &t), col, 1, 0x8060);
}

#[test]
fn hidpp_ignores_replies_that_do_not_echo_the_request() {
    let t = wire_target(0x046D, 0xC094);
    let hid = fake(&t);
    let mut short = hidpp(1, 0, 0x0B, &[7]);
    short.truncate(19);
    let mut other_report = hidpp(1, 0, 0x0B, &[7]);
    other_report[0] = 0x12;
    let mut replies = vec![
        hidpp(2, 0, 0x0B, &[7]),             // another device
        hidpp(1, 3, 0x0B, &[7]),             // another feature
        hidpp(1, 0, 0x1B, &[7]),             // another function
        hidpp(1, 0, 0x01, &[7]),             // other software
        hidpp(1, 0xFF, 0x00, &[0x01, 0x05]), // an error for other software
        hidpp(1, 0xFF, 0x03, &[0x0B, 0x05]), // an error for another feature
        hidpp(2, 0xFF, 0x00, &[0x0B, 0x05]), // an error for another device
        vec![0x11],
    ];
    replies.extend([short, other_report, hidpp(1, 0, 0x0B, &[9])]);
    on_lookup(&hid, 1, 0x8060, replies);

    let reply = lookup(&mut guarded(&hid, &t), &t.collections[1], 1, 0x8060);

    assert_eq!(reply.unwrap()[0], 9);
    assert_eq!(hid.sent().len(), 2);
}

#[test]
fn hidpp_error_reply_fails_at_once() {
    // HID++ 2.0 errors use 0xFF. HID++ 1.0 receivers use 0x8F, usually in a short report.
    for reply in [
        hidpp(1, 0xFF, 0x00, &[0x0B, 0x05]),
        hidpp(1, 0x8F, 0x00, &[0x0B, 0x08]),
        vec![0x10, 1, 0x8F, 0x00, 0x0B, 0x08, 0x00],
    ] {
        let t = wire_target(0x046D, 0xC094);
        let col = &t.collections[1];
        let hid = fake(&t);
        on_lookup(&hid, 1, 0x8060, vec![reply]);
        let mut io = guarded(&hid, &t);
        assert!(matches!(
            lookup(&mut io, col, 1, 0x8060),
            Err(ScanIoError::Transport(_))
        ));
        assert_eq!(hid.sent().len(), 1);
        assert_eq!(
            io.hidpp_request(col, 1, 0x8060, 1, [0; 3]),
            Err(ScanIoError::NotAllowed)
        );
    }
}

#[test]
fn hidpp_needs_a_vendor_collection_that_carries_long_reports() {
    let refused = |change: &dyn Fn(&mut ScanCollection)| {
        let mut t = wire_target(0x046D, 0xC094);
        change(&mut t.collections[1]);
        let hid = fake(&t);
        assert_eq!(
            guarded(&hid, &t).hidpp_request(&t.collections[1], 0xFF, 0x0000, 1, [0, 0, 0x5A]),
            Err(ScanIoError::NotAllowed)
        );
        assert_untouched(&hid);
    };
    refused(&|c| c.output_ids = vec![0x10]);
    refused(&|c| c.output_ids = vec![]);
    refused(&|c| c.output_len = 7);
    refused(&|c| c.usage_page = 0x0C);
    refused(&|c| c.read_error = Some(0));
}

#[test]
fn two_features_claiming_one_index_are_both_refused() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    on_lookup(&hid, 1, 0x0005, vec![hidpp(1, 0, 0x0B, &[3])]);
    on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[3])]);
    let mut io = guarded(&hid, &t);

    lookup(&mut io, col, 1, 0x0005).unwrap();
    assert!(matches!(
        lookup(&mut io, col, 1, 0x8060),
        Err(ScanIoError::Transport(_))
    ));
    for feature in [0x0005, 0x8060] {
        assert_eq!(
            io.hidpp_request(col, 1, feature, 0, [0; 3]),
            Err(ScanIoError::NotAllowed)
        );
    }
}

/// Every kind of request to `device` on `col` is refused without touching the mouse.
fn assert_hidpp_ended(hid: &ScriptedHid, io: &mut GuardedIo<'_>, col: &ScanCollection, device: u8) {
    let before = (hid.sent().len(), hid.opened().len());
    assert_eq!(
        lookup(io, col, device, 0x8060),
        Err(ScanIoError::NotAllowed)
    );
    for (feature, function, params) in [
        (0x0000, 1, [0, 0, 0x5A]),
        (0x0001, 0, [0; 3]),
        (0x8060, 1, [0; 3]),
    ] {
        assert_eq!(
            io.hidpp_request(col, device, feature, function, params),
            Err(ScanIoError::NotAllowed)
        );
    }
    assert_eq!((hid.sent().len(), hid.opened().len()), before);
}

/// `wire_target` for Logitech with a second HID++ collection on interface 2 (index 2).
fn two_interface_logitech() -> ScanTarget {
    let mut t = wire_target(0x046D, 0xC094);
    let mut second = t.collections[1].clone();
    second.path = mouse_path(0x046D, 0xC094, 2, "7&1");
    second.interface = Some(2);
    t.collections.push(second);
    t
}

#[test]
fn unanswered_lookup_ends_hidpp_for_that_device_index_only() {
    let t = two_interface_logitech();
    let (col, other_col) = (&t.collections[1], &t.collections[2]);
    let hid = fake(&t);
    on_lookup(&hid, 1, 0x0001, vec![hidpp(1, 0, 0x0B, &[3])]);
    let mut io = guarded(&hid, &t);
    lookup(&mut io, col, 1, 0x0001).unwrap();

    hid.stay_silent_for(3);
    assert_eq!(lookup(&mut io, col, 1, 0x0005), Err(ScanIoError::NoReply));
    // A late answer to 0x0005 would be read as the answer to this lookup.
    on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[4])]);
    assert_hidpp_ended(&hid, &mut io, col, 1);

    on_lookup(&hid, 2, 0x8060, vec![hidpp(2, 0, 0x0B, &[9])]);
    assert_eq!(lookup(&mut io, col, 2, 0x8060).unwrap()[0], 9);
    assert_eq!(lookup(&mut io, other_col, 1, 0x8060).unwrap()[0], 4);
}

#[test]
fn lookup_that_fails_after_a_send_ends_hidpp_for_that_device_index() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];

    // The send itself failed, so it is not known whether the mouse got it.
    let hid = fake(&t);
    hid.fail_send_with(5);
    let mut io = guarded(&hid, &t);
    assert!(matches!(
        lookup(&mut io, col, 1, 0x0005),
        Err(ScanIoError::Transport(_))
    ));
    assert_hidpp_ended(&hid, &mut io, col, 1);

    // Listening failed after the send.
    let hid = fake(&t);
    hid.fail_read_with(&col.path, 5);
    let mut io = guarded(&hid, &t);
    assert!(matches!(
        lookup(&mut io, col, 1, 0x0005),
        Err(ScanIoError::Transport(_))
    ));
    assert_hidpp_ended(&hid, &mut io, col, 1);

    // Cancelled while waiting.
    let hid = fake(&t);
    let cancel = CancelFlag::default();
    let mut io = GuardedIo::new(&hid, &t, cancel.clone());
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        cancel.cancel();
    });
    assert_eq!(lookup(&mut io, col, 1, 0x0005), Err(ScanIoError::Cancelled));
    canceller.join().unwrap();
    assert_eq!(hid.sent().len(), 1);
    assert_hidpp_ended(&hid, &mut io, col, 1);

    // Nothing was sent, so no late answer can exist.
    let hid = fake(&t);
    hid.fail_open_with(&col.path, 5);
    let mut io = guarded(&hid, &t);
    for _ in 0..2 {
        assert!(matches!(
            lookup(&mut io, col, 1, 0x0005),
            Err(ScanIoError::Open(_))
        ));
    }
}

#[test]
fn error_replies_and_unanswered_pings_do_not_block_later_lookups() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    on_lookup(&hid, 1, 0x0005, vec![hidpp(1, 0xFF, 0x00, &[0x0B, 0x05])]);
    on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[9])]);
    let mut io = guarded(&hid, &t);

    assert_eq!(
        io.hidpp_request(col, 1, 0x0000, 1, [0, 0, 0x5A]),
        Err(ScanIoError::NoReply)
    );
    assert!(matches!(
        lookup(&mut io, col, 1, 0x0005),
        Err(ScanIoError::Transport(_))
    ));
    assert_eq!(lookup(&mut io, col, 1, 0x8060).unwrap()[0], 9);
}

#[test]
fn contradicting_lookups_end_hidpp_for_that_device_index() {
    // One of the two answers was late, so the real answer may still be on its way.
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    for feature in [0x0001, 0x0005] {
        on_lookup(&hid, 1, feature, vec![hidpp(1, 0, 0x0B, &[3])]);
    }
    on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[4])]);
    let mut io = guarded(&hid, &t);
    lookup(&mut io, col, 1, 0x0001).unwrap();
    assert!(matches!(
        lookup(&mut io, col, 1, 0x0005),
        Err(ScanIoError::Transport(_))
    ));
    assert_hidpp_ended(&hid, &mut io, col, 1);
}

/// Two interfaces can both speak HID++ with the same device indexes. Their replies look alike.
#[test]
fn hidpp_replies_count_only_from_the_interface_that_was_asked() {
    let mut t = two_interface_logitech();
    // The same interface's short-report collection, where receivers send their errors.
    let mut short = vendor_collection(0x046D, 0xC094, 1);
    short.path = short.path.replace("&MI_01", "&MI_01&Col01");
    short.collection = Some(1);
    t.collections.push(short);
    let (col, other, short) = (&t.collections[1], &t.collections[2], &t.collections[3]);
    let prefix = [0x11, 1, 0x00, 0x0B, 0x80, 0x60];

    for stray in [hidpp(1, 0, 0x0B, &[3]), hidpp(1, 0xFF, 0x00, &[0x0B, 0x05])] {
        let hid = fake(&t);
        hid.on_output_from(&other.path, &prefix, vec![stray]);
        let mut io = guarded(&hid, &t);
        assert_eq!(lookup(&mut io, col, 1, 0x8060), Err(ScanIoError::NoReply));
        assert!(!hid.opened().contains(&other.path));
    }

    let hid = fake(&t);
    let error = vec![0x10, 1, 0x8F, 0x00, 0x0B, 0x08, 0x00];
    hid.on_output_from(&short.path, &prefix, vec![error]);
    assert!(matches!(
        lookup(&mut guarded(&hid, &t), col, 1, 0x8060),
        Err(ScanIoError::Transport(_))
    ));
}

#[test]
fn each_hidpp_request_has_its_own_software_id_and_its_tries_share_it() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[9])]);
    hid.stay_silent_for(2);
    let mut io = guarded(&hid, &t);

    lookup(&mut io, col, 1, 0x8060).unwrap();

    let sent = hid.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0], sent[1]);
    assert_eq!(sent[0], sent[2]);
    assert_ne!(
        sent[2][3], sent[3][3],
        "the confirming lookup needs a new ID"
    );
    assert_eq!(scripted_form(&sent[2]), scripted_form(&sent[3]));
}

/// A root reply names no feature, so a late answer to one lookup looks like the answer to the
/// next. Here every answer comes one send late, and the first feature is absent, so no learned
/// index contradicts the mix-up. Believing it teaches 0x0005 the index of 0x8060, whose function
/// 2 sets the rate.
#[test]
fn late_replies_never_turn_a_read_into_a_setter() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    hid.reply_one_send_late();
    for (feature, index) in [(0x0001, 0), (0x8060, 9), (0x0005, 3)] {
        on_lookup(&hid, 1, feature, vec![hidpp(1, 0, 0x0B, &[index])]);
    }
    hid.on_output(&[0x11, 1, 3, 0x2B], vec![hidpp(1, 3, 0x2B, &[3])]);
    let mut io = guarded(&hid, &t);

    let found = [0x0001, 0x8060, 0x0005].map(|f| lookup(&mut io, col, 1, f).map(|p| p[0]));
    let device_type = io.hidpp_request(col, 1, 0x0005, 2, [0; 3]).map(|p| p[0]);

    let setter = |r: &Vec<u8>| r[2] == 9 && r[3] >> 4 == 2;
    assert!(!hid.sent().iter().any(setter), "sent {:02X?}", hid.sent());
    assert_eq!(found, [Ok(0), Ok(9), Ok(3)]);
    assert_eq!(device_type, Ok(3));
}

#[test]
fn late_reply_from_a_cancelled_scan_is_not_believed_by_the_next() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    hid.reply_one_send_late();
    on_lookup(&hid, 1, 0x0005, vec![hidpp(1, 0, 0x0B, &[3])]);
    on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[9])]);

    let cancel = CancelFlag::default();
    let mut cancelled = GuardedIo::new(&hid, &t, cancel.clone());
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        cancel.cancel();
    });
    assert_eq!(
        lookup(&mut cancelled, col, 1, 0x0005),
        Err(ScanIoError::Cancelled)
    );
    canceller.join().unwrap();
    assert_eq!(hid.sent().len(), 1);

    // The first send here brings the old answer, index 3. It is normally ignored. Tests running in
    // parallel share the ID counter, so the new scan can also get the old ID again: then the
    // confirming lookup must disagree.
    hid.on_output(&[0x11, 1, 9, 0x1B], vec![hidpp(1, 9, 0x1B, &[2])]);
    let mut io = guarded(&hid, &t);
    let found = lookup(&mut io, col, 1, 0x8060).map(|p| p[0]);
    let rate = io.hidpp_request(col, 1, 0x8060, 1, [0; 3]).map(|p| p[0]);
    match found {
        Ok(index) => assert_eq!((index, rate), (9, Ok(2))),
        Err(ScanIoError::Transport(_)) => assert_eq!(rate, Err(ScanIoError::NotAllowed)),
        other => panic!("unexpected {other:?}"),
    }
    assert!(hid.sent().iter().all(|r| r[2] != 3), "{:02X?}", hid.sent());
}

#[test]
fn disagreeing_confirmation_learns_nothing_and_ends_hidpp() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    for second in [4, 0, 0x80] {
        let hid = fake(&t);
        on_lookup(&hid, 1, 0x0001, vec![hidpp(1, 0, 0x0B, &[1])]);
        hid.on_output_in_turn(
            &[0x11, 1, 0x00, 0x0B, 0x80, 0x60],
            [9, second]
                .map(|index| vec![hidpp(1, 0, 0x0B, &[index])])
                .to_vec(),
        );
        let mut io = guarded(&hid, &t);
        lookup(&mut io, col, 1, 0x0001).unwrap();
        assert!(matches!(
            lookup(&mut io, col, 1, 0x8060),
            Err(ScanIoError::Transport(_))
        ));
        assert_hidpp_ended(&hid, &mut io, col, 1);
    }
}

#[test]
fn unanswered_confirmation_ends_hidpp_and_an_error_reply_only_learns_nothing() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let prefix = [0x11, 1, 0x00, 0x0B, 0x80, 0x60];
    let answer = vec![hidpp(1, 0, 0x0B, &[9])];

    let hid = fake(&t);
    hid.on_output_in_turn(&prefix, vec![answer.clone(), vec![]]);
    let mut io = guarded(&hid, &t);
    assert_eq!(lookup(&mut io, col, 1, 0x8060), Err(ScanIoError::NoReply));
    assert_eq!(hid.sent().len(), 4);
    assert_hidpp_ended(&hid, &mut io, col, 1);

    let hid = fake(&t);
    let error = vec![hidpp(1, 0xFF, 0x00, &[0x0B, 0x05])];
    hid.on_output_in_turn(&prefix, vec![answer.clone(), error, answer]);
    let mut io = guarded(&hid, &t);
    assert!(matches!(
        lookup(&mut io, col, 1, 0x8060),
        Err(ScanIoError::Transport(_))
    ));
    assert_eq!(
        io.hidpp_request(col, 1, 0x8060, 1, [0; 3]),
        Err(ScanIoError::NotAllowed)
    );
    assert_eq!(lookup(&mut io, col, 1, 0x8060).unwrap()[0], 9);
}

#[test]
fn later_lookup_with_another_index_ends_hidpp() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    for later in [0, 4, 0x80] {
        let hid = fake(&t);
        let mut io = guarded(&hid, &t);
        on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[9])]);
        // Asking again is fine while the answer stays the same.
        for _ in 0..2 {
            assert_eq!(lookup(&mut io, col, 1, 0x8060).unwrap()[0], 9);
        }
        hid.clear_output_replies();
        on_lookup(&hid, 1, 0x8060, vec![hidpp(1, 0, 0x0B, &[later])]);
        assert!(matches!(
            lookup(&mut io, col, 1, 0x8060),
            Err(ScanIoError::Transport(_))
        ));
        assert_hidpp_ended(&hid, &mut io, col, 1);
    }
}

#[test]
fn contradiction_ends_hidpp_even_if_the_confirmation_would_fail() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let at = |index| vec![hidpp(1, 0, 0x0B, &[index])];
    let error = vec![hidpp(1, 0xFF, 0x00, &[0x0B, 0x05])];
    // 0x0001 is at 1 and 0x8060 at 9. Then 0x8060 claims another index, or 0x0005 that one.
    for (feature, claimed) in [(0x8060, 4), (0x0005, 9)] {
        let hid = fake(&t);
        let mut io = guarded(&hid, &t);
        for (feature, index) in [(0x0001, 1), (0x8060, 9)] {
            on_lookup(&hid, 1, feature, at(index));
            lookup(&mut io, col, 1, feature).unwrap();
        }
        hid.clear_output_replies();
        let [hi, lo] = u16::to_be_bytes(feature);
        hid.on_output_in_turn(
            &[0x11, 1, 0x00, 0x0B, hi, lo],
            vec![at(claimed), error.clone()],
        );
        assert!(matches!(
            lookup(&mut io, col, 1, feature),
            Err(ScanIoError::Transport(_))
        ));
        assert_hidpp_ended(&hid, &mut io, col, 1);
    }
}

/// Other software can use the same software ID at the same moment, and its reply looks exactly
/// like ours.
#[test]
fn one_reply_to_other_software_cannot_teach_an_index() {
    let t = wire_target(0x046D, 0xC094);
    let col = &t.collections[1];
    let hid = fake(&t);
    let (theirs, ours) = (hidpp(1, 0, 0x0B, &[3]), hidpp(1, 0, 0x0B, &[9]));
    hid.on_output_in_turn(
        &[0x11, 1, 0x00, 0x0B, 0x80, 0x60],
        vec![vec![theirs], vec![ours]],
    );
    let mut io = guarded(&hid, &t);
    assert!(matches!(
        lookup(&mut io, col, 1, 0x8060),
        Err(ScanIoError::Transport(_))
    ));
    assert_hidpp_ended(&hid, &mut io, col, 1);
}

// ============================================================================
// Razer and Pulsar reads
// ============================================================================

use razerautopollingrate::hardware::devices::RAZER_DONGLES;
use razerautopollingrate::hardware::pulsar_protocol::calculate_checksum;
use razerautopollingrate::hardware::scan::{pulsar, razer, ProbeOutcome, ProbeResult, Protocol};

/// The report ID, transaction ID, three zero bytes, data size, command class and command ID.
const C0_REQUEST: [u8; 9] = [0x00, 0x00, 0x1F, 0x00, 0x00, 0x00, 0x01, 0x00, 0xC0];
const CLASSIC_REQUEST: [u8; 9] = [0x00, 0x00, 0x1F, 0x00, 0x00, 0x00, 0x02, 0x00, 0x8E];
const OK: u8 = 2;
const BUSY: u8 = 1;
const NOT_SUPPORTED: u8 = 5;

/// A Razer mouse whose collections each carry the 91-byte feature report.
fn razer_target(collections: usize) -> ScanTarget {
    razer_target_for(0x00AA, collections, 91)
}

/// A product ID the app does not support.
fn razer_target_for(product_id: u16, collections: usize, feature_len: u16) -> ScanTarget {
    let collections = (0..collections as u8)
        .map(|mi| {
            let mut c = collection(
                &mouse_path(0x1532, product_id, mi, "7&1"),
                Some(mi),
                None,
                1,
                2,
            );
            c.feature_len = feature_len;
            c.feature_ids = vec![0x00];
            c
        })
        .collect();
    target(0x1532, product_id, "R1", collections)
}

/// What the mouse returns for a feature read: the report ID, then the 90-byte report.
fn razer_reply(status: u8, class: u8, id: u8, value: u8) -> Vec<u8> {
    // The classic request has data size 2 and argument 1. The mouse echoes both.
    let (size, arg0) = if id == 0x8E { (2, 1) } else { (1, 0) };
    razer_reply_with(status, 0x1F, class, id, size, arg0, value)
}

fn razer_reply_with(
    status: u8,
    transaction: u8,
    class: u8,
    id: u8,
    size: u8,
    arg0: u8,
    value: u8,
) -> Vec<u8> {
    let mut report = get_razer_report(transaction, class, id, size, arg0, value).to_vec();
    report[0] = status;
    report[88] = report[2..88].iter().fold(0, |crc, byte| crc ^ byte);
    [&[0x00], report.as_slice()].concat()
}

fn run_razer(t: &ScanTarget, hid: &ScriptedHid) -> Vec<ProbeResult> {
    razer::probe(&mut guarded(hid, t), t).unwrap()
}

/// The command ID of each feature report sent.
fn sent_commands(hid: &ScriptedHid) -> Vec<u8> {
    hid.sent().iter().map(|request| request[8]).collect()
}

fn outcomes(results: &[ProbeResult]) -> Vec<ProbeOutcome> {
    results.iter().map(|r| r.outcome.clone()).collect()
}

#[test]
fn razer_current_command_reads_each_rate() {
    let rates = [
        (0x01, 8000),
        (0x02, 4000),
        (0x04, 2000),
        (0x08, 1000),
        (0x10, 500),
        (0x20, 250),
        (0x40, 125),
    ];
    std::thread::scope(|scope| {
        for (byte, hz) in rates {
            scope.spawn(move || {
                let t = razer_target(1);
                let hid = fake(&t);
                let reply = razer_reply(OK, 0x00, 0xC0, byte);
                hid.on_feature(&C0_REQUEST, &reply);

                let results = run_razer(&t, &hid);

                assert_eq!(results.len(), 1, "byte {byte:#04X}");
                let result = &results[0];
                assert_eq!(result.outcome, ProbeOutcome::Rate { hz });
                assert_eq!(result.protocol, Protocol::RazerHyperPolling);
                assert_eq!((result.interface, result.collection), (Some(0), None));
                assert_eq!(result.replies, vec![reply]);
                // The product ID is not one the app supports.
                assert!(!result.tested_on_hardware && result.app_has_code);
                assert!(result.hidpp.is_none());
                // The classic command is only for mice that gave no rate.
                assert_eq!(sent_commands(&hid), vec![0xC0]);
            });
        }
    });
}

#[test]
fn razer_classic_command_reads_milliseconds() {
    let cases = [
        (8, ProbeOutcome::Rate { hz: 125 }),
        (4, ProbeOutcome::Rate { hz: 250 }),
        (2, ProbeOutcome::Rate { hz: 500 }),
        (1, ProbeOutcome::Rate { hz: 1000 }),
        (3, ProbeOutcome::Unexpected),
        (0, ProbeOutcome::Unexpected),
    ];
    std::thread::scope(|scope| {
        for (ms, expected) in cases {
            scope.spawn(move || {
                let t = razer_target(1);
                let hid = fake(&t);
                hid.on_feature(&C0_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0xC0, 0));
                hid.on_feature(&CLASSIC_REQUEST, &razer_reply(OK, 0x00, 0x8E, ms));

                let results = run_razer(&t, &hid);

                assert_eq!(results.len(), 2, "{ms} ms");
                assert_eq!(results[0].outcome, ProbeOutcome::NotSupported);
                assert_eq!(results[1].outcome, expected, "{ms} ms");
                assert_eq!(results[1].protocol, Protocol::RazerClassic);
                assert!(!results[1].app_has_code && !results[1].tested_on_hardware);
            });
        }
    });
}

#[test]
fn razer_unknown_rate_byte_is_unexpected_never_a_rate() {
    for byte in [0x00, 0x03, 0x80, 0xFF] {
        let t = razer_target(1);
        let hid = fake(&t);
        hid.on_feature(&C0_REQUEST, &razer_reply(OK, 0x00, 0xC0, byte));
        hid.on_feature(&CLASSIC_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0x8E, 0));

        let results = run_razer(&t, &hid);

        assert_eq!(
            outcomes(&results),
            vec![ProbeOutcome::Unexpected, ProbeOutcome::NotSupported],
            "byte {byte:#04X}"
        );
    }
}

/// Razer's own software can answer another command at the same moment, and its report echoes that
/// command. It must never be read as a rate.
#[test]
fn razer_reply_for_another_command_is_not_accepted() {
    let t = razer_target(1);
    let hid = fake(&t);
    // Rate bytes that would be valid for our own command.
    let theirs_c0 = razer_reply(OK, 0x00, 0x84, 0x08);
    let theirs_classic = razer_reply(OK, 0x00, 0x84, 0x01);
    hid.on_feature(&C0_REQUEST, &theirs_c0);
    hid.on_feature(&CLASSIC_REQUEST, &theirs_classic);

    let results = run_razer(&t, &hid);

    assert_eq!(
        outcomes(&results),
        vec![ProbeOutcome::Unexpected, ProbeOutcome::Unexpected]
    );
    assert_eq!(results[0].replies, vec![theirs_c0]);
    assert_eq!(results[1].replies, vec![theirs_classic]);
    // Three sends per command, and no more.
    assert_eq!(
        sent_commands(&hid),
        vec![0xC0, 0xC0, 0xC0, 0x8E, 0x8E, 0x8E]
    );

    // The same command ID in another command class is another command too.
    let t = razer_target(1);
    let hid = fake(&t);
    hid.on_feature(&C0_REQUEST, &razer_reply(OK, 0x04, 0xC0, 0x08));
    hid.on_feature(&CLASSIC_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0x8E, 0));
    assert_eq!(run_razer(&t, &hid)[0].outcome, ProbeOutcome::Unexpected);
}

#[test]
fn razer_other_software_answering_once_does_not_stop_a_later_answer() {
    let t = razer_target(1);
    let hid = fake(&t);
    hid.on_feature_in_turn(
        &C0_REQUEST,
        vec![
            razer_reply(OK, 0x00, 0x84, 0x01),
            razer_reply(OK, 0x00, 0xC0, 0x10),
        ],
    );

    let results = run_razer(&t, &hid);

    assert_eq!(outcomes(&results), vec![ProbeOutcome::Rate { hz: 500 }]);
    assert_eq!(results[0].replies.len(), 2);
    assert_eq!(sent_commands(&hid), vec![0xC0, 0xC0]);
}

#[test]
fn razer_bad_checksum_and_not_supported_are_distinguished() {
    let t = razer_target(1);
    let hid = fake(&t);
    let mut corrupt = razer_reply(OK, 0x00, 0xC0, 0x08);
    corrupt[89] ^= 0xFF;
    hid.on_feature(&C0_REQUEST, &corrupt);
    hid.on_feature(&CLASSIC_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0x8E, 0));

    let results = run_razer(&t, &hid);

    assert_eq!(
        outcomes(&results),
        vec![ProbeOutcome::Unexpected, ProbeOutcome::NotSupported]
    );
    assert_eq!(results[0].replies, vec![corrupt]);
    // A refusal is final. A reply that fails its checks is sent for again.
    assert_eq!(sent_commands(&hid), vec![0xC0, 0xC0, 0xC0, 0x8E]);
}

#[test]
fn razer_reply_of_the_wrong_shape_is_unexpected() {
    let valid = razer_reply(OK, 0x00, 0xC0, 0x08);
    let mut other_report_id = valid.clone();
    other_report_id[0] = 0x05;
    for reply in [
        valid[..90].to_vec(),
        other_report_id,
        razer_reply(7, 0x00, 0xC0, 8),
    ] {
        let t = razer_target(1);
        let hid = fake(&t);
        hid.on_feature(&C0_REQUEST, &reply);
        hid.on_feature(&CLASSIC_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0x8E, 0));
        assert_eq!(run_razer(&t, &hid)[0].outcome, ProbeOutcome::Unexpected);
    }
}

#[test]
fn razer_busy_status_is_read_again() {
    let t = razer_target(1);
    let hid = fake(&t);
    let (busy, ready) = (
        razer_reply(BUSY, 0x00, 0xC0, 0),
        razer_reply(OK, 0x00, 0xC0, 0x08),
    );
    hid.on_feature_in_turn(&C0_REQUEST, vec![busy.clone(), busy.clone(), ready.clone()]);

    let results = run_razer(&t, &hid);

    assert_eq!(outcomes(&results), vec![ProbeOutcome::Rate { hz: 1000 }]);
    assert_eq!(results[0].replies, vec![busy, ready]);
    // Read again, not sent again.
    assert_eq!(sent_commands(&hid), vec![0xC0]);
}

#[test]
fn razer_mouse_that_stays_busy_is_read_a_bounded_number_of_times() {
    let t = razer_target(1);
    let hid = fake(&t);
    hid.on_feature(&C0_REQUEST, &razer_reply(BUSY, 0x00, 0xC0, 0));
    hid.on_feature(&CLASSIC_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0x8E, 0));
    let started = Instant::now();

    let results = run_razer(&t, &hid);

    assert!(matches!(results[0].outcome, ProbeOutcome::Answered { .. }));
    assert_eq!(results[1].outcome, ProbeOutcome::NotSupported);
    assert_eq!(sent_commands(&hid), vec![0xC0, 0x8E]);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn razer_tries_the_current_command_everywhere_before_the_classic_one() {
    let t = razer_target(2);
    let hid = fake(&t);
    hid.on_feature(&C0_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0xC0, 0));
    hid.on_feature_in_turn(
        &CLASSIC_REQUEST,
        vec![
            razer_reply(NOT_SUPPORTED, 0x00, 0x8E, 0),
            razer_reply(OK, 0x00, 0x8E, 2),
        ],
    );

    let results = run_razer(&t, &hid);

    assert_eq!(
        outcomes(&results),
        vec![
            ProbeOutcome::NotSupported,
            ProbeOutcome::NotSupported,
            ProbeOutcome::NotSupported,
            ProbeOutcome::Rate { hz: 500 },
        ]
    );
    assert_eq!(
        results.iter().map(|r| r.interface).collect::<Vec<_>>(),
        vec![Some(0), Some(1), Some(0), Some(1)]
    );
    assert_eq!(sent_commands(&hid), vec![0xC0, 0xC0, 0x8E, 0x8E]);
}

#[test]
fn razer_stops_at_the_first_collection_with_a_rate() {
    let t = razer_target(2);
    let hid = fake(&t);
    hid.on_feature(&C0_REQUEST, &razer_reply(OK, 0x00, 0xC0, 0x20));

    let results = run_razer(&t, &hid);

    assert_eq!(outcomes(&results), vec![ProbeOutcome::Rate { hz: 250 }]);
    assert_eq!(sent_commands(&hid), vec![0xC0]);
}

#[test]
fn razer_skips_collections_that_cannot_carry_the_report() {
    let mut t = razer_target(2);
    t.collections[0].feature_len = 90;
    t.collections[1].read_error = Some(5);
    let hid = fake(&t);

    assert!(run_razer(&t, &hid).is_empty());
    assert_untouched(&hid);
}

#[test]
fn razer_cancel_and_unplug_end_the_scan_but_other_errors_do_not() {
    let t = razer_target(1);

    let hid = fake(&t);
    let cancel = CancelFlag::default();
    cancel.cancel();
    let result = razer::probe(&mut GuardedIo::new(&hid, &t, cancel), &t);
    assert_eq!(result, Err(ScanIoError::Cancelled));
    assert_untouched(&hid);

    let hid = fake(&t);
    hid.fail_with(1167);
    assert_eq!(
        razer::probe(&mut guarded(&hid, &t), &t),
        Err(ScanIoError::Unplugged)
    );

    let hid = fake(&t);
    hid.fail_with(5);
    let results = run_razer(&t, &hid);
    assert_eq!(results.len(), 2);
    assert!(results
        .iter()
        .all(|r| matches!(r.outcome, ProbeOutcome::Failed { .. })));
}

#[test]
fn razer_read_failure_is_reported_as_failed_not_a_rate() {
    // The fake has no scripted reply, so the read fails.
    let t = razer_target(1);
    let hid = fake(&t);

    let results = run_razer(&t, &hid);

    assert!(results
        .iter()
        .all(|r| matches!(r.outcome, ProbeOutcome::Failed { .. })));
    assert_eq!(sent_commands(&hid), vec![0xC0, 0x8E]);
}

const PULSAR_PID: u16 = 0x9999;

/// A Pulsar mouse whose vendor collection carries 17-byte reports with ID 8.
fn pulsar_target(product_id: u16) -> ScanTarget {
    let mut vendor = vendor_collection(0x3710, product_id, 1);
    vendor.input_len = 17;
    vendor.output_len = 17;
    vendor.input_ids = vec![0x08];
    vendor.output_ids = vec![0x08];
    let mouse = collection(
        &mouse_path(0x3710, product_id, 0, "7&1"),
        Some(0),
        None,
        1,
        2,
    );
    target(0x3710, product_id, "P1", vec![mouse, vendor])
}

fn pulsar_reply(command: u8, address: u16, data: &[u8]) -> Vec<u8> {
    let mut report = [0u8; 17];
    report[0] = 0x08;
    report[1] = command;
    report[3..5].copy_from_slice(&address.to_be_bytes());
    report[5] = data.len() as u8;
    report[6..6 + data.len()].copy_from_slice(data);
    report[16] = calculate_checksum(&report);
    report.to_vec()
}

const PROFILE_REQUEST: [u8; 2] = [0x08, 0x0E];
const MEMORY_REQUEST: [u8; 2] = [0x08, 0x08];

fn script_pulsar(hid: &ScriptedHid, rate_pair: [u8; 2]) -> (Vec<u8>, Vec<u8>) {
    let profile = pulsar_reply(0x0E, 0, &[0]);
    let memory = pulsar_reply(0x08, 0, &rate_pair);
    hid.on_output(&PROFILE_REQUEST, vec![profile.clone()]);
    hid.on_output(&MEMORY_REQUEST, vec![memory.clone()]);
    (profile, memory)
}

fn run_pulsar(t: &ScanTarget, hid: &ScriptedHid) -> Vec<ProbeResult> {
    pulsar::probe(&mut guarded(hid, t), t).unwrap()
}

#[test]
fn pulsar_unknown_product_reads_rate_without_writing() {
    let t = pulsar_target(PULSAR_PID);
    let hid = fake(&t);
    let (profile, memory) = script_pulsar(&hid, [0x02, 0x53]);

    let results = run_pulsar(&t, &hid);

    assert_eq!(results.len(), 1);
    let result = &results[0];
    assert_eq!(result.outcome, ProbeOutcome::Rate { hz: 500 });
    assert_eq!(result.protocol, Protocol::PulsarNordic);
    assert_eq!(result.interface, Some(1));
    assert_eq!(result.replies, vec![profile, memory]);
    assert!(!result.tested_on_hardware && !result.app_has_code);
    assert!(result.hidpp.is_none());
    // Exactly the two reads, and never the write command.
    let commands: Vec<u8> = hid.sent().iter().map(|packet| packet[1]).collect();
    assert_eq!(commands, vec![0x0E, 0x08]);
    assert!(hid.sent().iter().all(|packet| packet[1] != 0x07));
}

#[test]
fn pulsar_known_product_is_marked_as_tested_on_hardware() {
    let t = pulsar_target(0x5406);
    let hid = fake(&t);
    script_pulsar(&hid, [0x01, 0x54]);

    let results = run_pulsar(&t, &hid);

    assert_eq!(outcomes(&results), vec![ProbeOutcome::Rate { hz: 1000 }]);
    assert!(results[0].tested_on_hardware);
    // The app's own transport is kept for mice it already drives.
    assert_eq!(hid.sent_by_send_output_report().len(), 2);
}

#[test]
fn pulsar_bad_complement_is_unexpected() {
    for pair in [[0x02, 0x00], [0x02, 0x02], [0x03, 0x52], [0x00, 0x55]] {
        let t = pulsar_target(PULSAR_PID);
        let hid = fake(&t);
        let (_, memory) = script_pulsar(&hid, pair);

        let results = run_pulsar(&t, &hid);

        assert_eq!(
            outcomes(&results),
            vec![ProbeOutcome::Unexpected],
            "{pair:02X?}"
        );
        assert_eq!(results[0].replies[1], memory);
    }
}

/// Pulsar's own software asks the mouse other things, and its replies look like ours.
#[test]
fn pulsar_replies_to_other_commands_are_never_mistaken_for_ours() {
    let t = pulsar_target(PULSAR_PID);
    let hid = fake(&t);
    let battery = pulsar_reply(0x04, 0, &[80, 0]);
    let turbo = pulsar_reply(0x08, 0x00B5, &[0x01, 0x54]);
    let rate = pulsar_reply(0x08, 0, &[0x04, 0x51]);
    let profile = pulsar_reply(0x0E, 0, &[0]);
    hid.on_output(&PROFILE_REQUEST, vec![battery.clone(), profile.clone()]);
    hid.on_output(&MEMORY_REQUEST, vec![turbo.clone(), rate.clone()]);

    let results = run_pulsar(&t, &hid);

    assert_eq!(outcomes(&results), vec![ProbeOutcome::Rate { hz: 250 }]);
    assert_eq!(results[0].replies, vec![battery, profile, turbo, rate]);

    // Only other traffic: nothing answers, so there is no rate at all.
    let t = pulsar_target(PULSAR_PID);
    let hid = fake(&t);
    hid.on_output(&PROFILE_REQUEST, vec![pulsar_reply(0x04, 0, &[80, 0])]);
    let results = run_pulsar(&t, &hid);
    assert_eq!(outcomes(&results), vec![ProbeOutcome::NoReply]);
    assert_eq!(hid.sent().len(), 3);
}

#[test]
fn pulsar_uses_only_collections_that_carry_its_reports() {
    let mut t = pulsar_target(PULSAR_PID);
    t.collections[1].output_ids = vec![0x01];
    let hid = fake(&t);
    assert!(run_pulsar(&t, &hid).is_empty());

    let mut t = pulsar_target(PULSAR_PID);
    t.collections[1].input_len = 64;
    assert!(run_pulsar(&t, &hid).is_empty());

    let mut t = pulsar_target(PULSAR_PID);
    t.collections[1].read_error = Some(5);
    assert!(run_pulsar(&t, &hid).is_empty());
    assert_untouched(&hid);
}

#[test]
fn pulsar_cancel_and_unplug_end_the_scan() {
    let t = pulsar_target(PULSAR_PID);

    let hid = fake(&t);
    let cancel = CancelFlag::default();
    cancel.cancel();
    assert_eq!(
        pulsar::probe(&mut GuardedIo::new(&hid, &t, cancel), &t),
        Err(ScanIoError::Cancelled)
    );

    let hid = fake(&t);
    hid.fail_with(1167);
    assert_eq!(
        pulsar::probe(&mut guarded(&hid, &t), &t),
        Err(ScanIoError::Unplugged)
    );
}

#[test]
fn razer_is_tested_on_hardware_only_for_hyperpolling_on_supported_products() {
    let known = RAZER_DONGLES[0].product_id;
    for (product_id, current, classic) in [(known, true, false), (0x00AA, false, false)] {
        let t = razer_target_for(product_id, 1, 91);
        let hid = fake(&t);
        hid.on_feature(&C0_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0xC0, 0));
        hid.on_feature(&CLASSIC_REQUEST, &razer_reply(OK, 0x00, 0x8E, 8));

        let results = run_razer(&t, &hid);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].tested_on_hardware, current, "{product_id:#06X}");
        assert_eq!(results[1].tested_on_hardware, classic, "{product_id:#06X}");
    }
}

/// Whole replies written out byte by byte, so the tests do not depend on how the app builds
/// requests.
#[test]
fn razer_reads_replies_written_out_as_literal_bytes() {
    let tail = |checksum: u8| {
        let mut zeros = vec![0u8; 78];
        zeros.extend([checksum, 0x00]);
        zeros
    };
    // Report ID, then status, transaction ID, three zeros, data size, class, command, argument,
    // value. The checksum is the XOR of bytes 2..=87 of the report.
    let current = [
        &[0x00, 0x02, 0x1F, 0, 0, 0, 0x01, 0x00, 0xC0, 0x00, 0x08][..],
        &tail(0xC9),
    ]
    .concat();
    let classic = [
        &[0x00, 0x02, 0x1F, 0, 0, 0, 0x02, 0x00, 0x8E, 0x01, 0x04][..],
        &tail(0x89),
    ]
    .concat();
    assert_eq!((current.len(), classic.len()), (91, 91));
    let t = razer_target(1);

    let hid = fake(&t);
    hid.on_feature(&C0_REQUEST, &current);
    assert_eq!(
        outcomes(&run_razer(&t, &hid)),
        vec![ProbeOutcome::Rate { hz: 1000 }]
    );

    let hid = fake(&t);
    hid.on_feature(&C0_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0xC0, 0));
    hid.on_feature(&CLASSIC_REQUEST, &classic);
    assert_eq!(
        outcomes(&run_razer(&t, &hid)),
        vec![ProbeOutcome::NotSupported, ProbeOutcome::Rate { hz: 250 }]
    );
}

#[test]
fn razer_reply_with_a_foreign_transaction_id_or_argument_is_never_a_rate() {
    let t = razer_target(1);
    let cases = [
        // Another transaction ID, same command and argument.
        razer_reply_with(OK, 0x3F, 0x00, 0xC0, 1, 0, 0x08),
        // Another first argument.
        razer_reply_with(OK, 0x1F, 0x00, 0xC0, 1, 1, 0x08),
    ];
    for reply in cases {
        let hid = fake(&t);
        hid.on_feature(&C0_REQUEST, &reply);
        hid.on_feature(&CLASSIC_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0x8E, 0));

        let results = run_razer(&t, &hid);

        let ProbeOutcome::Answered { note } = &results[0].outcome else {
            panic!("{:?}", results[0].outcome);
        };
        assert!(note.contains("transaction ID or argument"), "{note}");
        // The decoded rate is not stated as fact.
        assert!(!note.contains("1000") && !note.contains("Hz"), "{note}");
        assert_eq!(results[0].replies, vec![reply]);
        // Sent again, within the three sends.
        assert_eq!(sent_commands(&hid), vec![0xC0, 0xC0, 0xC0, 0x8E]);
    }

    // The classic command echoes its own argument, 1.
    let hid = fake(&t);
    hid.on_feature(&C0_REQUEST, &razer_reply(NOT_SUPPORTED, 0x00, 0xC0, 0));
    hid.on_feature(
        &CLASSIC_REQUEST,
        &razer_reply_with(OK, 0x1F, 0x00, 0x8E, 2, 0, 8),
    );
    assert!(matches!(
        run_razer(&t, &hid)[1].outcome,
        ProbeOutcome::Answered { .. }
    ));
}

#[test]
fn razer_foreign_reply_followed_by_the_correct_one_gives_the_rate() {
    let t = razer_target(1);
    let hid = fake(&t);
    let theirs = razer_reply_with(OK, 0x3F, 0x00, 0xC0, 1, 0, 0x01);
    let ours = razer_reply(OK, 0x00, 0xC0, 0x08);
    hid.on_feature_in_turn(&C0_REQUEST, vec![theirs.clone(), ours.clone()]);

    let results = run_razer(&t, &hid);

    assert_eq!(outcomes(&results), vec![ProbeOutcome::Rate { hz: 1000 }]);
    assert_eq!(results[0].replies, vec![theirs, ours]);
    assert_eq!(sent_commands(&hid), vec![0xC0, 0xC0]);
}

#[test]
fn razer_uses_the_whole_report_length_the_collection_declares() {
    let t = razer_target_for(0x00AA, 1, 100);
    let hid = fake(&t);
    let mut reply = razer_reply(OK, 0x00, 0xC0, 0x10);
    reply.resize(100, 0);
    hid.on_feature(&C0_REQUEST, &reply);

    let results = run_razer(&t, &hid);

    assert_eq!(outcomes(&results), vec![ProbeOutcome::Rate { hz: 500 }]);
    let sent = hid.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].len(), 100);
    assert_eq!(&sent[0][..9], &C0_REQUEST);
    // Padding past the 91 bytes the command fills.
    assert!(sent[0][91..].iter().all(|&b| b == 0));
    assert_eq!(hid.feature_read_lengths(), vec![100]);
}

#[test]
fn pulsar_corrupt_replies_to_our_commands_are_unexpected_not_silence() {
    // A bad checksum, in the profile reply and then in the memory reply.
    let mut bad_profile = pulsar_reply(0x0E, 0, &[0]);
    bad_profile[16] ^= 0xFF;
    let t = pulsar_target(PULSAR_PID);
    let hid = fake(&t);
    hid.on_output(&PROFILE_REQUEST, vec![bad_profile.clone()]);
    let results = run_pulsar(&t, &hid);
    assert_eq!(outcomes(&results), vec![ProbeOutcome::Unexpected]);
    assert_eq!(results[0].replies, vec![bad_profile]);

    let mut bad_memory = pulsar_reply(0x08, 0, &[0x02, 0x53]);
    bad_memory[16] ^= 0xFF;
    let t = pulsar_target(PULSAR_PID);
    let hid = fake(&t);
    hid.on_output(&PROFILE_REQUEST, vec![pulsar_reply(0x0E, 0, &[0])]);
    hid.on_output(&MEMORY_REQUEST, vec![bad_memory]);
    assert_eq!(
        outcomes(&run_pulsar(&t, &hid)),
        vec![ProbeOutcome::Unexpected]
    );
}

#[test]
fn pulsar_another_programs_read_of_another_address_is_still_silence() {
    let t = pulsar_target(PULSAR_PID);
    let hid = fake(&t);
    hid.on_output(&PROFILE_REQUEST, vec![pulsar_reply(0x0E, 0, &[0])]);
    hid.on_output(
        &MEMORY_REQUEST,
        vec![pulsar_reply(0x08, 0x00B5, &[0x01, 0x54])],
    );

    let results = run_pulsar(&t, &hid);

    assert_eq!(outcomes(&results), vec![ProbeOutcome::NoReply]);
    assert_eq!(results[0].replies.len(), 2);
}
