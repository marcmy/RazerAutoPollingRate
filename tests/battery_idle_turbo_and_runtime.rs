use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use razerautopollingrate::app::controller::{
    can_use_verified_wireless_fast_path, compute_verified_wireless_wait,
    wireless_timeout_should_check, InactiveScreenChecks, VerifiedWirelessFastPathInput,
    VerifiedWirelessState, WirelessWaitInput, INACTIVE_SCREEN_MAX_CHECK_ATTEMPTS,
};

use razerautopollingrate::app::state::{
    DetectedDeviceIdentity, PollingFailure, PollingFailureKind, RuntimeStatus,
};
use razerautopollingrate::config::app_config::DetectionMode;
use razerautopollingrate::config::rules::parse_process_config;
use razerautopollingrate::hardware::activity::MouseActivityTracker;
use razerautopollingrate::hardware::devices::{
    classify_known_mouse, ConnectionKind, MouseBackendKind, MouseIdentity, CRAZYLIGHT_VENDOR_ID,
    CRAZYLIGHT_WIRED_1K_PID, CRAZYLIGHT_WIRED_8K_PID, CRAZYLIGHT_WIRELESS_PID, RAZER_DONGLES,
    RAZER_VENDOR_ID,
};
use razerautopollingrate::hardware::discovery::DiscoverySummary;
use razerautopollingrate::hardware::idle::{
    IdleCheckInput, MouseIdlePolicy, MOUSE_IDLE_MS, SHORT_IDLE_REVERIFY_MS,
};
use razerautopollingrate::hardware::presentation::{
    MouseStatusNormalizer, NO_SUPPORTED_MOUSE_FOUND,
};
use razerautopollingrate::hardware::pulsar_battery::{
    battery_percent_from_voltage, PersistedBatteryEntry, PulsarBatteryEstimator,
};
use razerautopollingrate::hardware::pulsar_protocol::BatteryReply;
use razerautopollingrate::hardware::raw_input::{
    parse_vid_pid_from_device_path, RawMouseEvent, RawMouseFilter,
};
use razerautopollingrate::hardware::runtime::{
    retry_immediately, select_preferred_mouse_backend, BackendCapabilities, BackendError,
    CheckGuard, DeviceRuntimeInfo, GuardRunResult, MouseBackend,
};
use razerautopollingrate::hardware::telemetry::{
    format_mouse_telemetry, MouseTelemetryReader, BATTERY_REFRESH_MS,
    WIRELESS_BACKGROUND_BATTERY_REFRESH_MS,
};
use razerautopollingrate::hardware::turbo::{apply_turbo_mode, supports_turbo_mode};
use razerautopollingrate::hardware::win_usb_enum::UsbDeviceSummary;
use razerautopollingrate::platform::single_instance::acquire_single_instance_with;
use razerautopollingrate::process::matching::{
    select_configured_polling_rate, MatchOptions, PollingSelection, ProcessInfo, SelectionSource,
};

// ============================================================================
// pulsarBattery.test.js (6 tests)
// ============================================================================

#[test]
fn battery_calibration_interpolates_and_handles_boundaries() {
    assert_eq!(battery_percent_from_voltage(Some(4016)), Some(79));
    assert_eq!(battery_percent_from_voltage(Some(4020)), Some(80));
    assert_eq!(battery_percent_from_voltage(Some(4036)), Some(84));
    assert_eq!(battery_percent_from_voltage(Some(4110)), Some(100));
    assert_eq!(battery_percent_from_voltage(Some(3050)), Some(0));
    assert_eq!(battery_percent_from_voltage(Some(0)), None);
    assert_eq!(battery_percent_from_voltage(Some(65535)), None);
    assert_eq!(battery_percent_from_voltage(None), None);

    let mut est = PulsarBatteryEstimator::new(None, |_| {});
    let pct = est.estimate(
        &BatteryReply {
            battery_percent: 75,
            charging: false,
            voltage_mv: Some(4016),
            battery_id: Some("1bcbc4".into()),
        },
        "fallback",
        0,
    );
    assert_eq!(pct, Some(79));
}

#[test]
fn charging_cable_transitions_cannot_jump_battery_and_persist_without_leaking() {
    let saved = Arc::new(Mutex::new(HashMap::<String, PersistedBatteryEntry>::new()));
    let saved_cb = Arc::clone(&saved);
    let mut est = PulsarBatteryEstimator::new(None, move |map| {
        *saved_cb.lock().unwrap() = map.clone();
    });

    // t=0 dongle 4016 mV -> 79%
    assert_eq!(
        est.estimate(
            &BatteryReply {
                battery_percent: 75,
                charging: false,
                voltage_mv: Some(4016),
                battery_id: Some("1bcbc4".into()),
            },
            "fb",
            0
        ),
        Some(79)
    );
    // t=3000 cable plugged in (95% / 4172 mV) -> holds 79%
    assert_eq!(
        est.estimate(
            &BatteryReply {
                battery_percent: 95,
                charging: true,
                voltage_mv: Some(4172),
                battery_id: Some("1bcbc4".into()),
            },
            "fb",
            3000
        ),
        Some(79)
    );
    // t=63000 (+60s charging: 79 + 1.68 = 80.68 -> 81)
    assert_eq!(
        est.estimate(
            &BatteryReply {
                battery_percent: 95,
                charging: true,
                voltage_mv: Some(4172),
                battery_id: Some("1bcbc4".into()),
            },
            "fb",
            63_000
        ),
        Some(81)
    );
    // t=64000 unplugged -> holds 81
    assert_eq!(
        est.estimate(
            &BatteryReply {
                battery_percent: 75,
                charging: false,
                voltage_mv: Some(4016),
                battery_id: Some("1bcbc4".into()),
            },
            "fb",
            64_000
        ),
        Some(81)
    );
    // t=124000 (+60s unplugged: 80.68 - 0.84 = 79.84 -> 80)
    assert_eq!(
        est.estimate(
            &BatteryReply {
                battery_percent: 75,
                charging: false,
                voltage_mv: Some(4016),
                battery_id: Some("1bcbc4".into()),
            },
            "fb",
            124_000
        ),
        Some(80)
    );

    // Restart with saved history: same mouse on cable retains baseline, different mouse gets None
    let persisted_json: HashMap<String, serde_json::Value> = saved
        .lock()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap()))
        .collect();
    let mut est2 = PulsarBatteryEstimator::new(Some(persisted_json), |_| {});
    assert_eq!(
        est2.estimate(
            &BatteryReply {
                battery_percent: 95,
                charging: true,
                voltage_mv: Some(4172),
                battery_id: Some("1bcbc4".into()),
            },
            "fb",
            129_000
        ),
        Some(80)
    );
    assert_eq!(
        est2.estimate(
            &BatteryReply {
                battery_percent: 95,
                charging: true,
                voltage_mv: Some(4172),
                battery_id: Some("abcdef".into()),
            },
            "fb",
            129_000
        ),
        None
    );
}

