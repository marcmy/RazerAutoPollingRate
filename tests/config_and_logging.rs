use std::fs;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use serde_json::Map;
use tempfile::TempDir;

use razerautopollingrate::app::state::{SaveCompleteAction, SettingsSaveCoordinator};
use razerautopollingrate::config::app_config::{
    normalize_polling_check_interval_ms, parse_app_config, read_app_config, serialize_app_config,
    write_app_config, AppSettings, DetectionMode, DEFAULT_POLLING_CHECK_INTERVAL_MS,
};
use razerautopollingrate::config::game_metadata::{
    is_game_hidden, is_rule_hidden, metadata_for_game, normalize_game_metadata, GameMetadataEntry,
};
use razerautopollingrate::config::migration::{ensure_config_file, AppPaths};
use razerautopollingrate::config::rules::{
    parse_process_config, serialize_process_config, RuleDetectionMode,
};
use razerautopollingrate::config::store::PersistentStore;
use razerautopollingrate::logging::diagnostic::{
    format_log_date_utc, sanitize_log_name, DiagnosticLogger, DiagnosticSessionTarget,
};
use razerautopollingrate::logging::error_log::{ErrorLogger, ERROR_LOG_MAX_BYTES};

// ============================================================================
// appConfig.test.js (7 tests)
// ============================================================================

#[test]
fn config_ini_serializes_settings_game_folders_and_ordered_rules() {
    let parsed = parse_process_config(
        "r5apex.exe 4000 running\n\"C:\\Games\\Quake Live\\quake_live_x64.exe\" default",
    );
    assert!(parsed.warnings.is_empty());

    let settings = AppSettings {
        inactive_polling_rate: 500,
        default_game_polling_rate: 2000,
        detection_mode: DetectionMode::Running,
        auto_detect_games: false,
        autostart: false,
        automatic_update_checks: false,
        background_battery_polling: false,
        override_onboard_profile: true,
        diagnostic_logging: true,
        verbose_diagnostic_logging: true,
        polling_check_interval_ms: 500,
    };
    let folders = vec!["D:\\Games".to_string(), "E:\\Portable Games".to_string()];
    let text = serialize_app_config(&settings, &parsed.entries, &folders, &[]);

    assert!(text.contains("[settings]"));
    assert!(text.contains("inactive_polling_rate=500"));
    assert!(text.contains("default_game_polling_rate=2000"));
    assert!(text.contains("detection_mode=running"));
    assert!(text.contains("auto_detect_games=false"));
    assert!(text.contains("autostart=false"));
    assert!(text.contains("auto_check_updates=false"));
    assert!(text.contains("background_battery_polling=false"));
    assert!(text.contains("override_onboard_profile=true"));
    assert!(parse_app_config(&text).settings.override_onboard_profile);
    let older = parse_app_config("[settings]\nautostart=false\n");
    assert!(!older.settings.override_onboard_profile);
    assert!(text.contains("diagnostic_logging=true"));
    assert!(text.contains("verbose_diagnostic_logging=true"));
    assert!(text.contains("polling_check_interval_ms=500"));
    assert!(text.contains("[game_folders]\n1=D:\\Games\n2=E:\\Portable Games"));
    assert!(text.contains(
        "[rules]\n1=r5apex.exe 4000 running\n2=\"C:\\Games\\Quake Live\\quake_live_x64.exe\" default"
    ));
}

