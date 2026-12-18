use std::collections::HashMap;

use razerautopollingrate::config::app_config::DetectionMode;
use razerautopollingrate::config::game_metadata::is_path_inside_root;
use razerautopollingrate::config::rules::parse_process_config;
use razerautopollingrate::games::activity::{
    get_game_activity, ActivityCardRef, ActivityRuntimeRef, GameActivityState,
};
use razerautopollingrate::games::libraries::{
    discover_game_libraries, find_likely_executable, game_for_executable,
    get_friendly_game_name_from_executable, parse_steam_app_manifest, parse_steam_library_folders,
    scan_library_games, DirEntryInfo, DiscoveryEnv, GameLibrary, LibraryFs, DEFAULT_MAX_DEPTH,
};
use razerautopollingrate::process::discovery::{
    get_process_info_by_pid, get_running_processes, is_foreground_observation_certain,
    parse_tasklist_csv, ForegroundMissCache, FOREGROUND_MISS_GRACE_MS,
};
use razerautopollingrate::process::matching::{
    select_configured_polling_rate, select_foreground_polling_rate, select_target_polling_rate,
    MatchOptions, ProcessInfo,
};

fn p(name: &str, path: Option<&str>) -> ProcessInfo {
    ProcessInfo {
        process_name: name.to_string(),
        executable_path: path.map(ToString::to_string),
    }
}

// ============================================================================
// processes.test.js (20 tests)
// ============================================================================

#[test]
fn duplicate_process_entries_first_match_wins() {
    let entries = parse_process_config("r5apex.exe 4000\nr5apex.exe 1000").entries;
    let res = select_target_polling_rate(&entries, &[p("r5apex.exe", None)], 500, 1000);
    assert_eq!(res.target_rate, 4000);
}

#[test]
fn first_running_configured_process_wins_by_config_order() {
    let entries = parse_process_config("quake_live_x64.exe 1000\nr5apex.exe 4000").entries;
    let res = select_target_polling_rate(
        &entries,
        &[p("r5apex.exe", None), p("quake_live_x64.exe", None)],
        500,
        1000,
    );
    assert_eq!(res.target_rate, 1000);
    assert_eq!(res.matched_process.as_deref(), Some("quake_live_x64.exe"));
}

#[test]
fn no_running_configured_process_returns_inactive_rate() {
    let entries = parse_process_config("r5apex.exe 4000").entries;
    let res = select_target_polling_rate(&entries, &[p("notepad.exe", None)], 500, 1000);
    assert_eq!(res.target_rate, 500);
    assert!(res.matched_process.is_none());
}

#[test]
fn tasklist_matching_is_case_insensitive_and_exact() {
    let csv = "\"R5APEX.EXE\",\"100\",\"Console\",\"1\",\"1024 K\"\n\"not-r5apex.exe\",\"101\",\"Console\",\"1\",\"1024 K\"\n";
    let procs = parse_tasklist_csv(csv);
    let entries = parse_process_config("r5apex.exe 4000").entries;
    let res = select_target_polling_rate(&entries, &procs, 500, 1000);
    assert_eq!(res.target_rate, 4000);

    let only_other =
        parse_tasklist_csv("\"not-r5apex.exe\",\"101\",\"Console\",\"1\",\"1024 K\"\n");
    let res2 = select_target_polling_rate(&entries, &only_other, 500, 1000);
    assert_eq!(res2.target_rate, 500);
}

#[test]
fn full_executable_path_beats_bare_process_name() {
    let entries =
        parse_process_config("r5apex_dx12.exe 2000\n\"C:\\Steam\\Apex\\r5apex_dx12.exe\" 4000")
            .entries;
    let proc = p("r5apex_dx12.exe", Some("C:\\Steam\\Apex\\r5apex_dx12.exe"));
    let res = select_target_polling_rate(&entries, std::slice::from_ref(&proc), 500, 1000);
    assert_eq!(res.target_rate, 4000);

    let fg = select_foreground_polling_rate(&entries, Some(&proc), 500, 1000);
    assert_eq!(fg.target_rate, 4000);
}

