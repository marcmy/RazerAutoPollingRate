use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::game_metadata::{is_path_inside_root, normalize_windows_path};
use crate::config::rules::{normalize_executable_path, win32_basename};

pub const DEFAULT_MAX_DEPTH: usize = 3;
pub const DEFAULT_MAX_VISITED: usize = 1500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntryInfo {
    pub name: String,
    pub is_dir: bool,
    pub is_file: bool,
    pub size: u64,
}

/// Injectable filesystem abstraction so all game library discovery/scoring tests run cleanly
/// against virtual fixtures without touching the real disk.
pub trait LibraryFs {
    fn exists(&self, path: &str) -> bool;
    fn is_dir(&self, path: &str) -> bool;
    fn is_file(&self, path: &str) -> bool;
    fn file_size(&self, path: &str) -> Option<u64>;
    fn read_to_string(&self, path: &str) -> Option<String>;
    fn read_dir(&self, path: &str) -> Option<Vec<DirEntryInfo>>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RealLibraryFs;

impl LibraryFs for RealLibraryFs {
    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }
    fn is_dir(&self, path: &str) -> bool {
        Path::new(path).is_dir()
    }
    fn is_file(&self, path: &str) -> bool {
        Path::new(path).is_file()
    }
    fn file_size(&self, path: &str) -> Option<u64> {
        fs::metadata(path).ok().map(|m| m.len())
    }
    fn read_to_string(&self, path: &str) -> Option<String> {
        fs::read_to_string(path).ok()
    }
    fn read_dir(&self, path: &str) -> Option<Vec<DirEntryInfo>> {
        let rd = fs::read_dir(path).ok()?;
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let size = if ft.is_file() {
                entry.metadata().ok().map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            out.push(DirEntryInfo {
                name,
                is_dir: ft.is_dir(),
                is_file: ft.is_file(),
                size,
            });
        }
        Some(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectGameSpec {
    pub name: String,
    pub game_root: String,
    pub executable_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameLibrary {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub root: String,
    pub custom: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steamapps_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct_game: Option<DirectGameSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredGame {
    pub id: String,
    pub name: String,
    pub source: String,
    pub provider: String,
    pub game_root: String,
    pub executable_path: String,
    pub process_name: String,
    pub auto_detected: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DiscoveryEnv {
    pub appdata: Option<String>,
    pub userprofile: Option<String>,
    pub program_files: Option<String>,
    pub program_files_x86: Option<String>,
    pub drive_roots: Option<Vec<String>>,
}

impl DiscoveryEnv {
    pub fn from_system() -> Self {
        Self {
            appdata: std::env::var("APPDATA").ok(),
            userprofile: std::env::var("USERPROFILE").ok(),
            program_files: std::env::var("ProgramFiles").ok(),
            program_files_x86: std::env::var("ProgramFiles(x86)").ok(),
            drive_roots: None,
        }
    }
}

pub fn win32_join(base: &str, part: &str) -> String {
    let b = base.trim_end_matches(['\\', '/']);
    let p = part.trim_start_matches(['\\', '/']);
    if b.is_empty() {
        p.replace('/', "\\")
    } else if p.is_empty() {
        b.replace('/', "\\")
    } else {
        format!("{}\\{}", b.replace('/', "\\"), p.replace('/', "\\"))
    }
}

pub fn win32_dirname(path: &str) -> String {
    let normalized = path.trim().replace('/', "\\");
    let trimmed = normalized.trim_end_matches('\\');
    match trimmed.rfind('\\') {
        Some(idx) if idx > 2 => trimmed[..idx].to_string(),
        Some(2) => trimmed[..3].to_string(),
        _ => String::new(),
    }
}

pub fn parse_steam_library_folders(vdf_content: &str) -> Vec<String> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for line in vdf_content.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(pos) = lower.find("\"path\"") {
            let after_key = &trimmed[pos + 6..];
            if let Some(first_q) = after_key.find('"') {
                let after_first = &after_key[first_q + 1..];
                if let Some(second_q) = after_first.find('"') {
                    let raw = &after_first[..second_q];
                    let unescaped = raw.replace("\\\\", "\\");
                    let norm = normalize_windows_path(&unescaped);
                    if !norm.is_empty() && seen.insert(norm.clone()) {
                        results.push(norm);
                    }
                }
            }
        }
    }
    results
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamManifest {
    pub name: String,
    pub installdir: String,
}

pub fn parse_steam_app_manifest(acf_content: &str) -> Option<SteamManifest> {
    let mut name = None;
    let mut installdir = None;
    for line in acf_content.lines() {
        let trimmed = line.trim();
        if let Some((k, v)) = parse_vdf_kv(trimmed) {
            if k.eq_ignore_ascii_case("name") {
                name = Some(v);
            } else if k.eq_ignore_ascii_case("installdir") {
                installdir = Some(v);
            }
        }
    }
    Some(SteamManifest {
        name: name?,
        installdir: installdir?,
    })
}

fn parse_vdf_kv(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix('"')?;
    let k_end = rest.find('"')?;
    let key = rest[..k_end].to_string();
    let after_k = rest[k_end + 1..].trim();
    let val_rest = after_k.strip_prefix('"')?;
    let v_end = val_rest.find('"')?;
    let value = val_rest[..v_end].replace("\\\\", "\\");
    Some((key, value))
}

fn is_non_game_folder(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "launcher"
            | "launchers"
            | "riot client"
            | "social club"
            | "redistributables"
            | "support"
            | "tool"
            | "tools"
    )
}

fn is_provider_utility_game_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "launcher" || tok == "client")
}

fn is_helper_directory(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "_commonredist"
            | "redist"
            | "redistributables"
            | "support"
            | "installer"
            | "installers"
            | "uninstall"
            | "uninstaller"
            | "crash"
            | "crashmsg"
            | "crashpad"
            | "crashreporter"
            | "crashhandler"
            | "crashsender"
            | "easyanticheat"
            | "battleye"
    )
}

pub fn is_helper_executable(filename: &str) -> bool {
    let stem = filename
        .trim()
        .to_ascii_lowercase()
        .strip_suffix(".exe")
        .unwrap_or(filename)
        .to_ascii_lowercase();
    let helper_terms = [
        "unins",
        "uninstall",
        "setup",
        "installer",
        "crashmsg",
        "crashpad",
        "crashreporter",
        "crashhandler",
        "crashsender",
        "crash",
        "reporter",
        "report",
        "easyanticheat",
        "eac",
        "battleye",
        "beservice",
        "vc_redist",
        "vcredist",
        "dxsetup",
        "dotnet",
        "ue4prereq",
        "ue5prereq",
        "cefprocess",
        "helper",
        "updater",
        "update",
    ];
    for term in helper_terms {
        if stem == term || stem.ends_with(term) || contains_word_boundary(&stem, term) {
            return true;
        }
    }
    false
}

fn contains_word_boundary(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(idx) = haystack[start..].find(needle) {
        let abs = start + idx;
        let end = abs + needle.len();
        let left_ok = abs == 0 || !haystack.as_bytes()[abs - 1].is_ascii_alphanumeric();
        let right_ok = end == haystack.len() || !haystack.as_bytes()[end].is_ascii_alphanumeric();
        if right_ok && (left_ok || needle.starts_with("crash") || needle.starts_with("unins")) {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn is_launcher_executable(filename: &str) -> bool {
    filename.to_ascii_lowercase().contains("launcher")
}

fn subdir_priority(name: &str) -> i32 {
    match name.trim().to_ascii_lowercase().as_str() {
        "rerelease" | "remaster" | "remastered" | "enhanced" => 100,
        "binaries" | "bin" => 80,
        "win64" | "x64" | "game" => 60,
        _ => 0,
    }
}

fn is_generic_subfolder(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "win64"
            | "win32"
            | "x64"
            | "x86"
            | "binaries"
            | "bin"
            | "rerelease"
            | "release"
            | "remaster"
            | "remastered"
            | "enhanced"
    )
}

pub fn get_friendly_game_name_from_executable(target: &str) -> String {
    let trimmed = target.trim().trim_matches('"');
    let replaced = trimmed.replace('/', "\\");
    if replaced.len() >= 3 && replaced.as_bytes()[1] == b':' {
        let mut dir = win32_dirname(&replaced);
        while !dir.is_empty() && dir.len() > 3 {
            let folder = win32_basename(&dir);
            if !folder.is_empty() && !is_generic_subfolder(folder) {
                return folder.to_string();
            }
            let next = win32_dirname(&dir);
            if next == dir {
                break;
            }
            dir = next;
        }
    }
    let base = win32_basename(&replaced);
    if base.to_ascii_lowercase().ends_with(".exe") && base.len() > 4 {
        base[..base.len() - 4].to_string()
    } else {
        base.to_string()
    }
}

fn strip_noise_tokens(input: &str) -> String {
    let noise = [
        "x64", "x86", "win64", "win32", "shipping", "release", "launcher", "steam", "gog", "epic",
        "dx11", "dx12", "d3d11", "d3d12", "vulkan",
    ];
    let lower = input.to_ascii_lowercase();
    let mut parts: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty() && !noise.contains(s))
        .collect();
    if parts.is_empty() {
        parts = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect();
    }
    parts.concat()
}

fn executable_score(exe_path: &str, game_name: &str, depth: usize, size: u64) -> f64 {
    let filename = win32_basename(exe_path);
    let stem = filename
        .strip_suffix(".exe")
        .or_else(|| filename.strip_suffix(".EXE"))
        .unwrap_or_else(|| {
            if filename.len() > 4 && filename.to_ascii_lowercase().ends_with(".exe") {
                &filename[..filename.len() - 4]
            } else {
                filename
            }
        });

    let mut score = (35isize - (depth as isize) * 8).max(0) as f64;

    let norm_game = strip_noise_tokens(game_name);
    let norm_exe = strip_noise_tokens(stem);

    if !norm_game.is_empty() && !norm_exe.is_empty() {
        if norm_exe == norm_game {
            score += 160.0;
        } else if norm_exe.contains(&norm_game) || norm_game.contains(&norm_exe) {
            score += 80.0;
        }
    }

    let stop_words = [
        "game",
        "games",
        "edition",
        "deluxe",
        "ultimate",
        "complete",
        "collection",
        "remastered",
        "enhanced",
        "launcher",
        "windows",
        "microsoft",
    ];
    let lower_game_name = game_name.to_ascii_lowercase();
    let longest_token = lower_game_name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 4 && !stop_words.contains(t))
        .filter(|t| norm_exe.contains(t))
        .max_by_key(|t| t.len());
    if let Some(tok) = longest_token {
        score += 70.0 + ((tok.len() * 3).min(30) as f64);
    }

    let lower_path = exe_path.replace('/', "\\").to_ascii_lowercase();
    if lower_path.contains("\\binaries\\win64\\") {
        score += 24.0;
    }
    if lower_path.contains("\\rerelease\\")
        || lower_path.contains("\\remaster\\")
        || lower_path.contains("\\remastered\\")
        || lower_path.contains("\\enhanced\\")
    {
        score += 120.0;
    }

    if is_launcher_executable(filename) {
        score -= 18.0;
    }
    if is_helper_executable(filename) {
        score -= 400.0;
    }

    let size_bonus = ((size.max(1) as f64).log2() * 1.5).min(40.0);
    score += size_bonus;
    score
}

#[derive(Debug, Clone)]
struct CandidateExe {
    path: String,
    score: f64,
}

pub fn find_likely_executable(
    root: &str,
    game_name: &str,
    fs_impl: &dyn LibraryFs,
    max_depth: usize,
    max_visited: usize,
) -> Option<String> {
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    queue.push_back((root.to_string(), 0));

    let mut visited = 0usize;
    let mut regular_candidates: Vec<CandidateExe> = Vec::new();
    let mut launcher_candidates: Vec<CandidateExe> = Vec::new();

    while let Some((dir, depth)) = queue.pop_front() {
        if visited >= max_visited {
            break;
        }
        let Some(entries) = fs_impl.read_dir(&dir) else {
            continue;
        };

        let mut files = Vec::new();
        let mut subdirs = Vec::new();
        for entry in entries {
            if entry.is_file {
                files.push(entry);
            } else if entry.is_dir {
                subdirs.push(entry);
            }
        }

        // Root-first: inspect executables in the current directory before consuming budget on subdirs.
        files.sort_by_key(|a| a.name.to_ascii_lowercase());
        for file in files {
            if visited >= max_visited {
                break;
            }
            if !file.name.to_ascii_lowercase().ends_with(".exe") {
                continue;
            }
            visited += 1;
            if is_helper_executable(&file.name) {
                continue;
            }
            let full_path = win32_join(&dir, &file.name);
            let score = executable_score(&full_path, game_name, depth, file.size);
            let candidate = CandidateExe {
                path: full_path,
                score,
            };
            if is_launcher_executable(&file.name) {
                launcher_candidates.push(candidate);
            } else {
                regular_candidates.push(candidate);
            }
        }

        if depth < max_depth && visited < max_visited {
            subdirs.sort_by(|a, b| {
                subdir_priority(&b.name)
                    .cmp(&subdir_priority(&a.name))
                    .then_with(|| {
                        a.name
                            .to_ascii_lowercase()
                            .cmp(&b.name.to_ascii_lowercase())
                    })
            });
            for sub in subdirs {
                if is_helper_directory(&sub.name) {
                    continue;
                }
                queue.push_back((win32_join(&dir, &sub.name), depth + 1));
            }
        }
    }

    let pool = if !regular_candidates.is_empty() {
        &mut regular_candidates
    } else {
        &mut launcher_candidates
    };
    pool.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.path
                    .to_ascii_lowercase()
                    .cmp(&b.path.to_ascii_lowercase())
            })
    });
    pool.first().map(|c| c.path.clone())
}

