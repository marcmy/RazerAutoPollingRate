mod common;

use common::scripted_hid::ScriptedHid;
use razerautopollingrate::hardware::scan::layout::{list_scan_targets, same_device_path};
use razerautopollingrate::hardware::scan::{ScanCollection, ScanConnection, ScanTarget};
use razerautopollingrate::hardware::win_hid::{HidError, HidPlatform};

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