#[test]
fn foreground_path_rule_falls_back_to_unique_process_name_when_path_hidden() {
    let entries = parse_process_config("\"C:\\Steam\\Apex\\r5apex_dx12.exe\" 4000").entries;
    let fg = p("R5APEX_DX12.EXE", None);
    let res = select_foreground_polling_rate(&entries, Some(&fg), 500, 1000);
    assert_eq!(res.target_rate, 4000);
    assert_eq!(res.matched_detection_mode, Some(DetectionMode::Foreground));
    assert_eq!(
        res.matched_process.as_deref(),
        Some("C:\\Steam\\Apex\\r5apex_dx12.exe")
    );
}

#[test]
fn foreground_path_name_fallback_refuses_ambiguous_rates() {
    let entries =
        parse_process_config("\"C:\\A\\game.exe\" 2000\n\"C:\\B\\game.exe\" 4000").entries;
    let fg = p("game.exe", None);
    let res = select_foreground_polling_rate(&entries, Some(&fg), 125, 1000);
    assert_eq!(res.target_rate, 125);
    assert!(res.matched_process.is_none());
}

#[test]
fn per_game_mode_overrides_global_mode_both_ways() {
    let entries = parse_process_config("admin-game.exe 4000 running").entries;
    let res = select_configured_polling_rate(
        &entries,
        &MatchOptions {
            foreground_process: Some(&p("notepad.exe", None)),
            running_processes: &[p("admin-game.exe", None)],
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 500,
            default_game_polling_rate: 1000,
        },
    );
    assert_eq!(res.target_rate, 4000);
    assert_eq!(res.matched_detection_mode, Some(DetectionMode::Running));

    let fg_entries = parse_process_config("game.exe 2000 foreground").entries;
    let fg_res = select_configured_polling_rate(
        &fg_entries,
        &MatchOptions {
            foreground_process: Some(&p("game.exe", None)),
            running_processes: &[],
            default_detection_mode: DetectionMode::Running,
            inactive_polling_rate: 500,
            default_game_polling_rate: 1000,
        },
    );
    assert_eq!(fg_res.target_rate, 2000);
    assert_eq!(
        fg_res.matched_detection_mode,
        Some(DetectionMode::Foreground)
    );
}

#[test]
fn path_rule_in_running_mode_falls_back_when_path_hidden_and_inherits_default_rate() {
    let entries =
        parse_process_config("\"D:\\Games\\Admin Game\\admin-game.exe\" default running").entries;
    let res = select_configured_polling_rate(
        &entries,
        &MatchOptions {
            foreground_process: None,
            running_processes: &[p("ADMIN-GAME.EXE", None)],
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 500,
            default_game_polling_rate: 8000,
        },
    );
    assert_eq!(res.target_rate, 8000);
}

#[test]
fn duplicate_apex_copies_agreeing_through_inherited_rate_and_turbo_match_pathlessly() {
    let steam = "\"C:\\Steam\\Apex Legends\\r5apex_dx12.exe\"";
    let ea = "\"C:\\EA Games\\Apex\\r5apex_dx12.exe\"";

    let entries = parse_process_config(&format!(
        "{steam} default turbo=on\n{ea} 4000 foreground turbo=on"
    ))
    .entries;

    let fg = p("R5APEX_DX12.EXE", None);
    let agreed = select_configured_polling_rate(
        &entries,
        &MatchOptions {
            foreground_process: Some(&fg),
            running_processes: &[],
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 125,
            default_game_polling_rate: 4000,
        },
    );
    assert_eq!(agreed.target_rate, 4000);
    assert!(agreed.matched_rule.as_ref().unwrap().turbo_mode);
    assert!(!agreed.turbo_mode_ambiguous);

    // Changing default rate to 1000 causes rate disagreement -> refuses fallback
    let conflict = select_configured_polling_rate(
        &entries,
        &MatchOptions {
            foreground_process: Some(&fg),
            running_processes: &[],
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 125,
            default_game_polling_rate: 1000,
        },
    );
    assert_eq!(conflict.target_rate, 125);
    assert!(conflict.matched_rule.is_none());
}