fn existing_drive_roots(env: &DiscoveryEnv, fs_impl: &dyn LibraryFs) -> Vec<String> {
    if let Some(drives) = &env.drive_roots {
        return drives.clone();
    }
    let mut roots = Vec::new();
    for letter in b'C'..=b'Z' {
        let drive = format!("{}:\\", letter as char);
        if fs_impl.is_dir(&drive) {
            roots.push(drive);
        }
    }
    roots
}

fn push_unique_library(
    libraries: &mut Vec<GameLibrary>,
    seen: &mut HashSet<String>,
    lib: GameLibrary,
) {
    let key = normalize_windows_path(&lib.root);
    if !key.is_empty() && seen.insert(key) {
        libraries.push(lib);
    }
}

fn discover_heroic_libraries(
    env: &DiscoveryEnv,
    fs_impl: &dyn LibraryFs,
    libraries: &mut Vec<GameLibrary>,
    seen: &mut HashSet<String>,
) {
    let mut config_files = Vec::new();
    if let Some(appdata) = &env.appdata {
        config_files.push(win32_join(
            appdata,
            "heroic\\legendaryConfig\\legendary\\installed.json",
        ));
    }
    if let Some(profile) = &env.userprofile {
        config_files.push(win32_join(profile, ".config\\legendary\\installed.json"));
    }

    for cfg_path in config_files {
        let Some(raw) = fs_impl.read_to_string(&cfg_path) else {
            continue;
        };
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        for (_key, val) in map {
            let Some(obj) = val.as_object() else {
                continue;
            };
            if obj.get("is_dlc").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(plat) = obj.get("platform").and_then(Value::as_str) {
                let p = plat.trim().to_ascii_lowercase();
                if !p.is_empty() && p != "windows" && p != "win32" {
                    continue;
                }
            }
            let Some(install_path) = obj
                .get("install_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !fs_impl.is_dir(install_path) {
                continue;
            }
            let title = obj
                .get("title")
                .or_else(|| obj.get("app_title"))
                .or_else(|| obj.get("app_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| win32_basename(install_path).to_string());

            let explicit_exe = obj
                .get("executable")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|rel| {
                    if rel.len() >= 3 && rel.as_bytes()[1] == b':' {
                        rel.replace('/', "\\")
                    } else {
                        win32_join(install_path, rel)
                    }
                })
                .filter(|p| fs_impl.is_file(p));

            let norm_root = normalize_windows_path(install_path);
            push_unique_library(
                libraries,
                seen,
                GameLibrary {
                    id: format!("heroic:{norm_root}"),
                    name: "Heroic".to_string(),
                    provider: "heroic".to_string(),
                    root: install_path.replace('/', "\\"),
                    custom: false,
                    steamapps_dir: None,
                    direct_game: Some(DirectGameSpec {
                        name: title,
                        game_root: install_path.replace('/', "\\"),
                        executable_path: explicit_exe,
                    }),
                },
            );
        }
    }
}

pub fn discover_game_libraries(
    custom_folders: &[String],
    include_known: bool,
    env: &DiscoveryEnv,
    fs_impl: &dyn LibraryFs,
) -> Vec<GameLibrary> {
    let mut libraries = Vec::new();
    let mut seen = HashSet::new();

    if include_known {
        discover_heroic_libraries(env, fs_impl, &mut libraries, &mut seen);

        let drives = existing_drive_roots(env, fs_impl);
        let mut steam_roots = Vec::new();
        if let Some(pf86) = &env.program_files_x86 {
            steam_roots.push(win32_join(pf86, "Steam"));
        }
        if let Some(pf) = &env.program_files {
            steam_roots.push(win32_join(pf, "Steam"));
        }
        for drive in &drives {
            steam_roots.push(win32_join(drive, "Steam"));
        }

        let add_steam_root =
            |steam_base: &str, libs: &mut Vec<GameLibrary>, seen: &mut HashSet<String>| {
                let steamapps = win32_join(steam_base, "steamapps");
                let common = win32_join(&steamapps, "common");
                if fs_impl.is_dir(&common) {
                    let norm = normalize_windows_path(&common);
                    push_unique_library(
                        libs,
                        seen,
                        GameLibrary {
                            id: format!("steam:{norm}"),
                            name: "Steam".to_string(),
                            provider: "steam".to_string(),
                            root: common,
                            custom: false,
                            steamapps_dir: Some(steamapps),
                            direct_game: None,
                        },
                    );
                }
            };

        for steam_root in steam_roots {
            if !fs_impl.is_dir(&steam_root) {
                continue;
            }
            add_steam_root(&steam_root, &mut libraries, &mut seen);
            let vdf_path = win32_join(&steam_root, "steamapps\\libraryfolders.vdf");
            if let Some(vdf) = fs_impl.read_to_string(&vdf_path) {
                for folder in parse_steam_library_folders(&vdf) {
                    add_steam_root(&folder, &mut libraries, &mut seen);
                }
            }
        }

        for drive in &drives {
            let steam_lib = win32_join(drive, "SteamLibrary");
            add_steam_root(&steam_lib, &mut libraries, &mut seen);
        }

        let per_drive_providers = [
            ("xbox", "Xbox", "XboxGames"),
            ("epic", "Epic Games", "Epic Games"),
            ("ea", "EA app", "EA Games"),
            ("gog", "GOG Galaxy", "GOG Games"),
            ("riot", "Riot Games", "Riot Games"),
            ("amazon", "Amazon Games", "Amazon Games"),
        ];
        for drive in &drives {
            for (provider, name, rel) in per_drive_providers {
                let root = win32_join(drive, rel);
                if fs_impl.is_dir(&root) {
                    let norm = normalize_windows_path(&root);
                    push_unique_library(
                        &mut libraries,
                        &mut seen,
                        GameLibrary {
                            id: format!("{provider}:{norm}"),
                            name: name.to_string(),
                            provider: provider.to_string(),
                            root,
                            custom: false,
                            steamapps_dir: None,
                            direct_game: None,
                        },
                    );
                }
            }
        }

        let mut fixed_candidates: Vec<(&str, &str, String)> = Vec::new();
        if let Some(pf) = &env.program_files {
            fixed_candidates.push(("epic", "Epic Games", win32_join(pf, "Epic Games")));
            fixed_candidates.push(("ea", "EA app", win32_join(pf, "EA Games")));
            fixed_candidates.push((
                "ubisoft",
                "Ubisoft Connect",
                win32_join(pf, "Ubisoft\\Ubisoft Game Launcher\\games"),
            ));
            fixed_candidates.push((
                "rockstar",
                "Rockstar Games",
                win32_join(pf, "Rockstar Games"),
            ));
            fixed_candidates.push(("hoyoplay", "HoYoPlay", win32_join(pf, "HoYoPlay\\games")));
        }
        if let Some(pf86) = &env.program_files_x86 {
            fixed_candidates.push((
                "ubisoft",
                "Ubisoft Connect",
                win32_join(pf86, "Ubisoft\\Ubisoft Game Launcher\\games"),
            ));
            fixed_candidates.push((
                "rockstar",
                "Rockstar Games",
                win32_join(pf86, "Rockstar Games"),
            ));
            fixed_candidates.push(("hoyoplay", "HoYoPlay", win32_join(pf86, "HoYoPlay\\games")));
        }
        if let Some(appdata) = &env.appdata {
            fixed_candidates.push(("itch", "itch.io", win32_join(appdata, "itch\\apps")));
        }
        for (provider, name, root) in fixed_candidates {
            if fs_impl.is_dir(&root) {
                let norm = normalize_windows_path(&root);
                push_unique_library(
                    &mut libraries,
                    &mut seen,
                    GameLibrary {
                        id: format!("{provider}:{norm}"),
                        name: name.to_string(),
                        provider: provider.to_string(),
                        root,
                        custom: false,
                        steamapps_dir: None,
                        direct_game: None,
                    },
                );
            }
        }
    }

    for folder in custom_folders {
        let trimmed = folder.trim();
        if trimmed.is_empty() || !fs_impl.is_dir(trimmed) {
            continue;
        }
        let norm = normalize_windows_path(trimmed);
        push_unique_library(
            &mut libraries,
            &mut seen,
            GameLibrary {
                id: format!("custom:{norm}"),
                name: "Custom".to_string(),
                provider: "custom".to_string(),
                root: trimmed.replace('/', "\\"),
                custom: true,
                steamapps_dir: None,
                direct_game: None,
            },
        );
    }

    libraries
}

fn load_steam_manifest_names(
    steamapps_dir: &str,
    fs_impl: &dyn LibraryFs,
) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(entries) = fs_impl.read_dir(steamapps_dir) else {
        return map;
    };
    for entry in entries {
        if !entry.is_file {
            continue;
        }
        let lower = entry.name.to_ascii_lowercase();
        if !lower.starts_with("appmanifest_") || !lower.ends_with(".acf") {
            continue;
        }
        let full = win32_join(steamapps_dir, &entry.name);
        if let Some(content) = fs_impl.read_to_string(&full) {
            if let Some(manifest) = parse_steam_app_manifest(&content) {
                map.insert(manifest.installdir.to_ascii_lowercase(), manifest.name);
            }
        }
    }
    map
}