#[test]
fn config_ini_reads_settings_folders_and_rules_back_in_numeric_order() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.ini");
    fs::write(
        &cfg_path,
        concat!(
            "[settings]\n",
            "inactive_polling_rate=250\n",
            "default_game_polling_rate=8000\n",
            "detection_mode=running\n",
            "polling_check_interval_ms=200\n",
            "[game_folders]\n",
            "2=E:\\Portable Games\n",
            "1=D:\\Games\n",
            "[rules]\n",
            "2=\"C:\\Games\\Quake Live\\quake_live_x64.exe\" default\n",
            "1=r5apex.exe 4000\n",
        ),
    )
    .unwrap();

    let loaded = read_app_config(&cfg_path);
    assert!(loaded.warnings.is_empty());
    assert_eq!(loaded.settings.inactive_polling_rate, 250);
    assert_eq!(loaded.settings.default_game_polling_rate, 8000);
    assert_eq!(loaded.settings.detection_mode, DetectionMode::Running);
    assert_eq!(loaded.settings.polling_check_interval_ms, 200);
    assert!(loaded.settings.background_battery_polling);

    let disabled_batt = parse_app_config("[settings]\nbackground_battery_polling=false\n");
    assert!(!disabled_batt.settings.background_battery_polling);
    assert_eq!(loaded.game_folders, vec!["D:\\Games", "E:\\Portable Games"]);
    assert_eq!(loaded.entries.len(), 2);
    assert_eq!(loaded.entries[0].process_name, "r5apex.exe");
    assert_eq!(loaded.entries[1].process_name, "quake_live_x64.exe");
    assert!(loaded.entries[1].uses_default_polling_rate);
}

#[test]
fn missing_config_ini_uses_default_settings_and_no_folders() {
    let dir = TempDir::new().unwrap();
    let loaded = read_app_config(&dir.path().join("does-not-exist.ini"));
    assert_eq!(loaded.settings, AppSettings::default());
    assert!(loaded.entries.is_empty());
    assert!(loaded.game_folders.is_empty());
}

#[test]
fn verbose_diagnostic_logging_stays_selected_while_diagnostic_logging_is_off() {
    let parsed =
        parse_app_config("[settings]\ndiagnostic_logging=false\nverbose_diagnostic_logging=true\n");
    assert!(!parsed.settings.diagnostic_logging);
    assert!(parsed.settings.verbose_diagnostic_logging);
}

#[test]
fn debug_polling_interval_accepts_200_and_rejects_invalid_values() {
    assert_eq!(normalize_polling_check_interval_ms("200"), 200);
    assert_eq!(normalize_polling_check_interval_ms("500"), 500);
    assert_eq!(normalize_polling_check_interval_ms("60000"), 60000);
    assert_eq!(
        normalize_polling_check_interval_ms("199"),
        DEFAULT_POLLING_CHECK_INTERVAL_MS
    );
    assert_eq!(
        normalize_polling_check_interval_ms("60001"),
        DEFAULT_POLLING_CHECK_INTERVAL_MS
    );
    assert_eq!(
        normalize_polling_check_interval_ms("not-a-number"),
        DEFAULT_POLLING_CHECK_INTERVAL_MS
    );
}

#[test]
fn write_app_config_writes_readable_config_ini() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("cfg").join("config.ini");
    let settings = AppSettings {
        inactive_polling_rate: 1000,
        ..Default::default()
    };
    let entries = parse_process_config("r5apex.exe 4000").entries;
    write_app_config(
        &cfg_path,
        &settings,
        &entries,
        &["D:\\Games".to_string()],
        &[],
    )
    .unwrap();

    let loaded = read_app_config(&cfg_path);
    assert_eq!(loaded.settings.inactive_polling_rate, 1000);
    assert_eq!(loaded.entries[0].process_name, "r5apex.exe");
    assert_eq!(loaded.game_folders, vec!["D:\\Games"]);
}

#[test]
fn config_ini_persists_custom_game_names_and_ignored_games() {
    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.ini");
    let meta = vec![
        GameMetadataEntry {
            id: "manual:r5apex.exe".to_string(),
            name: Some("R5Reloaded".to_string()),
            hidden: None,
            target: Some("r5apex.exe".to_string()),
        },
        GameMetadataEntry {
            id: "C:\\Games\\Hollow Knight".to_string(),
            name: None,
            hidden: Some(true),
            target: Some("C:\\Games\\Hollow Knight\\hollow_knight.exe".to_string()),
        },
    ];
    write_app_config(&cfg_path, &AppSettings::default(), &[], &[], &meta).unwrap();

    let loaded = read_app_config(&cfg_path);
    assert_eq!(loaded.game_metadata.len(), 2);
    assert_eq!(loaded.game_metadata[0].id, "manual:r5apex.exe");
    assert_eq!(loaded.game_metadata[0].name.as_deref(), Some("R5Reloaded"));
    assert_eq!(loaded.game_metadata[1].id, "c:\\games\\hollow knight");
    assert_eq!(loaded.game_metadata[1].hidden, Some(true));
    assert_eq!(
        loaded.game_metadata[1].target.as_deref(),
        Some("c:\\games\\hollow knight\\hollow_knight.exe")
    );
}