#[test]
fn cold_charging_requires_8_full_reports_stale_history_and_closed_app_recharge() {
    let mut est = PulsarBatteryEstimator::new(None, |_| {});
    // Cold start charging 95% -> None
    assert_eq!(
        est.estimate(
            &BatteryReply {
                battery_percent: 95,
                charging: true,
                voltage_mv: Some(4180),
                battery_id: Some("112233".into()),
            },
            "fb",
            0
        ),
        None
    );
    // 7 consecutive 100% reports -> still None
    for i in 1..=7 {
        assert_eq!(
            est.estimate(
                &BatteryReply {
                    battery_percent: 100,
                    charging: true,
                    voltage_mv: Some(4200),
                    battery_id: Some("112233".into()),
                },
                "fb",
                i * 1000
            ),
            None
        );
    }
    // 8th consecutive 100% report -> 100%
    assert_eq!(
        est.estimate(
            &BatteryReply {
                battery_percent: 100,
                charging: true,
                voltage_mv: Some(4200),
                battery_id: Some("112233".into()),
            },
            "fb",
            8000
        ),
        Some(100)
    );
    // Real 0% unplugged -> immediate 0%
    assert_eq!(
        est.estimate(
            &BatteryReply {
                battery_percent: 0,
                charging: false,
                voltage_mv: None,
                battery_id: Some("112233".into()),
            },
            "fb",
            9000
        ),
        Some(0)
    );

    // Closed-app recharge recovery (unplugged rises smoothly via RISE_PER_MS)
    let mut est_rec = PulsarBatteryEstimator::new(None, |_| {});
    assert_eq!(
        est_rec.estimate(
            &BatteryReply {
                battery_percent: 75,
                charging: false,
                voltage_mv: Some(4016),
                battery_id: Some("aabbcc".into()),
            },
            "fb",
            0
        ),
        Some(79)
    );
    assert_eq!(
        est_rec.estimate(
            &BatteryReply {
                battery_percent: 100,
                charging: false,
                voltage_mv: Some(4200),
                battery_id: Some("aabbcc".into()),
            },
            "fb",
            60_000
        ),
        Some(81)
    );
    assert_eq!(
        est_rec.estimate(
            &BatteryReply {
                battery_percent: 100,
                charging: false,
                voltage_mv: Some(4200),
                battery_id: Some("aabbcc".into()),
            },
            "fb",
            120_000
        ),
        Some(82)
    );
}

// ============================================================================
// mouseIdle.test.js (7 tests)
// ============================================================================

#[test]
fn idle_policy_pauses_verified_wireless_crazylight_skips_when_active_and_resumes_on_changes() {
    let cl = MouseIdentity {
        backend: MouseBackendKind::Pulsar,
        vendor_id: CRAZYLIGHT_VENDOR_ID,
        product_id: CRAZYLIGHT_WIRELESS_PID,
        serial_number: Some("S1".into()),
    };
    let mut policy = MouseIdlePolicy::new(1000);

    let d0 = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 1000,
        monitor_ready: true,
        target_rate: 500,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: 1000,
    });
    assert!(!d0.pause && !d0.skip_verification);
    policy.mark_verified(d0.signature);

    // Active continuous input -> skip_verification = true, pause = false
    let active = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 5500,
        monitor_ready: true,
        target_rate: 500,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: 6000,
    });
    assert!(!active.pause && active.skip_verification);

    // 10 seconds without input -> enters idle!
    let enter = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 5500,
        monitor_ready: true,
        target_rate: 500,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: 5500 + MOUSE_IDLE_MS,
    });
    assert!(enter.pause && enter.entered_idle && !enter.skip_verification);

    // Hours later -> stays paused, entered_idle = false
    let hours = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 5500,
        monitor_ready: true,
        target_rate: 500,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: 7_200_000,
    });
    assert!(hours.pause && !hours.entered_idle);

    // Real input wakes up -> resumed = true, skip_verification = false (must verify once!)
    let wake = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 7_200_000,
        monitor_ready: true,
        target_rate: 500,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: 7_200_000,
    });
    assert!(!wake.pause && wake.resumed && !wake.skip_verification);

    // Razer and wired CrazyLight NEVER pause
    let razer = MouseIdentity {
        backend: MouseBackendKind::Razer,
        vendor_id: RAZER_VENDOR_ID,
        product_id: 0x00E5,
        serial_number: None,
    };
    let wired = MouseIdentity {
        backend: MouseBackendKind::Pulsar,
        vendor_id: CRAZYLIGHT_VENDOR_ID,
        product_id: CRAZYLIGHT_WIRED_8K_PID,
        serial_number: None,
    };
    for dev in [&razer, &wired] {
        let mut p2 = MouseIdlePolicy::new(0);
        let first = p2.decide(&IdleCheckInput {
            mouse: Some(dev),
            connection_token: Some("tok:1"),
            last_input_ms: 0,
            monitor_ready: true,
            target_rate: 500,
            turbo_target: false,
            enabled: true,
            selection_key: "desktop",
            now_ms: 0,
        });
        p2.mark_verified(first.signature);
        let later = p2.decide(&IdleCheckInput {
            mouse: Some(dev),
            connection_token: Some("tok:1"),
            last_input_ms: 0,
            monitor_ready: true,
            target_rate: 500,
            turbo_target: false,
            enabled: true,
            selection_key: "desktop",
            now_ms: 60_000,
        });
        assert!(!later.pause && !later.skip_verification);
    }
}

#[test]
fn logitech_mouse_is_left_alone_while_idle_but_checked_while_in_use() {
    let mouse = classify_known_mouse(0x046D, 0xC54F, None).unwrap();
    assert_eq!(mouse.backend, MouseBackendKind::Logitech);
    let input = |last_input_ms, now_ms| IdleCheckInput {
        mouse: Some(&mouse),
        connection_token: Some("receiver:1"),
        last_input_ms,
        monitor_ready: true,
        target_rate: 1000,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms,
    };
    let mut policy = MouseIdlePolicy::new(0);
    let first = policy.decide(&input(0, 0));
    policy.mark_verified(first.signature);

    // G HUB can change the rate, so using the mouse does not skip the check.
    let in_use = policy.decide(&input(1_000, 1_500));
    assert!(!in_use.pause && !in_use.skip_verification);
    policy.mark_verified(in_use.signature);

    assert!(policy.decide(&input(1_000, 20_000)).pause);
    let wake = policy.decide(&input(21_000, 21_000));
    assert!(wake.resumed && !wake.pause && !wake.skip_verification);
}

// ============================================================================
// turboAutomation.test.js (7 tests)
// ============================================================================

struct MockTurboBackend {
    id: &'static str,
    info: DeviceRuntimeInfo,
    caps: BackendCapabilities,
    turbo_state: bool,
    profiles: Vec<u8>,
    profile_cursor: usize,
    writes: Vec<bool>,
}

impl MouseBackend for MockTurboBackend {
    fn id(&self) -> &'static str {
        self.id
    }
    fn name(&self) -> Option<&str> {
        Some("Mock")
    }
    fn connection(&self) -> Option<ConnectionKind> {
        Some(ConnectionKind::Wireless)
    }
    fn can_write(&self) -> bool {
        true
    }
    fn supported_rates(&self) -> &[u32] {
        &[125, 250, 500, 1000, 2000, 4000, 8000]
    }
    fn is_8k_compatible(&self) -> bool {
        true
    }
    fn capabilities(&self) -> BackendCapabilities {
        self.caps
    }
    fn device_info(&self) -> &DeviceRuntimeInfo {
        &self.info
    }
    fn discover(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn open(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn close(&mut self) {}
    fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
        Ok(1000)
    }
    fn set_polling_rate(&mut self, r: u32) -> Result<u32, BackendError> {
        Ok(r)
    }
    fn get_active_profile(&mut self) -> Result<u8, BackendError> {
        let p = self.profiles.get(self.profile_cursor).copied().unwrap_or(1);
        self.profile_cursor += 1;
        Ok(p)
    }
    fn get_turbo_mode(&mut self) -> Result<bool, BackendError> {
        Ok(self.turbo_state)
    }
    fn set_turbo_mode(&mut self, enabled: bool, _expected: u8) -> Result<bool, BackendError> {
        self.writes.push(enabled);
        self.turbo_state = enabled;
        Ok(enabled)
    }
}