pub fn scan_library_games(
    libraries: &[GameLibrary],
    fs_impl: &dyn LibraryFs,
) -> Vec<DiscoveredGame> {
    let mut games = Vec::new();
    let mut seen_exes = HashSet::new();

    for library in libraries {
        if let Some(direct) = &library.direct_game {
            let exe = direct.executable_path.clone().or_else(|| {
                find_likely_executable(
                    &direct.game_root,
                    &direct.name,
                    fs_impl,
                    DEFAULT_MAX_DEPTH,
                    DEFAULT_MAX_VISITED,
                )
            });
            if let Some(exe_path) = exe {
                let key = normalize_executable_path(&exe_path);
                if seen_exes.insert(key) {
                    games.push(DiscoveredGame {
                        id: normalize_windows_path(&direct.game_root),
                        name: direct.name.clone(),
                        source: library.name.clone(),
                        provider: library.provider.clone(),
                        game_root: direct.game_root.clone(),
                        process_name: win32_basename(&exe_path).to_string(),
                        executable_path: exe_path,
                        auto_detected: true,
                    });
                }
            }
            continue;
        }

        let steam_names = library
            .steamapps_dir
            .as_deref()
            .map(|dir| load_steam_manifest_names(dir, fs_impl))
            .unwrap_or_default();

        let mut added_from_library = 0usize;
        if let Some(children) = fs_impl.read_dir(&library.root) {
            for child in children {
                if !child.is_dir {
                    continue;
                }
                if is_non_game_folder(&child.name) {
                    continue;
                }
                let game_name = steam_names
                    .get(&child.name.to_ascii_lowercase())
                    .cloned()
                    .unwrap_or_else(|| child.name.clone());

                if !library.custom && is_provider_utility_game_name(&game_name) {
                    continue;
                }

                let game_root = win32_join(&library.root, &child.name);
                if let Some(exe_path) = find_likely_executable(
                    &game_root,
                    &game_name,
                    fs_impl,
                    DEFAULT_MAX_DEPTH,
                    DEFAULT_MAX_VISITED,
                ) {
                    let key = normalize_executable_path(&exe_path);
                    if seen_exes.insert(key) {
                        games.push(DiscoveredGame {
                            id: normalize_windows_path(&game_root),
                            name: game_name,
                            source: library.name.clone(),
                            provider: library.provider.clone(),
                            game_root,
                            process_name: win32_basename(&exe_path).to_string(),
                            executable_path: exe_path,
                            auto_detected: true,
                        });
                        added_from_library += 1;
                    }
                }
            }
        }

        if library.custom && added_from_library == 0 {
            let root_name = win32_basename(&library.root).to_string();
            if let Some(exe_path) = find_likely_executable(
                &library.root,
                &root_name,
                fs_impl,
                DEFAULT_MAX_DEPTH,
                DEFAULT_MAX_VISITED,
            ) {
                let key = normalize_executable_path(&exe_path);
                if seen_exes.insert(key) {
                    games.push(DiscoveredGame {
                        id: normalize_windows_path(&library.root),
                        name: root_name,
                        source: library.name.clone(),
                        provider: library.provider.clone(),
                        game_root: library.root.clone(),
                        process_name: win32_basename(&exe_path).to_string(),
                        executable_path: exe_path,
                        auto_detected: true,
                    });
                }
            }
        }
    }

    games
}