#[test]
fn turbo_only_disagreement_preserves_shared_rate_and_flags_ambiguity() {
    let steam = "\"C:\\Steam\\Apex\\r5apex_dx12.exe\"";
    let ea = "\"C:\\EA Games\\Apex\\r5apex_dx12.exe\"";
    for mode in [DetectionMode::Foreground, DetectionMode::Running] {
        let mode_str = mode.as_str();
        for cfg_text in [
            format!("{steam} default {mode_str} turbo=on\n{ea} 4000 {mode_str}"),
            format!("{ea} 4000 {mode_str}\n{steam} default {mode_str} turbo=on"),
        ] {
            let entries = parse_process_config(&cfg_text).entries;
            let pathless = p("R5APEX_DX12.EXE", None);
            let res = select_configured_polling_rate(
                &entries,
                &MatchOptions {
                    foreground_process: if mode == DetectionMode::Foreground {
                        Some(&pathless)
                    } else {
                        None
                    },
                    running_processes: if mode == DetectionMode::Running {
                        std::slice::from_ref(&pathless)
                    } else {
                        &[]
                    },
                    default_detection_mode: DetectionMode::Foreground,
                    inactive_polling_rate: 125,
                    default_game_polling_rate: 4000,
                },
            );
            assert_eq!(res.target_rate, 4000);
            assert!(res.matched_rule.is_some());
            assert!(res.turbo_mode_ambiguous);
            assert_eq!(res.matched_detection_mode, Some(mode));
        }
    }
}

#[test]
fn exact_apex_paths_resolve_turbo_conflicts_outrank_pathless_and_reject_unrelated_paths() {
    let steam_path = "C:\\Steam\\Apex\\r5apex_dx12.exe";
    let ea_path = "C:\\EA Games\\Apex\\r5apex_dx12.exe";
    let entries = parse_process_config(&format!(
        "\"{steam_path}\" 4000 running turbo=on\n\"{ea_path}\" 4000 running"
    ))
    .entries;

    let running = vec![
        p("r5apex_dx12.exe", None),
        p("r5apex_dx12.exe", Some(ea_path)),
    ];
    let res = select_configured_polling_rate(
        &entries,
        &MatchOptions {
            foreground_process: None,
            running_processes: &running,
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 125,
            default_game_polling_rate: 1000,
        },
    );
    assert!(!res.turbo_mode_ambiguous);
    assert!(!res.matched_rule.as_ref().unwrap().turbo_mode);

    // Unrelated known path never matches path rules even when rates agree
    let other = p("r5apex_dx12.exe", Some("D:\\Other\\r5apex_dx12.exe"));
    let res_other = select_configured_polling_rate(
        &entries,
        &MatchOptions {
            foreground_process: Some(&other),
            running_processes: std::slice::from_ref(&other),
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 125,
            default_game_polling_rate: 1000,
        },
    );
    assert!(res_other.matched_rule.is_none());
}