#[test]
fn turbo_automation_transitions_profile_drift_and_ambiguous_conflict_off() {
    let mut cl = MockTurboBackend {
        id: "pulsar-x2-crazylight",
        info: DeviceRuntimeInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            ..Default::default()
        },
        caps: BackendCapabilities {
            turbo_mode: true,
            battery: true,
        },
        turbo_state: false,
        profiles: vec![1; 30],
        profile_cursor: 0,
        writes: Vec::new(),
    };
    assert!(supports_turbo_mode(&cl));

    let steam = "\"C:\\Steam\\Apex\\r5apex_dx12.exe\"";
    let ea = "\"C:\\EA\\Apex\\r5apex_dx12.exe\"";
    let entries = parse_process_config(&format!("{steam} 4000 turbo=on\n{ea} 4000")).entries;

    let run_step = |b: &mut MockTurboBackend, fg: ProcessInfo| {
        let sel = select_configured_polling_rate(
            &entries,
            &MatchOptions {
                foreground_process: Some(&fg),
                running_processes: &[],
                default_detection_mode: DetectionMode::Foreground,
                inactive_polling_rate: 125,
                default_game_polling_rate: 1000,
            },
        );
        apply_turbo_mode(b, &sel, true).unwrap()
    };

    // Steam exact -> Turbo ON
    assert_eq!(
        run_step(
            &mut cl,
            ProcessInfo::new(
                "r5apex_dx12.exe",
                Some("C:\\Steam\\Apex\\r5apex_dx12.exe".into())
            )
        ),
        Some(true)
    );
    // Repeated Steam -> no redundant write!
    assert_eq!(
        run_step(
            &mut cl,
            ProcessInfo::new(
                "r5apex_dx12.exe",
                Some("C:\\Steam\\Apex\\r5apex_dx12.exe".into())
            )
        ),
        Some(true)
    );
    // Pathless ambiguous conflict -> actively turns Turbo OFF!
    assert_eq!(
        run_step(&mut cl, ProcessInfo::new("r5apex_dx12.exe", None)),
        Some(false)
    );
    // Steam again -> ON
    assert_eq!(
        run_step(
            &mut cl,
            ProcessInfo::new(
                "r5apex_dx12.exe",
                Some("C:\\Steam\\Apex\\r5apex_dx12.exe".into())
            )
        ),
        Some(true)
    );
    // Desktop -> OFF
    assert_eq!(
        run_step(&mut cl, ProcessInfo::new("explorer.exe", None)),
        Some(false)
    );
    assert_eq!(cl.writes, vec![true, false, true, false]);

    // Profile drift aborts with 0 writes
    let mut drift = MockTurboBackend {
        id: "pulsar-x2-crazylight",
        info: DeviceRuntimeInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            ..Default::default()
        },
        caps: BackendCapabilities {
            turbo_mode: true,
            battery: true,
        },
        turbo_state: false,
        profiles: vec![1, 2],
        profile_cursor: 0,
        writes: Vec::new(),
    };
    let sel_on = PollingSelection {
        target_rate: 4000,
        matched_process: Some("game.exe".into()),
        matched_process_info: None,
        matched_rule: Some(entries[0].clone()),
        matched_detection_mode: Some(DetectionMode::Foreground),
        source: SelectionSource::Configured,
        turbo_mode_ambiguous: false,
    };
    assert!(apply_turbo_mode(&mut drift, &sel_on, true).is_err());
    assert!(drift.writes.is_empty());

    // Razer receives no Turbo traffic
    let mut razer = MockTurboBackend {
        id: "razer",
        info: DeviceRuntimeInfo {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00E5,
            ..Default::default()
        },
        caps: BackendCapabilities::default(),
        turbo_state: false,
        profiles: vec![],
        profile_cursor: 0,
        writes: Vec::new(),
    };
    assert!(!supports_turbo_mode(&razer));
    assert_eq!(apply_turbo_mode(&mut razer, &sel_on, true).unwrap(), None);
}

// ============================================================================
// mouseActivity.test.js (10 tests) + windowsRawMouseActivity.test.js (3 tests)
// ============================================================================

#[test]
fn raw_input_path_parsing_and_debounce_heartbeat_state_machine() {
    assert_eq!(
        parse_vid_pid_from_device_path(r"\\?\HID#VID_3710&PID_5406&MI_00#7&123"),
        Some((0x3710, 0x5406))
    );
    assert_eq!(
        parse_vid_pid_from_device_path(r"\\?\HID#VID_1532&PID_00E5&MI_00#7&456"),
        Some((0x1532, 0x00E5))
    );
    assert_eq!(
        parse_vid_pid_from_device_path(r"\\?\ROOT#RDP_MOU#0000"),
        None
    );

    // Every known Razer dongle PID classifies as Razer
    for spec in RAZER_DONGLES {
        let id = classify_known_mouse(RAZER_VENDOR_ID, spec.product_id, None).unwrap();
        assert_eq!(id.backend, MouseBackendKind::Razer);
    }
    assert!(classify_known_mouse(CRAZYLIGHT_VENDOR_ID, 0x9999, None).is_none());

    let mut filter = RawMouseFilter::new();
    let cl_path = r"\\?\HID#VID_3710&PID_5406&MI_00#1";
    let rz_path = r"\\?\HID#VID_1532&PID_00E5&MI_00#2";

    // Zero motion + zero buttons ignored
    assert!(filter.process_packet(cl_path, 0, 0, 100).is_none());
    // < 3 motion counts doesn't activate yet; hitting 3 within 50ms activates!
    assert!(filter.process_packet(cl_path, 2, 0, 100).is_none());
    assert!(matches!(
        filter.process_packet(cl_path, 1, 0, 120),
        Some(RawMouseEvent::Mouse { .. })
    ));
    // Continuous motion emits heartbeat after 1000 ms (without triggering MOUSE)
    assert!(filter.process_packet(cl_path, 2, 0, 300).is_none());
    assert!(filter.process_packet(cl_path, 2, 0, 500).is_none());
    assert!(filter.process_packet(cl_path, 2, 0, 700).is_none());
    assert!(filter.process_packet(cl_path, 2, 0, 900).is_none());
    assert!(filter.process_packet(cl_path, 2, 0, 1100).is_none());
    assert!(matches!(
        filter.process_packet(cl_path, 2, 0, 1200),
        Some(RawMouseEvent::InputHeartbeat { .. })
    ));
    // Button click on Razer switches immediately
    assert!(matches!(
        filter.process_packet(rz_path, 0, 1, 1250),
        Some(RawMouseEvent::Mouse { .. })
    ));
}