// ============================================================================
// config.test.js (12 tests)
// ============================================================================

#[test]
fn valid_config_lines_parse_correctly() {
    let res = parse_process_config("r5apex.exe 4000\nquake_live_x64.exe 1000");
    assert!(res.warnings.is_empty());
    let pairs: Vec<_> = res
        .entries
        .iter()
        .map(|e| (e.process_name.as_str(), e.polling_rate))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("r5apex.exe", Some(4000)),
            ("quake_live_x64.exe", Some(1000))
        ]
    );
}

#[test]
fn crlf_and_lf_line_endings_both_parse() {
    let lf = parse_process_config("r5apex.exe 4000\nquake_live_x64.exe 1000");
    let crlf = parse_process_config("r5apex.exe 4000\r\nquake_live_x64.exe 1000\r\n");
    assert_eq!(lf.entries, crlf.entries);
}

#[test]
fn blank_lines_and_comments_are_ignored() {
    let res = parse_process_config("\n# comment\n\t# another comment\n\nr5apex.exe 4000\n\n");
    assert!(res.warnings.is_empty());
    assert_eq!(res.entries.len(), 1);
}

#[test]
fn invalid_rates_are_rejected_with_warnings() {
    let res = parse_process_config("r5apex.exe 3333");
    assert!(res.entries.is_empty());
    assert_eq!(res.warnings.len(), 1);
    assert!(res.warnings[0].contains("not a valid polling rate"));
}

#[test]
fn missing_rates_are_rejected_with_warnings() {
    let res = parse_process_config("r5apex.exe");
    assert!(res.entries.is_empty());
    assert!(res.warnings[0].contains("expected \"process.exe pollingRate"));
}

#[test]
fn inline_comments_after_entries_are_ignored() {
    let res = parse_process_config("r5apex.exe 4000 # Apex Legends");
    assert!(res.warnings.is_empty());
    assert_eq!(res.entries.len(), 1);
    assert_eq!(res.entries[0].polling_rate, Some(4000));
}

#[test]
fn quoted_full_executable_paths_with_spaces_parse_correctly() {
    let res = parse_process_config(
        "\"C:\\Program Files (x86)\\Steam\\steamapps\\common\\Apex Legends\\r5apex_dx12.exe\" 4000",
    );
    assert!(res.warnings.is_empty());
    assert_eq!(res.entries.len(), 1);
    let e = &res.entries[0];
    assert_eq!(e.process_name, "r5apex_dx12.exe");
    assert_eq!(
        e.executable_path.as_deref(),
        Some("c:\\program files (x86)\\steam\\steamapps\\common\\apex legends\\r5apex_dx12.exe")
    );
    assert!(e.is_path_rule);
    assert_eq!(e.polling_rate, Some(4000));
    assert_eq!(e.detection_mode, RuleDetectionMode::Default);
}

#[test]
fn unquoted_paths_with_spaces_are_rejected() {
    let res = parse_process_config("C:\\Program Files\\Game\\game.exe 4000");
    assert!(res.entries.is_empty());
    assert!(res.warnings[0].contains("expected \"process.exe pollingRate"));
}

#[test]
fn per_game_detection_mode_optional_and_serializes_only_when_overridden() {
    let src = "game.exe 4000 running\n\"C:\\Games\\Other Game\\other.exe\" 2000 foreground\nplain.exe 1000 default";
    let parsed = parse_process_config(src);
    assert!(parsed.warnings.is_empty());
    assert_eq!(parsed.entries[0].detection_mode, RuleDetectionMode::Running);
    assert_eq!(
        parsed.entries[1].detection_mode,
        RuleDetectionMode::Foreground
    );
    assert_eq!(parsed.entries[2].detection_mode, RuleDetectionMode::Default);
    let out = serialize_process_config(&parsed.entries);
    assert_eq!(
        out,
        "game.exe 4000 running\n\"C:\\Games\\Other Game\\other.exe\" 2000 foreground\nplain.exe 1000"
    );
}