#[test]
fn same_name_foreground_copies_drop_on_alttab_and_running_copies_drop_on_exit() {
    let steam = "\"C:\\Steam\\Apex\\r5apex_dx12.exe\"";
    let ea = "\"C:\\EA\\Apex\\r5apex_dx12.exe\"";
    let fg_entries = parse_process_config(&format!("{steam} 4000\n{ea} 4000")).entries;
    let alttab = select_configured_polling_rate(
        &fg_entries,
        &MatchOptions {
            foreground_process: Some(&p("explorer.exe", None)),
            running_processes: &[p("r5apex_dx12.exe", None)],
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 125,
            default_game_polling_rate: 1000,
        },
    );
    assert_eq!(alttab.target_rate, 125);
    assert!(alttab.matched_rule.is_none());

    let run_entries = parse_process_config(&format!(
        "{steam} 4000 running turbo=on\n{ea} 4000 running turbo=on"
    ))
    .entries;
    let running = select_configured_polling_rate(
        &run_entries,
        &MatchOptions {
            foreground_process: Some(&p("explorer.exe", None)),
            running_processes: &[p("r5apex_dx12.exe", None)],
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 125,
            default_game_polling_rate: 1000,
        },
    );
    assert_eq!(running.target_rate, 4000);
    assert!(running.matched_rule.unwrap().turbo_mode);

    let exited = select_configured_polling_rate(
        &run_entries,
        &MatchOptions {
            foreground_process: Some(&p("explorer.exe", None)),
            running_processes: &[],
            default_detection_mode: DetectionMode::Foreground,
            inactive_polling_rate: 125,
            default_game_polling_rate: 1000,
        },
    );
    assert_eq!(exited.target_rate, 125);
}

// ============================================================================
// processDiscovery.test.js + Native Win32 live process lookup tests
// ============================================================================

#[test]
fn foreground_miss_cache_keeps_brief_miss_clears_at_grace_and_replaces_immediately() {
    let mut cache = ForegroundMissCache::new();
    let game = p("Game.exe", Some("D:\\Games\\Game.exe"));
    assert_eq!(cache.update(Some(game.clone()), 1000), Some(game.clone()));
    assert_eq!(cache.update(None, 2000), Some(game.clone()));
    assert_eq!(
        cache.update(None, 2000 + FOREGROUND_MISS_GRACE_MS - 1),
        Some(game.clone())
    );
    assert_eq!(cache.update(None, 2000 + FOREGROUND_MISS_GRACE_MS), None);

    // Immediate replacement on new foreground process
    assert_eq!(cache.update(Some(game.clone()), 10_000), Some(game));
    assert!(cache.update(None, 11_000).is_some());
    let notepad = p("Notepad.exe", None);
    assert_eq!(cache.update(Some(notepad.clone()), 11_500), Some(notepad));
}

#[cfg(windows)]
#[test]
fn native_win32_process_lookup_resolves_current_pid_and_handles_invalid_pid() {
    let pid = std::process::id();
    let info = get_process_info_by_pid(pid).expect("current PID must resolve");
    assert!(info.process_name.to_ascii_lowercase().ends_with(".exe"));
    assert!(info.executable_path.is_some());
    assert!(get_process_info_by_pid(u32::MAX).is_none());

    let running = get_running_processes().expect("Toolhelp32 snapshot must succeed");
    assert!(running
        .iter()
        .any(|proc| proc.process_name.eq_ignore_ascii_case(&info.process_name)));
}

// ============================================================================
// gameLibraries.test.js (15 tests) + runtimeGameMatching.test.js (2 tests)
// ============================================================================

#[derive(Default)]
struct MockFs {
    dirs: HashMap<String, Vec<DirEntryInfo>>,
    files: HashMap<String, String>,
    forbid_read_dir: Vec<String>,
}

impl MockFs {
    fn key(path: &str) -> String {
        razerautopollingrate::config::game_metadata::normalize_windows_path(path)
    }

    fn add_dir(&mut self, path: &str, entries: Vec<DirEntryInfo>) {
        self.dirs.insert(Self::key(path), entries);
    }

    fn add_file(&mut self, path: &str, content: &str) {
        self.files.insert(Self::key(path), content.to_string());
    }
}

impl LibraryFs for MockFs {
    fn exists(&self, path: &str) -> bool {
        self.is_dir(path) || self.is_file(path)
    }
    fn is_dir(&self, path: &str) -> bool {
        self.dirs.contains_key(&Self::key(path))
    }
    fn is_file(&self, path: &str) -> bool {
        self.files.contains_key(&Self::key(path))
    }
    fn file_size(&self, path: &str) -> Option<u64> {
        self.files.get(&Self::key(path)).map(|s| s.len() as u64)
    }
    fn read_to_string(&self, path: &str) -> Option<String> {
        self.files.get(&Self::key(path)).cloned()
    }
    fn read_dir(&self, path: &str) -> Option<Vec<DirEntryInfo>> {
        let k = Self::key(path);
        if self.forbid_read_dir.iter().any(|f| f == &k) {
            panic!("Unexpected read_dir into forbidden path: {path}");
        }
        self.dirs.get(&k).cloned()
    }
}