pub fn game_for_executable(
    executable_path: &str,
    libraries: &[GameLibrary],
) -> Option<DiscoveredGame> {
    let norm_exe = normalize_executable_path(executable_path);
    let process_name = win32_basename(executable_path).to_string();

    // Most specific (longest) library root wins.
    let best_lib = libraries
        .iter()
        .filter(|lib| is_path_inside_root(&norm_exe, &lib.root))
        .max_by_key(|lib| normalize_windows_path(&lib.root).len())?;

    if !best_lib.custom
        && (is_helper_executable(&process_name) || is_launcher_executable(&process_name))
    {
        return None;
    }

    if let Some(direct) = &best_lib.direct_game {
        return Some(DiscoveredGame {
            id: normalize_windows_path(&direct.game_root),
            name: direct.name.clone(),
            source: best_lib.name.clone(),
            provider: best_lib.provider.clone(),
            game_root: direct.game_root.clone(),
            executable_path: executable_path.replace('/', "\\"),
            process_name,
            auto_detected: true,
        });
    }

    let root_norm = normalize_windows_path(&best_lib.root);
    let exe_clean = executable_path.trim().replace('/', "\\");
    let rel_start = if root_norm.ends_with('\\') {
        root_norm.len()
    } else {
        root_norm.len() + 1
    };
    let rel = if exe_clean.len() > rel_start {
        &exe_clean[rel_start..]
    } else {
        ""
    };
    let mut segments = rel.split('\\').filter(|s| !s.is_empty());
    let first_seg = segments.next();
    let has_nested = segments.next().is_some();

    let (game_root, name) = match first_seg {
        Some(folder) if has_nested => {
            if !best_lib.custom
                && (is_non_game_folder(folder) || is_provider_utility_game_name(folder))
            {
                return None;
            }
            (win32_join(&best_lib.root, folder), folder.to_string())
        }
        _ => (
            best_lib.root.clone(),
            get_friendly_game_name_from_executable(&exe_clean),
        ),
    };

    Some(DiscoveredGame {
        id: normalize_windows_path(&game_root),
        name,
        source: best_lib.name.clone(),
        provider: best_lib.provider.clone(),
        game_root,
        executable_path: exe_clean,
        process_name,
        auto_detected: true,
    })
}