#[test]
fn mouse_activity_tracker_cable_handoff_sticky_sleep_and_heartbeats() {
    let mut tracker = MouseActivityTracker::new();
    let cl_wireless = UsbDeviceSummary {
        vendor_id: CRAZYLIGHT_VENDOR_ID,
        product_id: CRAZYLIGHT_WIRELESS_PID,
        serial_number: None,
    };
    let cl_wired = UsbDeviceSummary {
        vendor_id: CRAZYLIGHT_VENDOR_ID,
        product_id: CRAZYLIGHT_WIRED_8K_PID,
        serial_number: None,
    };
    let razer = UsbDeviceSummary {
        vendor_id: RAZER_VENDOR_ID,
        product_id: 0x00E5,
        serial_number: None,
    };

    // Start with wireless CrazyLight
    let s1 = DiscoverySummary::classify(std::slice::from_ref(&cl_wireless));
    assert_eq!(
        tracker.choose_preferred_mouse(&s1).unwrap().product_id,
        CRAZYLIGHT_WIRELESS_PID
    );
    // Plug cable while Razer is also connected -> follows wired CrazyLight, stays Pulsar!
    let s2 = DiscoverySummary::classify(&[cl_wireless.clone(), cl_wired.clone(), razer.clone()]);
    assert_eq!(
        tracker.choose_preferred_mouse(&s2).unwrap().product_id,
        CRAZYLIGHT_WIRED_8K_PID
    );
    // Unplug cable -> returns to wireless CrazyLight, NOT Razer!
    let s3 = DiscoverySummary::classify(&[cl_wireless.clone(), razer.clone()]);
    assert_eq!(
        tracker.choose_preferred_mouse(&s3).unwrap().product_id,
        CRAZYLIGHT_WIRELESS_PID
    );
    // Sleeping wireless CrazyLight disappears from USB -> passive discovery does NOT switch to Razer!
    let s4 = DiscoverySummary::classify(std::slice::from_ref(&razer));
    assert_eq!(
        tracker.choose_preferred_mouse(&s4).unwrap().backend,
        MouseBackendKind::Pulsar
    );

    // Heartbeat from Razer does NOT steal Pulsar selection or trigger check
    let razer_id = classify_known_mouse(RAZER_VENDOR_ID, 0x00E5, None).unwrap();
    let cl_id = classify_known_mouse(CRAZYLIGHT_VENDOR_ID, CRAZYLIGHT_WIRELESS_PID, None).unwrap();
    assert!(!tracker.handle_raw_event(
        &RawMouseEvent::InputHeartbeat {
            device_path: "rz".into(),
            identity: Some(razer_id.clone()),
        },
        15_000
    ));
    assert_eq!(
        tracker.selected_mouse().unwrap().backend,
        MouseBackendKind::Pulsar
    );

    // Real Raw Input from Razer switches immediately!
    assert!(tracker.handle_raw_event(
        &RawMouseEvent::Mouse {
            device_path: "rz".into(),
            identity: Some(razer_id),
        },
        16_000
    ));
    assert_eq!(
        tracker.selected_mouse().unwrap().backend,
        MouseBackendKind::Razer
    );

    // Presentation suppression clears on real input
    tracker.suppress_presentation(&cl_id);
    assert!(tracker.is_presentation_suppressed(&cl_id));
    tracker.record_activity(cl_id.clone(), 17_000);
    assert!(!tracker.is_presentation_suppressed(&cl_id));
}

// ============================================================================
// mouseTelemetry.test.js, mouseStatusPresentation.test.js, mouseBackendRuntime.test.js,
// checkGuard.test.js, retryImmediately.test.js, singleInstance.test.js
// ============================================================================

#[test]
fn telemetry_formatting_and_presentation_normalizer() {
    assert_eq!(
        format_mouse_telemetry(Some(ConnectionKind::Wired), None, None, false),
        "Wired"
    );
    assert_eq!(
        format_mouse_telemetry(Some(ConnectionKind::Wired), Some(0), Some(false), false),
        "Wired · 0% battery · Not charging"
    );
    assert_eq!(
        format_mouse_telemetry(Some(ConnectionKind::Wired), Some(95), Some(true), false),
        "Wired · 95% battery · Charging"
    );
    assert_eq!(
        format_mouse_telemetry(Some(ConnectionKind::Wired), None, Some(true), false),
        "Wired · Charging · Battery percentage unavailable"
    );
    assert_eq!(
        format_mouse_telemetry(Some(ConnectionKind::Wireless), Some(0), Some(false), true),
        "Wireless · 0% battery (cached while idle)"
    );

    let mut norm = MouseStatusNormalizer::new();
    assert_eq!(
        norm.normalize("Mouse: 8K Dongle Gen.2 · Turbo off"),
        "Mouse: 8K Dongle Gen.2 · Turbo off"
    );
    assert_eq!(
        norm.normalize("Mouse: 8K Dongle Gen.2"),
        "Mouse: 8K Dongle Gen.2 · Turbo off"
    );
    assert_eq!(
        norm.normalize("No supported mouse connected · Turbo unavailable"),
        NO_SUPPORTED_MOUSE_FOUND
    );
    assert_eq!(
        norm.normalize("Mouse: 8K Dongle Gen.2 · Turbo unavailable"),
        "Mouse: 8K Dongle Gen.2 · Turbo unavailable"
    );
}

#[test]
fn telemetry_reader_caches_60s_backs_off_errors_and_resets() {
    struct BattMock {
        calls: usize,
        fail: bool,
        pid: u16,
        percent: u8,
        charging: bool,
        info: DeviceRuntimeInfo,
    }
    impl MouseBackend for BattMock {
        fn id(&self) -> &'static str {
            "pulsar-x2-crazylight"
        }
        fn name(&self) -> Option<&str> {
            Some("CL")
        }
        fn connection(&self) -> Option<ConnectionKind> {
            Some(ConnectionKind::Wireless)
        }
        fn can_write(&self) -> bool {
            true
        }
        fn supported_rates(&self) -> &[u32] {
            &[1000]
        }
        fn is_8k_compatible(&self) -> bool {
            true
        }
        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities {
                turbo_mode: true,
                battery: true,
            }
        }
        fn device_info(&self) -> &DeviceRuntimeInfo {
            &self.info
        }
        fn discover(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn open(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn close(&mut self) {}
        fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
            Ok(1000)
        }
        fn set_polling_rate(&mut self, r: u32) -> Result<u32, BackendError> {
            Ok(r)
        }
        fn get_battery_status(&mut self) -> Result<BatteryReply, BackendError> {
            self.calls += 1;
            if self.fail {
                return Err(BackendError::Transport("Battery unavailable".into()));
            }
            Ok(BatteryReply {
                battery_percent: self.percent,
                charging: self.charging,
                voltage_mv: Some(4016),
                battery_id: Some("1bcbc4".into()),
            })
        }
    }

    let mut mock = BattMock {
        calls: 0,
        fail: false,
        pid: CRAZYLIGHT_WIRELESS_PID,
        percent: 75,
        charging: false,
        info: DeviceRuntimeInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            ..Default::default()
        },
    };
    let mut reader = MouseTelemetryReader::new(None, |_| {});
    let r1 = reader.read(&mut mock, 0);
    assert_eq!(r1.battery_percent, Some(79));
    assert_eq!(mock.calls, 1);

    // Within 60s -> cached!
    let r2 = reader.read(&mut mock, 1500);
    assert_eq!(r2.battery_percent, Some(79));
    assert_eq!(mock.calls, 1);

    // Error at 60s clears stale percentage and backs off for 60s
    mock.fail = true;
    let r3 = reader.read(&mut mock, 60_000);
    assert_eq!(r3.battery_percent, None);
    assert!(r3.battery_error.is_some());
    assert_eq!(mock.calls, 2);
    let _ = reader.read(&mut mock, 61_500);
    assert_eq!(mock.calls, 2); // backed off!

    // Explicit reset refreshes immediately
    mock.fail = false;
    reader.reset();
    let r4 = reader.read(&mut mock, 62_000);
    assert_eq!(r4.battery_percent, Some(79));
    assert_eq!(mock.calls, 3);
    let _ = mock.pid;
}