fn dir_entry(name: &str) -> DirEntryInfo {
    DirEntryInfo {
        name: name.to_string(),
        is_dir: true,
        is_file: false,
        size: 0,
    }
}

fn file_entry(name: &str, size: u64) -> DirEntryInfo {
    DirEntryInfo {
        name: name.to_string(),
        is_dir: false,
        is_file: true,
        size,
    }
}

#[test]
fn steam_vdf_and_acf_parsing() {
    let vdf = r#"
    "libraryfolders" {
        "0" { "path" "C:\\Program Files (x86)\\Steam" }
        "1" { "path" "D:\\SteamLibrary" }
    }
    "#;
    assert_eq!(
        parse_steam_library_folders(vdf),
        vec!["c:\\program files (x86)\\steam", "d:\\steamlibrary"]
    );

    let acf = r#"
    "AppState" {
        "name" "Apex Legends"
        "installdir" "Apex Legends"
    }
    "#;
    let m = parse_steam_app_manifest(acf).unwrap();
    assert_eq!(m.name, "Apex Legends");
    assert_eq!(m.installdir, "Apex Legends");
}

#[test]
fn known_libraries_discovered_on_non_system_drives_and_heroic_current_and_legacy() {
    let mut fs = MockFs::default();
    fs.add_dir("E:\\SteamLibrary\\steamapps\\common", vec![]);
    fs.add_dir("D:\\HeroicGames\\Control", vec![]);
    fs.add_file("D:\\HeroicGames\\Control\\Control_DX12.exe", "bin");
    fs.add_dir("F:\\Legendary\\Celeste", vec![]);
    fs.add_file("F:\\Legendary\\Celeste\\Celeste.exe", "bin");

    fs.add_file(
        "C:\\Users\\test\\AppData\\Roaming\\heroic\\legendaryConfig\\legendary\\installed.json",
        r#"{
            "ctrl": { "title": "Control Ultimate Edition", "install_path": "D:\\HeroicGames\\Control", "executable": "Control_DX12.exe", "is_dlc": false },
            "dlc": { "title": "DLC Pack", "install_path": "D:\\HeroicGames\\Control", "is_dlc": true }
        }"#,
    );
    fs.add_file(
        "C:\\Users\\test\\.config\\legendary\\installed.json",
        r#"{
            "celeste": { "title": "Celeste", "install_path": "F:\\Legendary\\Celeste", "executable": "Celeste.exe" }
        }"#,
    );
    fs.forbid_read_dir
        .push(MockFs::key("D:\\HeroicGames\\Control"));
    fs.forbid_read_dir
        .push(MockFs::key("F:\\Legendary\\Celeste"));

    let env = DiscoveryEnv {
        appdata: Some("C:\\Users\\test\\AppData\\Roaming".to_string()),
        userprofile: Some("C:\\Users\\test".to_string()),
        program_files: None,
        program_files_x86: None,
        drive_roots: Some(vec!["C:\\".to_string(), "E:\\".to_string()]),
    };

    let libs = discover_game_libraries(&[], true, &env, &fs);
    assert!(libs.iter().any(|l| l
        .root
        .eq_ignore_ascii_case("E:\\SteamLibrary\\steamapps\\common")));
    let games = scan_library_games(&libs, &fs);
    assert!(games
        .iter()
        .any(|g| g.name == "Control Ultimate Edition" && g.provider == "heroic"));
    assert!(games
        .iter()
        .any(|g| g.name == "Celeste" && g.provider == "heroic"));
    assert!(!games.iter().any(|g| g.name == "DLC Pack"));
}