#[test]
fn invalid_per_game_detection_mode_is_rejected() {
    let res = parse_process_config("game.exe 4000 magic");
    assert!(res.entries.is_empty());
    assert!(res.warnings[0].contains("not a valid detection mode"));
}

#[test]
fn game_override_may_inherit_default_polling_rate() {
    let res = parse_process_config("game.exe default running");
    assert!(res.warnings.is_empty());
    assert_eq!(res.entries[0].polling_rate, None);
    assert!(res.entries[0].uses_default_polling_rate);
    assert_eq!(res.entries[0].detection_mode, RuleDetectionMode::Running);
    assert_eq!(
        serialize_process_config(&res.entries),
        "game.exe default running"
    );
}

#[test]
fn full_executable_paths_serialize_with_quotes() {
    let res = parse_process_config("\"C:\\Program Files\\Game\\game.exe\" 2000");
    assert_eq!(
        serialize_process_config(&res.entries),
        "\"C:\\Program Files\\Game\\game.exe\" 2000"
    );
}

// ============================================================================
// gameMetadata.test.js (4 tests — previously unwired in run-tests.js!)
// ============================================================================

#[test]
fn game_metadata_preserves_custom_names_and_hidden_state() {
    let items = vec![GameMetadataEntry {
        id: "MANUAL:R5APEX.EXE".to_string(),
        name: Some("R5Reloaded".to_string()),
        hidden: Some(false),
        target: Some("R5APEX.EXE".to_string()),
    }];
    let norm = normalize_game_metadata(&items);
    assert_eq!(norm.len(), 1);
    assert_eq!(norm[0].id, "manual:r5apex.exe");
    assert_eq!(norm[0].target.as_deref(), Some("r5apex.exe"));
    assert_eq!(norm[0].hidden, None);
    assert_eq!(norm[0].name.as_deref(), Some("R5Reloaded"));
    assert!(metadata_for_game(Some("manual:R5APEX.exe"), None, &norm).is_some());
}

#[test]
fn hidden_automatic_game_suppresses_library_detection_and_explicit_path_rules() {
    let meta = normalize_game_metadata(&[GameMetadataEntry {
        id: "C:\\Games\\Hollow Knight".to_string(),
        name: None,
        hidden: Some(true),
        target: None,
    }]);
    assert!(is_game_hidden(
        Some("c:\\games\\hollow knight"),
        Some("C:\\Games\\Hollow Knight"),
        Some("C:\\Games\\Hollow Knight\\hollow_knight.exe"),
        &meta
    ));
    let rule =
        &parse_process_config("\"C:\\Games\\Hollow Knight\\hollow_knight.exe\" 4000").entries[0];
    assert!(is_rule_hidden(rule, &meta));
}

#[test]
fn hidden_manual_game_suppresses_its_process_rule() {
    let meta = normalize_game_metadata(&[GameMetadataEntry {
        id: "manual:r5apex.exe".to_string(),
        name: None,
        hidden: Some(true),
        target: Some("r5apex.exe".to_string()),
    }]);
    let rule = &parse_process_config("r5apex.exe 4000").entries[0];
    assert!(is_rule_hidden(rule, &meta));
}

#[test]
fn empty_metadata_customizations_are_discarded() {
    let norm = normalize_game_metadata(&[GameMetadataEntry {
        id: "C:\\Games\\Quake".to_string(),
        name: Some(String::new()),
        hidden: Some(false),
        target: None,
    }]);
    assert!(norm.is_empty());
}

// ============================================================================
// legacyStore.test.js + migration tests
// ============================================================================

#[test]
fn persistent_store_loads_saves_and_preserves_unknown_keys() {
    let dir = TempDir::new().unwrap();
    let json_path = dir.path().join("config.json");
    fs::write(
        &json_path,
        r#"{"autostart": false, "detection_mode": "running", "lower_rate": 250, "extraKey": 42}"#,
    )
    .unwrap();

    let mut store = PersistentStore::load(&json_path).unwrap();
    assert_eq!(store.get::<bool>("autostart"), Some(false));
    store.set("updates.lastCheckedAt", &123456i64).unwrap();

    let reloaded = PersistentStore::load(&json_path).unwrap();
    assert_eq!(reloaded.get::<i64>("extraKey"), Some(42));
    assert_eq!(reloaded.get::<i64>("updates.lastCheckedAt"), Some(123456));
}