#[test]
fn runtime_presentation_suppression_check_guard_retry_and_single_instance() {
    // Presentation suppression latches on failed discover and clears on activity
    struct FailingBackend {
        should_fail: bool,
        info: DeviceRuntimeInfo,
    }
    impl MouseBackend for FailingBackend {
        fn id(&self) -> &'static str {
            "razer"
        }
        fn name(&self) -> Option<&str> {
            Some("Razer HyperPolling")
        }
        fn connection(&self) -> Option<ConnectionKind> {
            None
        }
        fn can_write(&self) -> bool {
            true
        }
        fn supported_rates(&self) -> &[u32] {
            &[1000]
        }
        fn is_8k_compatible(&self) -> bool {
            true
        }
        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities::default()
        }
        fn device_info(&self) -> &DeviceRuntimeInfo {
            &self.info
        }
        fn discover(&mut self) -> Result<(), BackendError> {
            if self.should_fail {
                Err(BackendError::NotFound("sleeping".into()))
            } else {
                Ok(())
            }
        }
        fn open(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn close(&mut self) {}
        fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
            Ok(1000)
        }
        fn set_polling_rate(&mut self, r: u32) -> Result<u32, BackendError> {
            Ok(r)
        }
    }

    let tracker = Arc::new(Mutex::new(MouseActivityTracker::new()));
    let mut sel = select_preferred_mouse_backend(
        &[UsbDeviceSummary {
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00E5,
            serial_number: None,
        }],
        Arc::clone(&tracker),
        |_, _| {
            Ok(Box::new(FailingBackend {
                should_fail: true,
                info: DeviceRuntimeInfo {
                    vendor_id: RAZER_VENDOR_ID,
                    product_id: 0x00E5,
                    product_name: Some("Razer Viper V4 Pro".into()),
                    ..Default::default()
                },
            }))
        },
        |_, _, _| panic!("razer preferred"),
        |_| panic!("razer preferred"),
        |_, _| {},
    )
    .unwrap();

    assert!(sel.backend.discover().is_err());
    assert!(sel.backend.name().is_none());
    assert!(sel.backend.device_info().product_name.is_none());

    // Real activity clears suppression
    tracker
        .lock()
        .unwrap()
        .record_activity(sel.selected_mouse.clone(), 5000);
    assert_eq!(sel.backend.name(), Some("Razer HyperPolling"));
    assert_eq!(
        sel.backend.device_info().product_name.as_deref(),
        Some("Razer Viper V4 Pro")
    );

    // CheckGuard
    let guard = CheckGuard::new();
    let res = guard.try_run(|| {
        assert!(guard.is_running());
        assert_eq!(guard.try_run(|| ()), GuardRunResult::Skipped);
        assert!(!guard.request_rerun()); // queued!
        "done"
    });
    assert_eq!(
        res,
        GuardRunResult::Ran {
            value: "done",
            should_rerun: true
        }
    );
    assert!(!guard.is_running());

    // retry_immediately
    let mut attempts = 0;
    let mut fail_log = Vec::new();
    let val = retry_immediately(
        3,
        |n| {
            attempts += 1;
            if n < 3 {
                Err(format!("failure {n}"))
            } else {
                Ok(4000)
            }
        },
        |_, attempt, total| fail_log.push((attempt, total)),
    )
    .unwrap();
    assert_eq!(val, 4000);
    assert_eq!(attempts, 3);
    assert_eq!(fail_log, vec![(1, 3), (2, 3)]);

    // single_instance
    let mut quit_calls = 0;
    assert!(acquire_single_instance_with(|| true, || quit_calls += 1));
    assert_eq!(quit_calls, 0);
    assert!(!acquire_single_instance_with(|| false, || quit_calls += 1));
    assert_eq!(quit_calls, 1);

    let _ = CRAZYLIGHT_WIRED_1K_PID;
}

// ============================================================================
// mouseIdleIntegration.test.js (4 tests: 1-hr idle, 5-min active battery,
// idle wake on game/Turbo change, and 8000->4000 fallback warning logged once)
// ============================================================================

#[test]
fn mouse_idle_integration_one_hour_pause_continuous_battery_wake_and_fallback_once() {
    use razerautopollingrate::config::rates::resolve_supported_polling_rate;

    struct LoopMock {
        polling_reads: usize,
        battery_reads: usize,
        rate: u32,
        info: DeviceRuntimeInfo,
    }
    impl MouseBackend for LoopMock {
        fn id(&self) -> &'static str {
            "pulsar-x2-crazylight"
        }
        fn name(&self) -> Option<&str> {
            Some("Pulsar X2 CrazyLight")
        }
        fn connection(&self) -> Option<ConnectionKind> {
            Some(ConnectionKind::Wireless)
        }
        fn can_write(&self) -> bool {
            true
        }
        fn supported_rates(&self) -> &[u32] {
            &[125, 250, 500, 1000, 2000, 4000, 8000]
        }
        fn is_8k_compatible(&self) -> bool {
            true
        }
        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities {
                turbo_mode: true,
                battery: true,
            }
        }
        fn device_info(&self) -> &DeviceRuntimeInfo {
            &self.info
        }
        fn discover(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn open(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn close(&mut self) {}
        fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
            self.polling_reads += 1;
            Ok(self.rate)
        }
        fn set_polling_rate(&mut self, r: u32) -> Result<u32, BackendError> {
            self.rate = r;
            Ok(r)
        }
        fn get_battery_status(&mut self) -> Result<BatteryReply, BackendError> {
            self.battery_reads += 1;
            Ok(BatteryReply {
                battery_percent: 82,
                charging: false,
                voltage_mv: Some(4030),
                battery_id: Some("1bcbc4".into()),
            })
        }
    }

    let cl = MouseIdentity {
        backend: MouseBackendKind::Pulsar,
        vendor_id: CRAZYLIGHT_VENDOR_ID,
        product_id: CRAZYLIGHT_WIRELESS_PID,
        serial_number: None,
    };

    // 1. 1-hour wireless CrazyLight idle pause -> after initial verify, 0 extra polling-rate or battery reads
    let mut policy = MouseIdlePolicy::new(0);
    let mut telemetry = MouseTelemetryReader::new(None, |_| {});
    let mut mock = LoopMock {
        polling_reads: 0,
        battery_reads: 0,
        rate: 1000,
        info: DeviceRuntimeInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            ..Default::default()
        },
    };

    // Initial check at t = 0 establishes verified steady state
    let init = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 0,
        monitor_ready: true,
        target_rate: 1000,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: 0,
    });
    assert!(!init.pause && !init.skip_verification);
    let _ = mock.get_polling_rate().unwrap();
    let _ = telemetry.read(&mut mock, 0);
    policy.mark_verified(init.signature);

    // Simulate 1 hour (3600s) in 1.5s ticks with NO mouse movement after t = 0
    for step in 1..=2400i64 {
        let now = step * 1500;
        let decision = policy.decide(&IdleCheckInput {
            mouse: Some(&cl),
            connection_token: Some("receiver:1"),
            last_input_ms: 0,
            monitor_ready: true,
            target_rate: 1000,
            turbo_target: false,
            enabled: true,
            selection_key: "desktop",
            now_ms: now as u64,
        });
        if decision.pause {
            continue;
        }
        if !decision.skip_verification {
            let _ = mock.get_polling_rate().unwrap();
            policy.mark_verified(decision.signature);
        }
        let _ = telemetry.read(&mut mock, now);
    }
    assert_eq!(
        mock.polling_reads, 1,
        "expected only 1 initial verify read during 1h idle"
    );
    assert_eq!(
        mock.battery_reads, 1,
        "expected only 1 initial battery read during 1h idle"
    );

    // 2. Game entry & Turbo Mode change while idle immediately bypass pause
    let game_entry = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 0,
        monitor_ready: true,
        target_rate: 4000,
        turbo_target: false,
        enabled: true,
        selection_key: "game:apex.exe",
        now_ms: 3_600_000,
    });
    assert!(!game_entry.pause && !game_entry.skip_verification);
    policy.mark_verified(game_entry.signature);

    let turbo_change = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 0,
        monitor_ready: true,
        target_rate: 4000,
        turbo_target: true,
        enabled: true,
        selection_key: "game:apex.exe",
        now_ms: 3_601_500,
    });
    assert!(!turbo_change.pause && !turbo_change.skip_verification);

    // 3. 5-minute continuous-use -> ~1 battery read per minute (5 or 6 reads across 300s)
    let mut active_telemetry = MouseTelemetryReader::new(None, |_| {});
    let mut active_mock = LoopMock {
        polling_reads: 0,
        battery_reads: 0,
        rate: 1000,
        info: DeviceRuntimeInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            ..Default::default()
        },
    };
    for step in 0..=200i64 {
        let now = step * 1500; // 0..=300_000 ms
        let _ = active_telemetry.read(&mut active_mock, now);
    }
    assert!(
        (5..=6).contains(&active_mock.battery_reads),
        "expected 5-6 battery reads over 5 minutes, got {}",
        active_mock.battery_reads
    );

    // 4. 8000->4000 fallback warning deduplicated once per (requested, applied)
    let mut seen_fallback: Option<(u32, u32)> = None;
    let mut warnings = 0usize;
    for _ in 0..5 {
        let resolved = resolve_supported_polling_rate(8000, false);
        assert_eq!(resolved.rate, Some(4000));
        assert!(resolved.warning.is_some());
        if let Some(applied) = resolved.rate {
            if resolved.warning.is_some() && seen_fallback != Some((8000, applied)) {
                seen_fallback = Some((8000, applied));
                warnings += 1;
            }
        }
    }
    assert_eq!(warnings, 1);
}