#[test]
fn library_root_matching_boundary_safety_and_specificity() {
    assert!(is_path_inside_root(
        "D:\\SteamLibrary\\steamapps\\common\\Quake\\quake.exe",
        "d:\\steamlibrary\\steamapps\\common"
    ));
    assert!(!is_path_inside_root(
        "D:\\SteamLibrary2\\game.exe",
        "D:\\SteamLibrary"
    ));

    let libs = vec![
        GameLibrary {
            id: "custom:d:\\games".into(),
            name: "Custom".into(),
            provider: "custom".into(),
            root: "D:\\Games".into(),
            custom: true,
            steamapps_dir: None,
            direct_game: None,
        },
        GameLibrary {
            id: "steam:d:\\games\\steam\\steamapps\\common".into(),
            name: "Steam".into(),
            provider: "steam".into(),
            root: "D:\\Games\\Steam\\steamapps\\common".into(),
            custom: false,
            steamapps_dir: None,
            direct_game: None,
        },
    ];
    let matched = game_for_executable(
        "D:\\Games\\Steam\\steamapps\\common\\Quake\\rerelease\\Quake_x64.exe",
        &libs,
    )
    .unwrap();
    assert_eq!(matched.provider, "steam");
    assert_eq!(matched.name, "Quake");
    assert_eq!(matched.process_name, "Quake_x64.exe");

    // Runtime matching ignores launchers/helpers on known providers, permits them on custom
    assert!(game_for_executable(
        "D:\\Games\\Steam\\steamapps\\common\\Apex\\ApexLauncher.exe",
        &libs
    )
    .is_none());
    assert!(game_for_executable(
        "D:\\Games\\Steam\\steamapps\\common\\Apex\\crashmsg.exe",
        &libs
    )
    .is_none());
    let custom_launcher =
        game_for_executable("D:\\Games\\Community Client\\MyLauncher.exe", &libs).unwrap();
    assert_eq!(custom_launcher.name, "Community Client");
    assert_eq!(custom_launcher.process_name, "MyLauncher.exe");
}

#[test]
fn executable_scoring_ignores_helpers_prefers_rerelease_non_launcher_and_root_first_bfs() {
    // 1. Apex: r5apex_dx12.exe beats crashmsg.exe
    let mut fs1 = MockFs::default();
    fs1.add_dir(
        "D:\\Apex",
        vec![
            file_entry("crashmsg.exe", 8_000_000),
            file_entry("r5apex_dx12.exe", 80_000_000),
        ],
    );
    assert_eq!(
        find_likely_executable("D:\\Apex", "Apex Legends", &fs1, DEFAULT_MAX_DEPTH, 1500)
            .as_deref(),
        Some("D:\\Apex\\r5apex_dx12.exe")
    );

    // 2. Quake: rerelease beats legacy root binary
    let mut fs2 = MockFs::default();
    fs2.add_dir(
        "D:\\Quake",
        vec![file_entry("quake.exe", 20_000_000), dir_entry("rerelease")],
    );
    fs2.add_dir(
        "D:\\Quake\\rerelease",
        vec![file_entry("quake_x64_steam.exe", 20_000_000)],
    );
    assert_eq!(
        find_likely_executable("D:\\Quake", "Quake", &fs2, DEFAULT_MAX_DEPTH, 1500).as_deref(),
        Some("D:\\Quake\\rerelease\\quake_x64_steam.exe")
    );
    assert_eq!(
        get_friendly_game_name_from_executable("D:\\Quake\\rerelease\\quake_x64_steam.exe"),
        "Quake"
    );

    // 3. Non-launcher beats larger launcher
    let mut fs3 = MockFs::default();
    fs3.add_dir(
        "D:\\Apex",
        vec![
            file_entry("ApexLauncher.exe", 500_000_000),
            file_entry("r5apex_dx12.exe", 10_000_000),
        ],
    );
    assert_eq!(
        find_likely_executable("D:\\Apex", "Apex Legends", &fs3, DEFAULT_MAX_DEPTH, 1500)
            .as_deref(),
        Some("D:\\Apex\\r5apex_dx12.exe")
    );

    // 4. Root-first BFS finds ExampleGame.exe before huge subdir consumes budget
    let mut fs4 = MockFs::default();
    fs4.add_dir(
        "D:\\Game",
        vec![
            dir_entry("A-Huge-Assets"),
            file_entry("ExampleGame.exe", 5_000_000),
        ],
    );
    let bins = (0..100)
        .map(|i| file_entry(&format!("a{i}.bin"), 1024))
        .collect();
    fs4.add_dir("D:\\Game\\A-Huge-Assets", bins);
    assert_eq!(
        find_likely_executable("D:\\Game", "ExampleGame", &fs4, DEFAULT_MAX_DEPTH, 3).as_deref(),
        Some("D:\\Game\\ExampleGame.exe")
    );
}