#[test]
fn persistent_store_rejects_corrupt_json_instead_of_silently_resetting() {
    let dir = TempDir::new().unwrap();
    let json_path = dir.path().join("config.json");
    fs::write(&json_path, "{ not valid json").unwrap();
    assert!(PersistentStore::load(&json_path).is_err());
}

#[test]
fn one_time_migration_imports_legacy_store_and_processlist_cfg() {
    let dir = TempDir::new().unwrap();
    let paths = AppPaths::from_user_data_dir(dir.path());
    fs::create_dir_all(&paths.cfg_dir).unwrap();
    fs::write(
        &paths.store_json,
        r#"{"autostart": false, "detection_mode": "running", "lower_rate": 250}"#,
    )
    .unwrap();
    fs::write(&paths.legacy_processlist, "r5apex.exe 4000\n").unwrap();

    let store = PersistentStore::load(&paths.store_json).unwrap();
    let mut warnings = Vec::new();
    ensure_config_file(&paths, &store, &mut |w| warnings.push(w.to_string())).unwrap();

    let cfg = read_app_config(&paths.config_ini);
    assert!(!cfg.settings.autostart);
    assert_eq!(cfg.settings.detection_mode, DetectionMode::Running);
    assert_eq!(cfg.settings.inactive_polling_rate, 250);
    assert_eq!(cfg.entries.len(), 1);
    assert_eq!(cfg.entries[0].process_name, "r5apex.exe");
    assert_eq!(cfg.entries[0].polling_rate, Some(4000));
}

// ============================================================================
// diagnosticLogger.test.js (5 tests) + error.log rotation
// ============================================================================

#[test]
fn diagnostic_logger_names_logs_by_date_and_program() {
    let dir = TempDir::new().unwrap();
    let dt = "2026-06-09T05:04:03Z".parse::<Timestamp>().unwrap();
    assert_eq!(format_log_date_utc(dt), "06-09-2026");

    let mut logger = DiagnosticLogger::new(dir.path(), 10);
    logger.update_session(
        true,
        false,
        Some(&DiagnosticSessionTarget {
            matched_process: Some("r5apex.exe".to_string()),
            target_rate: 4000,
        }),
        dt,
    );
    let path = logger.active_file_path().unwrap().to_path_buf();
    assert!(path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .ends_with("-r5apex.exe.txt"));
    let contents = fs::read_to_string(&path).unwrap();
    assert!(contents.contains("[2026-06-09T05:04:03.000Z] session_start"));
}

#[test]
fn diagnostic_logger_sanitizes_full_path_program_names() {
    assert_eq!(
        sanitize_log_name("\"C:\\Program Files\\Game\\game.exe\""),
        "C__Program Files_Game_game.exe"
    );
}

#[test]
fn diagnostic_logger_ignores_verbose_events_unless_enabled() {
    let dir = TempDir::new().unwrap();
    let dt = "2026-06-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let mut logger = DiagnosticLogger::new(dir.path(), 10);
    let target = DiagnosticSessionTarget {
        matched_process: Some("game.exe".to_string()),
        target_rate: 1000,
    };
    logger.update_session(true, false, Some(&target), dt);
    logger.record("hidden_verbose", &Map::new(), true, None, dt);

    let path = logger.active_file_path().unwrap().to_path_buf();
    assert!(!fs::read_to_string(&path)
        .unwrap()
        .contains("hidden_verbose"));

    logger.update_session(true, true, Some(&target), dt);
    logger.record("shown_verbose", &Map::new(), true, None, dt);
    assert!(fs::read_to_string(&path).unwrap().contains("shown_verbose"));
}