#[test]
fn telemetry_reader_supports_five_minute_wireless_background_interval() {
    struct WirelessBattMock {
        calls: usize,
        info: DeviceRuntimeInfo,
    }
    impl MouseBackend for WirelessBattMock {
        fn id(&self) -> &'static str {
            "pulsar-x2-crazylight"
        }
        fn name(&self) -> Option<&str> {
            Some("Pulsar X2 CrazyLight")
        }
        fn connection(&self) -> Option<ConnectionKind> {
            Some(ConnectionKind::Wireless)
        }
        fn can_write(&self) -> bool {
            true
        }
        fn supported_rates(&self) -> &[u32] {
            &[125, 1000, 4000]
        }
        fn is_8k_compatible(&self) -> bool {
            true
        }
        fn capabilities(&self) -> BackendCapabilities {
            BackendCapabilities {
                turbo_mode: true,
                battery: true,
            }
        }
        fn device_info(&self) -> &DeviceRuntimeInfo {
            &self.info
        }
        fn discover(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn open(&mut self) -> Result<(), BackendError> {
            Ok(())
        }
        fn close(&mut self) {}
        fn get_polling_rate(&mut self) -> Result<u32, BackendError> {
            Ok(125)
        }
        fn set_polling_rate(&mut self, r: u32) -> Result<u32, BackendError> {
            Ok(r)
        }
        fn get_battery_status(&mut self) -> Result<BatteryReply, BackendError> {
            self.calls += 1;
            Ok(BatteryReply {
                battery_percent: 80,
                charging: false,
                voltage_mv: Some(4020),
                battery_id: Some("1bcbc4".into()),
            })
        }
    }

    let mut mock = WirelessBattMock {
        calls: 0,
        info: DeviceRuntimeInfo {
            vendor_id: CRAZYLIGHT_VENDOR_ID,
            product_id: CRAZYLIGHT_WIRELESS_PID,
            ..Default::default()
        },
    };
    let mut reader = MouseTelemetryReader::new(None, |_| {});
    let _ = reader.read_with_interval(&mut mock, 0, WIRELESS_BACKGROUND_BATTERY_REFRESH_MS);
    assert_eq!(mock.calls, 1);

    // Still cached at 60s and 299.9s under the 5-minute wireless background cadence
    assert!(!reader.is_due_with_interval(60_000, WIRELESS_BACKGROUND_BATTERY_REFRESH_MS));
    assert_eq!(
        reader.remaining_until_due_ms_with_interval(60_000, WIRELESS_BACKGROUND_BATTERY_REFRESH_MS),
        240_000
    );
    let _ = reader.read_with_interval(&mut mock, 299_999, WIRELESS_BACKGROUND_BATTERY_REFRESH_MS);
    assert_eq!(mock.calls, 1);

    // Refreshes at 300_000 ms (5 minutes)
    assert!(reader.is_due_with_interval(300_000, WIRELESS_BACKGROUND_BATTERY_REFRESH_MS));
    let _ = reader.read_with_interval(&mut mock, 300_000, WIRELESS_BACKGROUND_BATTERY_REFRESH_MS);
    assert_eq!(mock.calls, 2);

    // Switching back to 60s cadence (e.g., Settings opened or cable attached) refreshes at +60s
    assert!(reader.is_due_with_interval(360_000, BATTERY_REFRESH_MS));
    let _ = reader.read_with_interval(&mut mock, 360_000, BATTERY_REFRESH_MS);
    assert_eq!(mock.calls, 3);
}

#[test]
fn raw_mouse_filter_process_packet_with_identity_and_cache_clear() {
    let mut filter = RawMouseFilter::new();
    let cl_path = r"\\?\HID#VID_3710&PID_5406&MI_00#1";
    let cl_id = classify_known_mouse(CRAZYLIGHT_VENDOR_ID, CRAZYLIGHT_WIRELESS_PID, None);

    assert!(filter
        .process_packet_with_identity(cl_path, cl_id.as_ref(), 2, 0, 100)
        .is_none());
    let activated = filter.process_packet_with_identity(cl_path, cl_id.as_ref(), 1, 0, 120);
    assert!(matches!(
        activated,
        Some(RawMouseEvent::Mouse {
            identity: Some(_),
            ..
        })
    ));
    // Continuous motion (< 250ms gaps) stays quiet until 1000ms heartbeat
    for ts in [300u64, 500, 700, 900, 1100] {
        assert!(filter
            .process_packet_with_identity(cl_path, cl_id.as_ref(), 5, 0, ts)
            .is_none());
    }
    let hb = filter.process_packet_with_identity(cl_path, cl_id.as_ref(), 5, 0, 1200);
    assert!(matches!(
        hb,
        Some(RawMouseEvent::InputHeartbeat {
            identity: Some(_),
            ..
        })
    ));
    filter.clear_device_cache();
}

#[test]
fn idle_policy_skips_reverification_on_short_idle_resume_but_verifies_on_long_idle_or_change() {
    let cl = MouseIdentity {
        backend: MouseBackendKind::Pulsar,
        vendor_id: CRAZYLIGHT_VENDOR_ID,
        product_id: CRAZYLIGHT_WIRELESS_PID,
        serial_number: Some("S1".into()),
    };
    let mut policy = MouseIdlePolicy::new(1000);

    // Initial verify
    let d0 = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 1000,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: 1000,
    });
    assert!(!d0.pause && !d0.skip_verification);
    policy.mark_verified(d0.signature);

    // Pause after 10s idle
    let p1 = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: 1000,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: 1000 + MOUSE_IDLE_MS,
    });
    assert!(p1.pause && p1.entered_idle);

    // Resume after 30s (short idle < 10 min) with nothing changed -> skip RF re-verification!
    let t_short = 1000 + MOUSE_IDLE_MS + 30_000;
    let r_short = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: t_short,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: t_short,
    });
    assert!(!r_short.pause && r_short.resumed && r_short.skip_verification);

    // Pause again, then resume at SHORT_IDLE_REVERIFY_MS - 1 -> still skips re-verification
    let p2_t = t_short + MOUSE_IDLE_MS;
    let p2 = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: t_short,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: p2_t,
    });
    assert!(p2.pause && p2.entered_idle);
    let t_just_under = p2_t + SHORT_IDLE_REVERIFY_MS - 1;
    let r_under = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: t_just_under,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: t_just_under,
    });
    assert!(!r_under.pause && r_under.resumed && r_under.skip_verification);

    // Pause again, then reconnect (connection_token changes) after 30s -> must verify!
    let p3_t = t_just_under + MOUSE_IDLE_MS;
    let p3 = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:1"),
        last_input_ms: t_just_under,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: p3_t,
    });
    assert!(p3.pause);
    let r_reconn = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:2"),
        last_input_ms: p3_t + 30_000,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: p3_t + 30_000,
    });
    assert!(!r_reconn.pause && r_reconn.resumed && !r_reconn.skip_verification);
    policy.mark_verified(r_reconn.signature);

    // Pause again, then reset() (system resume / profile change / HID error) -> must verify!
    let p4_t = p3_t + 30_000 + MOUSE_IDLE_MS;
    let p4 = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:2"),
        last_input_ms: p3_t + 30_000,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: p4_t,
    });
    assert!(p4.pause);
    policy.reset();
    let r_reset = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:2"),
        last_input_ms: p4_t + 5_000,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: p4_t + 5_000,
    });
    assert!(!r_reset.pause && !r_reset.skip_verification);
    policy.mark_verified(r_reset.signature);

    // Long idle (>= SHORT_IDLE_REVERIFY_MS) -> safety verification runs once on resume
    let p5_t = p4_t + 5_000 + MOUSE_IDLE_MS;
    let p5 = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:2"),
        last_input_ms: p4_t + 5_000,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: p5_t,
    });
    assert!(p5.pause);
    let t_long = p5_t + SHORT_IDLE_REVERIFY_MS;
    let r_long = policy.decide(&IdleCheckInput {
        mouse: Some(&cl),
        connection_token: Some("receiver:2"),
        last_input_ms: t_long,
        monitor_ready: true,
        target_rate: 125,
        turbo_target: false,
        enabled: true,
        selection_key: "desktop",
        now_ms: t_long,
    });
    assert!(!r_long.pause && r_long.resumed && !r_long.skip_verification);
}