#[test]
fn provider_launcher_folders_skipped_without_descending_while_custom_remains_permissive() {
    let mut fs = MockFs::default();
    fs.add_dir("C:\\XboxGames", vec![dir_entry("Minecraft Launcher")]);
    fs.forbid_read_dir
        .push(MockFs::key("C:\\XboxGames\\Minecraft Launcher"));
    fs.add_dir("D:\\Custom", vec![dir_entry("Custom Client")]);
    fs.add_dir(
        "D:\\Custom\\Custom Client",
        vec![file_entry("clientgame.exe", 10_000_000)],
    );

    let libs = vec![
        GameLibrary {
            id: "xbox:c:\\xboxgames".into(),
            name: "Xbox".into(),
            provider: "xbox".into(),
            root: "C:\\XboxGames".into(),
            custom: false,
            steamapps_dir: None,
            direct_game: None,
        },
        GameLibrary {
            id: "custom:d:\\custom".into(),
            name: "Custom".into(),
            provider: "custom".into(),
            root: "D:\\Custom".into(),
            custom: true,
            steamapps_dir: None,
            direct_game: None,
        },
    ];
    let games = scan_library_games(&libs, &fs);
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].name, "Custom Client");
}

// ============================================================================
// gameActivity.test.js (4 tests)
// ============================================================================

#[test]
fn game_activity_distinguishes_exact_steam_ea_ambiguous_hidden_and_unrelated() {
    let steam = ActivityCardRef {
        id: "steam:1172470",
        executable_path: Some("D:\\Steam\\Apex\\r5apex_dx12.exe"),
        process_name: Some("r5apex_dx12.exe"),
        hidden: false,
    };
    let ea = ActivityCardRef {
        id: "ea:apex",
        executable_path: Some("D:\\EA\\Apex\\r5apex_dx12.exe"),
        process_name: Some("r5apex_dx12.exe"),
        hidden: false,
    };
    let both = [steam.clone(), ea.clone()];

    // Exact Steam match highlights only Steam
    let rt_steam = ActivityRuntimeRef {
        enabled: true,
        matched_process: Some("D:\\Steam\\Apex\\r5apex_dx12.exe"),
        matched_executable_path: Some("D:\\Steam\\Apex\\r5apex_dx12.exe"),
        matched_process_name: Some("r5apex_dx12.exe"),
        game_id: None,
    };
    assert_eq!(
        get_game_activity(&steam, &rt_steam, &both),
        GameActivityState::Active
    );
    assert_eq!(
        get_game_activity(&ea, &rt_steam, &both),
        GameActivityState::Inactive
    );

    // Pathless match with 2 distinct copies -> both Ambiguous
    let rt_pathless = ActivityRuntimeRef {
        enabled: true,
        matched_process: Some("r5apex_dx12.exe"),
        matched_executable_path: None,
        matched_process_name: Some("r5apex_dx12.exe"),
        game_id: None,
    };
    assert_eq!(
        get_game_activity(&steam, &rt_pathless, &both),
        GameActivityState::Ambiguous
    );
    assert_eq!(
        get_game_activity(&ea, &rt_pathless, &both),
        GameActivityState::Ambiguous
    );
    // Single copy -> Active
    assert_eq!(
        get_game_activity(&steam, &rt_pathless, std::slice::from_ref(&steam)),
        GameActivityState::Active
    );

    // Unrelated path -> Inactive
    let rt_other = ActivityRuntimeRef {
        enabled: true,
        matched_process: Some("r5apex_dx12.exe"),
        matched_executable_path: Some("D:\\Other\\r5apex_dx12.exe"),
        matched_process_name: Some("r5apex_dx12.exe"),
        game_id: None,
    };
    assert_eq!(
        get_game_activity(&steam, &rt_other, &both),
        GameActivityState::Inactive
    );

    // Hidden / disabled -> Inactive
    let mut hidden_steam = steam.clone();
    hidden_steam.hidden = true;
    assert_eq!(
        get_game_activity(&hidden_steam, &rt_steam, &both),
        GameActivityState::Inactive
    );
    let mut disabled = rt_steam.clone();
    disabled.enabled = false;
    assert_eq!(
        get_game_activity(&steam, &disabled, &both),
        GameActivityState::Inactive
    );
}