#[test]
fn diagnostic_logger_stops_when_configured_process_exits() {
    let dir = TempDir::new().unwrap();
    let dt = "2026-06-09T12:00:00Z".parse::<Timestamp>().unwrap();
    let mut logger = DiagnosticLogger::new(dir.path(), 10);
    logger.update_session(
        true,
        false,
        Some(&DiagnosticSessionTarget {
            matched_process: Some("game.exe".to_string()),
            target_rate: 1000,
        }),
        dt,
    );
    let path = logger.active_file_path().unwrap().to_path_buf();
    logger.update_session(
        true,
        false,
        Some(&DiagnosticSessionTarget {
            matched_process: None,
            target_rate: 500,
        }),
        dt,
    );
    assert!(logger.active_file_path().is_none());
    assert!(fs::read_to_string(&path).unwrap().contains("session_end"));
}

#[test]
fn diagnostic_logger_prunes_oldest_logs_to_configured_maximum() {
    let dir = TempDir::new().unwrap();
    let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for day in 1..=5u64 {
        let p = dir.path().join(format!("06-0{day}-2026-game.exe.txt"));
        let f = fs::File::create(&p).unwrap();
        let mtime = base + Duration::from_secs(day * 86_400);
        f.set_modified(mtime).unwrap();
    }
    let logger = DiagnosticLogger::new(dir.path(), 3);
    logger.prune_logs();

    let mut remaining: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    remaining.sort();
    assert_eq!(
        remaining,
        vec![
            "06-03-2026-game.exe.txt",
            "06-04-2026-game.exe.txt",
            "06-05-2026-game.exe.txt"
        ]
    );
}

#[test]
fn error_log_rotates_at_size_cap() {
    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("error.log");
    fs::write(&log_path, vec![b'x'; ERROR_LOG_MAX_BYTES as usize]).unwrap();

    let logger = ErrorLogger::new(&log_path);
    logger.log("after cap", true);
    logger.log("second line", false);

    let backup = dir.path().join("error.log.old");
    assert_eq!(fs::metadata(&backup).unwrap().len(), ERROR_LOG_MAX_BYTES);
    let current = fs::read_to_string(&log_path).unwrap();
    assert!(current.contains("ERROR: after cap"));
    assert!(current.contains("LOG: second line"));
    assert_eq!(current.lines().count(), 2);
}

// ============================================================================
// settingsSaveRace.test.js (3 tests from origin/main commit a391b45)
// ============================================================================

#[test]
fn in_flight_save_response_cannot_discard_newer_edits() {
    let mut coord = SettingsSaveCoordinator::new(true);
    let rev1 = coord.schedule_save(false).unwrap();
    assert_eq!(rev1, 1);

    // Newer edit arrives while rev1 is in flight -> returns None (queued)
    assert_eq!(coord.schedule_save(false), None);
    assert_eq!(coord.revision(), 2);

    // rev1 completes -> must NOT apply stale rev1; must dispatch rev2!
    assert_eq!(
        coord.on_save_completed(rev1, true),
        SaveCompleteAction::DispatchNext(2)
    );
    assert_eq!(
        coord.on_save_completed(2, true),
        SaveCompleteAction::Applied {
            trigger_rescan: false
        }
    );
    assert!(!coord.is_saving());
}

#[test]
fn flush_rescan_waits_for_queued_edits_even_after_obsolete_failure() {
    let mut coord = SettingsSaveCoordinator::new(true);
    let rev1 = coord.schedule_save(false).unwrap();
    // Folder added with rescan gated on save completion
    assert_eq!(coord.schedule_save(true), None);
    assert_eq!(coord.revision(), 2);

    // Obsolete rev1 fails -> superseded by rev2!
    assert_eq!(
        coord.on_save_completed(rev1, false),
        SaveCompleteAction::DispatchNext(2)
    );
    // rev2 succeeds -> triggers rescan!
    assert_eq!(
        coord.on_save_completed(2, true),
        SaveCompleteAction::Applied {
            trigger_rescan: true
        }
    );
}

#[test]
fn latest_failure_reported_and_uninitialized_state_cannot_save() {
    let mut uninit = SettingsSaveCoordinator::new(false);
    assert_eq!(uninit.schedule_save(false), None);

    uninit.mark_initialized();
    let rev1 = uninit.schedule_save(true).unwrap();
    assert_eq!(
        uninit.on_save_completed(rev1, false),
        SaveCompleteAction::Failed
    );
    assert!(!uninit.is_saving());
}