#[test]
fn verified_wireless_fast_path_invalidates_when_switching_to_connected_razer() {
    let mut tracker = MouseActivityTracker::new();
    tracker.set_monitoring_ready(true);

    let cl_usb = UsbDeviceSummary {
        vendor_id: CRAZYLIGHT_VENDOR_ID,
        product_id: CRAZYLIGHT_WIRELESS_PID,
        serial_number: None,
    };
    let razer_usb = UsbDeviceSummary {
        vendor_id: RAZER_VENDOR_ID,
        product_id: 0x00BF,
        serial_number: None,
    };
    let cl_id = classify_known_mouse(CRAZYLIGHT_VENDOR_ID, CRAZYLIGHT_WIRELESS_PID, None).unwrap();
    let razer_id = classify_known_mouse(RAZER_VENDOR_ID, 0x00BF, None).unwrap();

    // Start active on wireless CrazyLight while Razer is already plugged in
    tracker.record_activity(cl_id.clone(), 1_000);
    let discovery = DiscoverySummary::classify(&[cl_usb, razer_usb]);
    let chosen = tracker.choose_preferred_mouse(&discovery).unwrap();
    assert_eq!(chosen.backend, MouseBackendKind::Pulsar);
    let gen_cl = tracker.selection_generation();
    assert!(gen_cl >= 1);

    let cached = VerifiedWirelessState {
        requested_target: 125,
        turbo_target: false,
        selection_key: "desktop".to_string(),
        detection_enabled: true,
        selected_mouse: Some(cl_id.clone()),
        selection_generation: gen_cl,
    };

    // Unchanged CrazyLight + unchanged foreground -> fast path skips USB discovery
    assert!(can_use_verified_wireless_fast_path(
        &VerifiedWirelessFastPathInput {
            first_run: false,
            force_usb_refresh: false,
            was_verified_wireless: true,
            was_paused: false,
            settings_open: false,
            display_or_session_inactive: false,
            cached: Some(&cached),
            current: &cached,
            monitor_ready: true,
            remaining_until_idle_ms: 8_000,
            battery_polling_enabled: true,
            battery_due: false,
        }
    ));

    // User moves already-connected Razer mouse with identical foreground target
    assert!(tracker.handle_raw_event(
        &RawMouseEvent::Mouse {
            device_path: r"\\?\HID#VID_1532&PID_00BF&MI_00#1".into(),
            identity: Some(razer_id.clone()),
        },
        2_000,
    ));
    let gen_razer = tracker.selection_generation();
    assert!(gen_razer > gen_cl);
    assert_eq!(tracker.selected_mouse(), Some(&razer_id));

    let current_after_switch = VerifiedWirelessState {
        requested_target: 125,
        turbo_target: false,
        selection_key: "desktop".to_string(),
        detection_enabled: true,
        selected_mouse: tracker.selected_mouse().cloned(),
        selection_generation: gen_razer,
    };
    assert!(!can_use_verified_wireless_fast_path(
        &VerifiedWirelessFastPathInput {
            first_run: false,
            force_usb_refresh: false,
            was_verified_wireless: true,
            was_paused: false,
            settings_open: false,
            display_or_session_inactive: false,
            cached: Some(&cached),
            current: &current_after_switch,
            monitor_ready: true,
            remaining_until_idle_ms: 9_000,
            battery_polling_enabled: true,
            battery_due: false,
        }
    ));

    // Even switching back to CrazyLight before a check bumps selection_generation and invalidates
    tracker.record_activity(cl_id.clone(), 2_500);
    let gen_back = tracker.selection_generation();
    assert!(gen_back > gen_razer);
    let current_back = VerifiedWirelessState {
        requested_target: 125,
        turbo_target: false,
        selection_key: "desktop".to_string(),
        detection_enabled: true,
        selected_mouse: tracker.selected_mouse().cloned(),
        selection_generation: gen_back,
    };
    assert!(!can_use_verified_wireless_fast_path(
        &VerifiedWirelessFastPathInput {
            first_run: false,
            force_usb_refresh: false,
            was_verified_wireless: true,
            was_paused: false,
            settings_open: false,
            display_or_session_inactive: false,
            cached: Some(&cached),
            current: &current_back,
            monitor_ready: true,
            remaining_until_idle_ms: 9_500,
            battery_polling_enabled: true,
            battery_due: false,
        }
    ));
}

#[test]
fn unavailable_raw_input_monitor_never_causes_50ms_discovery_spin_after_idle_deadline() {
    let policy = MouseIdlePolicy::new(0);
    let now_ms = MOUSE_IDLE_MS + 60_000;
    let remaining_idle = policy.remaining_until_idle_ms(0, now_ms);
    assert_eq!(remaining_idle, 0);

    let cl_id = classify_known_mouse(CRAZYLIGHT_VENDOR_ID, CRAZYLIGHT_WIRELESS_PID, None).unwrap();
    let state = VerifiedWirelessState {
        requested_target: 125,
        turbo_target: false,
        selection_key: "desktop".to_string(),
        detection_enabled: true,
        selected_mouse: Some(cl_id),
        selection_generation: 1,
    };

    let batt_ms = WIRELESS_BACKGROUND_BATTERY_REFRESH_MS as u64;

    // Raw Input registration failed (`monitor_ready == false`), battery polling enabled (5 min)
    let wait_with_batt = WirelessWaitInput {
        monitor_ready: false,
        remaining_until_idle_ms: remaining_idle,
        battery_polling_enabled: true,
        remaining_until_battery_ms: batt_ms,
        in_miss_grace: false,
    };
    assert_eq!(
        compute_verified_wireless_wait(&wait_with_batt),
        Some(Duration::from_millis(batt_ms))
    );
    assert!(!wireless_timeout_should_check(&wait_with_batt));
    assert!(can_use_verified_wireless_fast_path(
        &VerifiedWirelessFastPathInput {
            first_run: false,
            force_usb_refresh: false,
            was_verified_wireless: true,
            was_paused: false,
            settings_open: false,
            display_or_session_inactive: false,
            cached: Some(&state),
            current: &state,
            monitor_ready: false,
            remaining_until_idle_ms: remaining_idle,
            battery_polling_enabled: true,
            battery_due: false,
        }
    ));

    // Raw Input unavailable AND background battery polling disabled -> pure infinite wait
    let wait_no_batt = WirelessWaitInput {
        monitor_ready: false,
        remaining_until_idle_ms: remaining_idle,
        battery_polling_enabled: false,
        remaining_until_battery_ms: 0,
        in_miss_grace: false,
    };
    assert_eq!(compute_verified_wireless_wait(&wait_no_batt), None);
    assert!(!wireless_timeout_should_check(&wait_no_batt));

    // When Raw Input IS ready, expired idle deadline properly triggers idle-pause entry
    let wait_ready = WirelessWaitInput {
        monitor_ready: true,
        remaining_until_idle_ms: remaining_idle,
        battery_polling_enabled: true,
        remaining_until_battery_ms: batt_ms,
        in_miss_grace: false,
    };
    assert!(wireless_timeout_should_check(&wait_ready));
    assert!(!can_use_verified_wireless_fast_path(
        &VerifiedWirelessFastPathInput {
            first_run: false,
            force_usb_refresh: false,
            was_verified_wireless: true,
            was_paused: false,
            settings_open: false,
            display_or_session_inactive: false,
            cached: Some(&state),
            current: &state,
            monitor_ready: true,
            remaining_until_idle_ms: remaining_idle,
            battery_polling_enabled: true,
            battery_due: false,
        }
    ));
}