#[test]
fn foreground_miss_cache_reports_miss_grace_state_accurately() {
    let mut cache = ForegroundMissCache::with_grace_ms(5000);
    assert!(!cache.is_in_miss_grace());

    let apex = ProcessInfo::new("r5apex_dx12.exe", Some("C:\\Apex\\r5apex_dx12.exe".into()));
    assert_eq!(cache.update(Some(apex.clone()), 1000), Some(apex.clone()));
    assert!(!cache.is_in_miss_grace());

    // Transient None enters miss grace and preserves previous process
    assert_eq!(cache.update(None, 2000), Some(apex.clone()));
    assert!(cache.is_in_miss_grace());

    // Still in miss grace before 5000 ms elapsed
    assert_eq!(cache.update(None, 6999), Some(apex.clone()));
    assert!(cache.is_in_miss_grace());

    // After grace expires, cache clears and leaves miss grace
    assert_eq!(cache.update(None, 7000), None);
    assert!(!cache.is_in_miss_grace());

    // Re-enter miss grace, then recover immediately on a new foreground window
    assert_eq!(cache.update(Some(apex.clone()), 8000), Some(apex));
    assert!(cache.update(None, 8100).is_some());
    assert!(cache.is_in_miss_grace());
    let edge = ProcessInfo::new("msedge.exe", Some("C:\\Edge\\msedge.exe".into()));
    assert_eq!(cache.update(Some(edge.clone()), 8200), Some(edge));
    assert!(!cache.is_in_miss_grace());

    // clear() resets miss grace
    assert!(cache.update(None, 8300).is_some());
    assert!(cache.is_in_miss_grace());
    cache.clear();
    assert!(!cache.is_in_miss_grace());
}

#[test]
fn foreground_observation_certainty_requires_matching_resolved_hwnd() {
    // Exact EVENT_SYSTEM_FOREGROUND HWND match with clean resolution -> certain (no settle timer)
    assert!(is_foreground_observation_certain(
        0x1234,
        Some(0x1234),
        true
    ));
    // Mismatched HWND during fullscreen transition -> uncertain (schedule settle check)
    assert!(!is_foreground_observation_certain(
        0x1234,
        Some(0x5678),
        true
    ));
    // Non-EVENT_SYSTEM_FOREGROUND event (expected_fg_hwnd = None) -> uncertain
    assert!(!is_foreground_observation_certain(0x1234, None, true));
    assert!(!is_foreground_observation_certain(0x1234, Some(0), true));
    // Unresolved or null actual foreground HWND -> uncertain
    assert!(!is_foreground_observation_certain(
        0x1234,
        Some(0x1234),
        false
    ));
    assert!(!is_foreground_observation_certain(0, Some(0x1234), true));
}