#[cfg(windows)]
#[test]
fn raw_input_aligned_buffer_satisfies_alignment_on_stack_and_heap_paths() {
    use razerautopollingrate::hardware::raw_input::AlignedRawInputBuffer;
    use windows::Win32::UI::Input::RAWINPUT;

    let align = std::mem::align_of::<RAWINPUT>();
    let size = std::mem::size_of::<RAWINPUT>();
    assert!(align >= 4);

    let mut buf = AlignedRawInputBuffer::new();
    // Stack path performs zero heap allocations and is properly aligned for RAWINPUT.
    assert_eq!(buf.heap_capacity_bytes(), 0);
    assert_eq!((buf.stack_ptr() as usize) % align, 0);
    let (_, stack_bytes) = buf.stack_mut_bytes();
    assert!(stack_bytes as usize >= size);

    // Heap fallback handles odd sizes larger than stack capacity while preserving RAWINPUT alignment.
    let odd_req = stack_bytes as usize + 37;
    let (_, heap_bytes) = buf.ensure_heap_bytes(odd_req);
    assert!(heap_bytes as usize >= odd_req);
    assert!(buf.heap_capacity_bytes() >= odd_req);
    assert_eq!((buf.heap_ptr() as usize) % align, 0);
}

#[test]
fn inactive_screen_stops_rechecks_after_settled_check_and_bounds_failed_retries() {
    let interval = std::time::Duration::from_millis(1500);

    // Lock / display-off transition: before the transition check runs, nothing is scheduled
    // (the lock event itself triggers that check).
    let mut checks = InactiveScreenChecks::default();
    assert!(!checks.retry_pending());
    assert_eq!(checks.next_wait(interval), None);

    // Razer (or any backend) lands on the inactive rate: no further rechecks until unlock.
    checks.record(true);
    assert!(checks.is_settled());
    assert!(!checks.retry_pending());
    assert_eq!(checks.next_wait(interval), None);

    // A failing transition check is retried at the normal interval, at most
    // INACTIVE_SCREEN_MAX_CHECK_ATTEMPTS checks in total, then the worker sleeps.
    checks.reset();
    for attempt in 1..INACTIVE_SCREEN_MAX_CHECK_ATTEMPTS {
        checks.record(false);
        assert!(
            checks.retry_pending(),
            "attempt {attempt} must allow a retry"
        );
        assert_eq!(checks.next_wait(interval), Some(interval));
    }
    checks.record(false);
    assert!(!checks.retry_pending());
    assert_eq!(checks.next_wait(interval), None);

    // A retry that succeeds settles immediately.
    checks.reset();
    checks.record(false);
    checks.record(true);
    assert!(checks.is_settled());
    assert_eq!(checks.next_wait(interval), None);

    // A later event-driven check (USB change while locked) that fails re-opens a bounded retry,
    // and unlock / resume / device changes re-arm a fresh budget via reset().
    checks.record(false);
    assert!(checks.retry_pending());
    checks.reset();
    assert_eq!(checks, InactiveScreenChecks::default());
}

#[test]
fn polling_failure_preserves_detected_device_and_distinguishes_discovery_vs_hid_transaction() {
    let mut rt = RuntimeStatus::default();
    let mut norm = MouseStatusNormalizer::new();

    // 1. True discovery failure (no supported mouse found) clears identity -> standard not-found text
    rt.apply_polling_failure(&PollingFailure {
        kind: PollingFailureKind::Discovery,
        message: "No supported Razer or Pulsar polling-rate mouse found".into(),
        detected: None,
    });
    assert!(rt.device_name.is_none());
    assert_eq!(rt.error_kind, Some(PollingFailureKind::Discovery));
    assert_eq!(
        rt.normalized_mouse_status_text(&mut norm),
        NO_SUPPORTED_MOUSE_FOUND
    );
    assert!(rt.mouse_status_tooltip().contains("Discovery failure:"));

    // 2. HID open failure on detected DeathAdder V4 Pro wireless (1532:00BF) preserves identity!
    rt.apply_polling_failure(&PollingFailure {
        kind: PollingFailureKind::HidOpen,
        message: "CreateFileW failed: Access is denied".into(),
        detected: Some(DetectedDeviceIdentity {
            backend: "razer".into(),
            device_name: "Razer DeathAdder V4 Pro".into(),
            connection: None,
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00BF,
        }),
    });
    assert_eq!(rt.device_name.as_deref(), Some("Razer DeathAdder V4 Pro"));
    assert_eq!(rt.detected_vendor_id, Some(RAZER_VENDOR_ID));
    assert_eq!(rt.detected_product_id, Some(0x00BF));
    assert_eq!(rt.error_kind, Some(PollingFailureKind::HidOpen));
    assert_eq!(
        rt.normalized_mouse_status_text(&mut norm),
        "Mouse: Razer DeathAdder V4 Pro · HID open failed"
    );
    let open_tip = rt.mouse_status_tooltip();
    assert!(open_tip.contains("HID open failure (1532:00BF)"));
    assert!(open_tip.contains("Access is denied"));

    // 3. HID transaction failure on detected DeathAdder V4 Pro wired (1532:00BE) preserves identity!
    rt.apply_polling_failure(&PollingFailure {
        kind: PollingFailureKind::HidTransaction,
        message: "HidD_GetFeature failed (Win32Error=23, access=query-only)".into(),
        detected: Some(DetectedDeviceIdentity {
            backend: "razer".into(),
            device_name: "Razer DeathAdder V4 Pro".into(),
            connection: None,
            vendor_id: RAZER_VENDOR_ID,
            product_id: 0x00BE,
        }),
    });
    assert_eq!(rt.device_name.as_deref(), Some("Razer DeathAdder V4 Pro"));
    assert_eq!(rt.error_kind, Some(PollingFailureKind::HidTransaction));
    assert_eq!(
        rt.normalized_mouse_status_text(&mut norm),
        "Mouse: Razer DeathAdder V4 Pro · HID transaction failed"
    );
    let tx_tip = rt.mouse_status_tooltip();
    assert!(tx_tip.contains("HID transaction failure (1532:00BE)"));
    assert!(tx_tip.contains("HidD_GetFeature failed"));
}
