use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use razerautopollingrate::updater::installer::{has_pe_header, stage_update_package};
use razerautopollingrate::updater::release_notes::{
    build_rolling_release_notes, CommitInfo, RollingReleaseNotesInput,
};
use razerautopollingrate::updater::version::{parse_rolling_version, to_internal_version};

const PACKAGE_NAME: &str = "razerautopollingrate";
const DEFAULT_REPOSITORY: &str = "marcmy/RazerAutoPollingRate";
const THIRD_PARTY_NOTICES: &str = include_str!("../../THIRD_PARTY_NOTICES.md");

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = run(&args) {
        eprintln!("release_tools error: {err}");
        std::process::exit(1);
    }
}

fn run(args: &[String]) -> Result<(), String> {
    let Some(cmd) = args.first().map(String::as_str) else {
        return Err(
            "Usage: release_tools <read-cargo-version|stamp-rolling-build|bump-version|package-portable|validate-update-package|generate-rolling-release-notes|sha256sums> ..."
                .into(),
        );
    };

    match cmd {
        "read-cargo-version" => {
            let cargo_toml = args
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("Cargo.toml"));
            let content = fs::read_to_string(&cargo_toml)
                .map_err(|e| format!("Failed to read {}: {e}", cargo_toml.display()))?;
            let version = read_package_version(&content)?;
            println!("{version}");
            Ok(())
        }
        "stamp-rolling-build" => {
            let display_version = args.get(1).ok_or_else(|| {
                "Usage: release_tools stamp-rolling-build <YYYYMMDD.HHMM>".to_string()
            })?;
            let root = Path::new(".");
            let internal = stamp_rolling_build(root, display_version)?;
            println!("{internal}");
            Ok(())
        }
        "bump-version" => {
            let bump = args.get(1).ok_or_else(|| {
                "Usage: release_tools bump-version <patch|minor|major>".to_string()
            })?;
            let root = Path::new(".");
            let new_version = bump_cargo_version(root, bump)?;
            println!("{new_version}");
            Ok(())
        }
        "package-portable" => {
            if args.len() < 4 {
                return Err(
                    "Usage: release_tools package-portable <exe-path> <display-version> <output-zip> [version-json-out]"
                        .into(),
                );
            }
            let exe_path = Path::new(&args[1]);
            let display_version = &args[2];
            let output_zip = Path::new(&args[3]);
            let version_json_out = args.get(4).map(Path::new);
            let cargo_ver = read_package_version(
                &fs::read_to_string("Cargo.toml")
                    .map_err(|e| format!("Failed to read Cargo.toml: {e}"))?,
            )?;
            package_portable(
                exe_path,
                &cargo_ver,
                display_version,
                output_zip,
                version_json_out,
            )?;
            Ok(())
        }
        "validate-update-package" => {
            if args.len() < 3 {
                return Err(
                    "Usage: release_tools validate-update-package <zip-path> <expected-version> [--version-field version|buildDisplayVersion] [--skip-exec]"
                        .into(),
                );
            }
            let zip_path = Path::new(&args[1]);
            let expected_version = &args[2];
            let version_field =
                flag_value(args, "--version-field").unwrap_or_else(|| "buildDisplayVersion".into());
            let verify_exec = !args.iter().any(|a| a == "--skip-exec");
            validate_update_package(zip_path, expected_version, &version_field, verify_exec)?;
            println!(
                "Validated update package {} ({expected_version})",
                zip_path.display()
            );
            Ok(())
        }
        "generate-rolling-release-notes" => {
            let version = flag_value(args, "--version")
                .ok_or_else(|| "Missing --version <YYYYMMDD.HHMM>".to_string())?;
            let sha =
                flag_value(args, "--sha").ok_or_else(|| "Missing --sha <git-sha>".to_string())?;
            let output = flag_value(args, "--output")
                .ok_or_else(|| "Missing --output <file>".to_string())?;
            let repository = flag_value(args, "--repository")
                .or_else(|| std::env::var("GITHUB_REPOSITORY").ok())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_REPOSITORY.to_string());
            generate_rolling_release_notes_cmd(&version, &sha, &repository, Path::new(&output))?;
            Ok(())
        }
        "sha256sums" => {
            if args.len() < 3 {
                return Err("Usage: release_tools sha256sums <dir> <output-file>".into());
            }
            write_sha256sums(Path::new(&args[1]), Path::new(&args[2]))?;
            Ok(())
        }
        other => Err(format!("Unknown release_tools subcommand: {other}")),
    }
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

pub fn read_package_version(cargo_toml: &str) -> Result<String, String> {
    let mut in_package = false;
    for raw_line in cargo_toml.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package && line.starts_with("version") {
            if let Some((_, rhs)) = line.split_once('=') {
                let value = rhs.trim().trim_matches('"');
                if !value.is_empty() {
                    return Ok(value.to_string());
                }
            }
        }
    }
    Err("Could not locate [package] version in Cargo.toml".into())
}

pub fn replace_package_version_in_cargo_toml(
    cargo_toml: &str,
    new_version: &str,
) -> Result<String, String> {
    let line_ending = if cargo_toml.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_newline = cargo_toml.ends_with('\n');
    let mut in_package = false;
    let mut replaced = false;
    let mut out_lines: Vec<String> = Vec::new();

    for raw_line in cargo_toml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            out_lines.push(raw_line.to_string());
            continue;
        }
        if in_package && !replaced && trimmed.starts_with("version") && trimmed.contains('=') {
            out_lines.push(format!("version = \"{new_version}\""));
            replaced = true;
        } else {
            out_lines.push(raw_line.to_string());
        }
    }

    if !replaced {
        return Err("Could not update [package] version in Cargo.toml".into());
    }
    let mut result = out_lines.join(line_ending);
    if trailing_newline {
        result.push_str(line_ending);
    }
    Ok(result)
}

pub fn replace_package_version_in_cargo_lock(
    cargo_lock: &str,
    package_name: &str,
    new_version: &str,
) -> Result<String, String> {
    let line_ending = if cargo_lock.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_newline = cargo_lock.ends_with('\n');
    let target_name_line = format!("name = \"{package_name}\"");

    let mut in_target_pkg = false;
    let mut replaced = false;
    let mut out_lines: Vec<String> = Vec::new();

    for raw_line in cargo_lock.lines() {
        let trimmed = raw_line.trim();
        if trimmed == "[[package]]" {
            in_target_pkg = false;
            out_lines.push(raw_line.to_string());
            continue;
        }
        if trimmed == target_name_line {
            in_target_pkg = true;
            out_lines.push(raw_line.to_string());
            continue;
        }
        if in_target_pkg && !replaced && trimmed.starts_with("version = ") {
            out_lines.push(format!("version = \"{new_version}\""));
            replaced = true;
            in_target_pkg = false;
        } else {
            out_lines.push(raw_line.to_string());
        }
    }

    if !replaced {
        return Err(format!(
            "Could not update package '{package_name}' version in Cargo.lock"
        ));
    }
    let mut result = out_lines.join(line_ending);
    if trailing_newline {
        result.push_str(line_ending);
    }
    Ok(result)
}

pub fn compute_bumped_semver(current: &str, bump: &str) -> Result<String, String> {
    let parts: Vec<&str> = current.trim().split('.').collect();
    if parts.len() != 3 {
        return Err(format!(
            "Expected SemVer major.minor.patch, got '{current}'"
        ));
    }
    let major: u64 = parts[0]
        .parse()
        .map_err(|_| format!("Invalid SemVer major in '{current}'"))?;
    let minor: u64 = parts[1]
        .parse()
        .map_err(|_| format!("Invalid SemVer minor in '{current}'"))?;
    let patch: u64 = parts[2]
        .parse()
        .map_err(|_| format!("Invalid SemVer patch in '{current}'"))?;

    let (next_major, next_minor, next_patch) = match bump {
        "patch" => (major, minor, patch + 1),
        "minor" => (major, minor + 1, 0),
        "major" => (major + 1, 0, 0),
        other => {
            return Err(format!(
                "Unsupported bump kind '{other}' (expected patch|minor|major)"
            ))
        }
    };
    Ok(format!("{next_major}.{next_minor}.{next_patch}"))
}

pub fn stamp_rolling_build(root: &Path, display_version: &str) -> Result<String, String> {
    let internal = to_internal_version(display_version)?;
    fs::write(
        root.join("build-version.txt"),
        format!("{display_version}\n"),
    )
    .map_err(|e| format!("Failed to write build-version.txt: {e}"))?;

    let cargo_toml_path = root.join("Cargo.toml");
    let cargo_toml = fs::read_to_string(&cargo_toml_path)
        .map_err(|e| format!("Failed to read Cargo.toml: {e}"))?;
    let updated_toml = replace_package_version_in_cargo_toml(&cargo_toml, &internal)?;
    fs::write(&cargo_toml_path, updated_toml)
        .map_err(|e| format!("Failed to write Cargo.toml: {e}"))?;

    let cargo_lock_path = root.join("Cargo.lock");
    if cargo_lock_path.exists() {
        let cargo_lock = fs::read_to_string(&cargo_lock_path)
            .map_err(|e| format!("Failed to read Cargo.lock: {e}"))?;
        let updated_lock =
            replace_package_version_in_cargo_lock(&cargo_lock, PACKAGE_NAME, &internal)?;
        fs::write(&cargo_lock_path, updated_lock)
            .map_err(|e| format!("Failed to write Cargo.lock: {e}"))?;
    }

    Ok(internal)
}

pub fn bump_cargo_version(root: &Path, bump: &str) -> Result<String, String> {
    let cargo_toml_path = root.join("Cargo.toml");
    let cargo_toml = fs::read_to_string(&cargo_toml_path)
        .map_err(|e| format!("Failed to read Cargo.toml: {e}"))?;
    let current = read_package_version(&cargo_toml)?;
    let next = compute_bumped_semver(&current, bump)?;

    let updated_toml = replace_package_version_in_cargo_toml(&cargo_toml, &next)?;
    fs::write(&cargo_toml_path, updated_toml)
        .map_err(|e| format!("Failed to write Cargo.toml: {e}"))?;

    let cargo_lock_path = root.join("Cargo.lock");
    if cargo_lock_path.exists() {
        let cargo_lock = fs::read_to_string(&cargo_lock_path)
            .map_err(|e| format!("Failed to read Cargo.lock: {e}"))?;
        let updated_lock = replace_package_version_in_cargo_lock(&cargo_lock, PACKAGE_NAME, &next)?;
        fs::write(&cargo_lock_path, updated_lock)
            .map_err(|e| format!("Failed to write Cargo.lock: {e}"))?;
    }

    Ok(next)
}

pub fn build_version_json(cargo_version: &str, display_version: &str) -> String {
    let obj = serde_json::json!({
        "version": cargo_version,
        "buildDisplayVersion": display_version,
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&obj).unwrap_or_default()
    )
}

pub fn package_portable(
    exe_path: &Path,
    cargo_version: &str,
    display_version: &str,
    output_zip: &Path,
    version_json_out: Option<&Path>,
) -> Result<(), String> {
    if !exe_path.is_file() {
        return Err(format!("Executable not found: {}", exe_path.display()));
    }
    if !has_pe_header(exe_path) {
        return Err(format!(
            "Executable does not have a valid PE MZ header: {}",
            exe_path.display()
        ));
    }

    let version_json = build_version_json(cargo_version, display_version);
    if let Some(vj_path) = version_json_out {
        if let Some(parent) = vj_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        fs::write(vj_path, &version_json)
            .map_err(|e| format!("Failed to write {}: {e}", vj_path.display()))?;
    }

    if let Some(parent) = output_zip.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
    }

    let exe_bytes =
        fs::read(exe_path).map_err(|e| format!("Failed to read {}: {e}", exe_path.display()))?;
    let file = File::create(output_zip)
        .map_err(|e| format!("Failed to create {}: {e}", output_zip.display()))?;
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    writer
        .start_file("razerautopollingrate.exe", opts)
        .map_err(|e| format!("Zip start_file failed: {e}"))?;
    writer
        .write_all(&exe_bytes)
        .map_err(|e| format!("Zip write exe failed: {e}"))?;

    writer
        .start_file("version.json", opts)
        .map_err(|e| format!("Zip start_file version.json failed: {e}"))?;
    writer
        .write_all(version_json.as_bytes())
        .map_err(|e| format!("Zip write version.json failed: {e}"))?;

    writer
        .start_file("THIRD_PARTY_NOTICES.md", opts)
        .map_err(|e| format!("Zip start_file THIRD_PARTY_NOTICES.md failed: {e}"))?;
    writer
        .write_all(THIRD_PARTY_NOTICES.as_bytes())
        .map_err(|e| format!("Zip write THIRD_PARTY_NOTICES.md failed: {e}"))?;

    writer
        .finish()
        .map_err(|e| format!("Zip finish failed: {e}"))?;
    Ok(())
}

pub fn validate_update_package(
    zip_path: &Path,
    expected_version: &str,
    version_field: &str,
    verify_exec: bool,
) -> Result<(), String> {
    let temp_root = std::env::temp_dir().join(format!(
        "rapr-validate-pkg-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&temp_root);
    fs::create_dir_all(&temp_root).map_err(|e| format!("Failed to create temp dir: {e}"))?;

    let result = (|| -> Result<(), String> {
        let require_display = version_field == "buildDisplayVersion";
        let staged = stage_update_package(
            zip_path,
            &temp_root,
            expected_version,
            "razerautopollingrate.exe",
            require_display,
        )
        .map_err(|e| format!("stage_update_package failed: {e}"))?;
        let staged_exe = staged.join("razerautopollingrate.exe");
        if !staged_exe.is_file() {
            return Err("Staged package is missing razerautopollingrate.exe".into());
        }
        if !has_pe_header(&staged_exe) {
            return Err("Staged razerautopollingrate.exe lacks a valid PE header".into());
        }

        let vj_path = staged.join("version.json");
        let vj_raw = fs::read_to_string(&vj_path)
            .map_err(|e| format!("Staged package missing/unreadable version.json: {e}"))?;
        let vj: serde_json::Value = serde_json::from_str(&vj_raw)
            .map_err(|e| format!("Invalid version.json in staged package: {e}"))?;
        let actual_meta = vj
            .get(version_field)
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("version.json missing string field '{version_field}'"))?;
        if actual_meta != expected_version {
            return Err(format!(
                "version.json {version_field}='{actual_meta}', expected '{expected_version}'"
            ));
        }

        if verify_exec {
            let output = Command::new(&staged_exe)
                .arg("--print-version")
                .output()
                .map_err(|e| format!("Failed to execute staged binary --print-version: {e}"))?;
            if !output.status.success() {
                return Err(format!(
                    "Staged binary --print-version exited with {}",
                    output.status
                ));
            }
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if stdout != expected_version {
                return Err(format!(
                    "Staged binary --print-version printed '{stdout}', expected '{expected_version}'"
                ));
            }
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&temp_root);
    result
}

fn run_git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .output()
        .map_err(|e| format!("Failed to invoke git {:?}: {e}", args))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {:?} failed: {}", args, stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn generate_rolling_release_notes_cmd(
    current_version: &str,
    current_sha: &str,
    repository: &str,
    output_path: &Path,
) -> Result<(), String> {
    let current_changelog = fs::read_to_string("CHANGELOG.md").unwrap_or_default();

    let tags_raw = run_git(&["tag", "--merged", current_sha]).unwrap_or_default();
    let mut rolling_tags: Vec<(i64, String)> = tags_raw
        .lines()
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != current_version)
        .filter_map(|t| parse_rolling_version(t).map(|parsed| (parsed.timestamp_ms, parsed.value)))
        .collect();
    rolling_tags.sort_by_key(|(ts, _)| *ts);
    let previous_tag = rolling_tags.pop().map(|(_, tag)| tag);

    let previous_changelog = previous_tag
        .as_deref()
        .and_then(|tag| run_git(&["show", &format!("{tag}:CHANGELOG.md")]).ok())
        .unwrap_or_default();

    let rev_range = match previous_tag.as_deref() {
        Some(tag) => format!("{tag}..{current_sha}"),
        None => current_sha.to_string(),
    };
    let log_raw =
        run_git(&["log", "--first-parent", "--format=%H%x09%s", &rev_range]).unwrap_or_default();
    let commits: Vec<CommitInfo> = log_raw
        .lines()
        .filter_map(|line| {
            let (sha, subject) = line.split_once('\t')?;
            Some(CommitInfo {
                sha: sha.trim().to_string(),
                subject: subject.trim().to_string(),
            })
        })
        .collect();

    let notes = build_rolling_release_notes(&RollingReleaseNotesInput {
        current_version,
        current_sha,
        previous_tag: previous_tag.as_deref(),
        repository,
        current_changelog: &current_changelog,
        previous_changelog: &previous_changelog,
        commits: &commits,
    });

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
    }
    fs::write(output_path, format!("{}\n", notes.trim_end()))
        .map_err(|e| format!("Failed to write {}: {e}", output_path.display()))?;
    Ok(())
}

fn collect_files_recursive(current: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(current)
        .map_err(|e| format!("Failed to read directory {}: {e}", current.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Directory entry error: {e}"))?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

pub fn sha256_hex_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let mut hex = String::with_capacity(64);
    for b in hasher.finalize() {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

pub fn write_sha256sums(dir: &Path, output_file: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    collect_files_recursive(dir, &mut files)?;

    let mut rows: Vec<(String, String)> = Vec::with_capacity(files.len());
    for file in files {
        let rel = file
            .strip_prefix(dir)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        if rel.eq_ignore_ascii_case("SHA256SUMS.txt") {
            continue;
        }
        let digest = sha256_hex_file(&file)?;
        rows.push((rel, digest));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));

    let mut content = String::new();
    for (rel, digest) in rows {
        content.push_str(&format!("{digest}  {rel}\n"));
    }
    if let Some(parent) = output_file.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
    }
    fs::write(output_file, content)
        .map_err(|e| format!("Failed to write {}: {e}", output_file.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn stamp_rolling_build_updates_build_version_toml_and_lock() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"razerautopollingrate\"\nversion = \"1.3.6\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"other\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"razerautopollingrate\"\nversion = \"1.3.6\"\n",
        )
        .unwrap();

        let internal = stamp_rolling_build(dir.path(), "20261216.0818").unwrap();
        assert_eq!(internal, "2026.1216.818");
        assert_eq!(
            fs::read_to_string(dir.path().join("build-version.txt"))
                .unwrap()
                .trim(),
            "20261216.0818"
        );
        let toml = fs::read_to_string(dir.path().join("Cargo.toml")).unwrap();
        assert_eq!(read_package_version(&toml).unwrap(), "2026.1216.818");

        let lock = fs::read_to_string(dir.path().join("Cargo.lock")).unwrap();
        assert!(lock.contains("name = \"other\"\nversion = \"0.1.0\""));
        assert!(lock.contains("name = \"razerautopollingrate\"\nversion = \"2026.1216.818\""));
    }

    #[test]
    fn bump_version_supports_patch_minor_major() {
        assert_eq!(compute_bumped_semver("1.3.6", "patch").unwrap(), "1.3.7");
        assert_eq!(compute_bumped_semver("1.3.6", "minor").unwrap(), "1.4.0");
        assert_eq!(compute_bumped_semver("1.3.6", "major").unwrap(), "2.0.0");
        assert!(compute_bumped_semver("1.3.6", "bogus").is_err());

        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"razerautopollingrate\"\nversion = \"1.3.6\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("Cargo.lock"),
            "[[package]]\nname = \"razerautopollingrate\"\nversion = \"1.3.6\"\n",
        )
        .unwrap();
        let next = bump_cargo_version(dir.path(), "minor").unwrap();
        assert_eq!(next, "1.4.0");
        assert_eq!(
            read_package_version(&fs::read_to_string(dir.path().join("Cargo.toml")).unwrap())
                .unwrap(),
            "1.4.0"
        );
        assert!(fs::read_to_string(dir.path().join("Cargo.lock"))
            .unwrap()
            .contains("version = \"1.4.0\""));
    }

    #[test]
    fn package_portable_validate_and_sha256sums_work_end_to_end() {
        let dir = TempDir::new().unwrap();
        let fake_exe = dir.path().join("razerautopollingrate.exe");
        fs::write(&fake_exe, b"MZ\x90\x00FAKE_PE_PAYLOAD").unwrap();
        let out_dir = dir.path().join("out");
        let zip_path = out_dir.join("RazerAutoPollingRate-20261216.0818-win64-portable.zip");
        let vj_path = dir.path().join("staging").join("version.json");

        package_portable(
            &fake_exe,
            "2026.1216.818",
            "20261216.0818",
            &zip_path,
            Some(&vj_path),
        )
        .unwrap();
        assert!(zip_path.is_file());
        assert!(vj_path.is_file());

        // Validate rolling CalVer staged metadata & PE header (skip exec since payload is fake PE bytes)
        validate_update_package(&zip_path, "20261216.0818", "buildDisplayVersion", false).unwrap();
        assert!(
            validate_update_package(&zip_path, "99999999.0000", "buildDisplayVersion", false)
                .is_err()
        );

        // Validate SemVer milestone package
        let semver_zip = dir
            .path()
            .join("RazerAutoPollingRate-1.3.6-win64-portable.zip");
        package_portable(&fake_exe, "1.3.6", "1.3.6", &semver_zip, None).unwrap();
        validate_update_package(&semver_zip, "1.3.6", "version", false).unwrap();

        let sums_path = out_dir.join("SHA256SUMS.txt");
        write_sha256sums(&out_dir, &sums_path).unwrap();
        let sums = fs::read_to_string(&sums_path).unwrap();
        let lines: Vec<&str> = sums.lines().collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with("  RazerAutoPollingRate-20261216.0818-win64-portable.zip"));
        assert_eq!(lines[0].split("  ").next().unwrap().len(), 64);
    }

    #[test]
    fn portable_package_contains_third_party_notices() {
        let dir = TempDir::new().unwrap();
        let fake_exe = dir.path().join("razerautopollingrate.exe");
        fs::write(&fake_exe, b"MZ\x90\x00FAKE_PE_PAYLOAD").unwrap();
        let zip_path = dir.path().join("portable.zip");
        package_portable(&fake_exe, "1.3.6", "1.3.6", &zip_path, None).unwrap();

        let mut archive = zip::ZipArchive::new(File::open(&zip_path).unwrap()).unwrap();
        let mut packaged = String::new();
        archive
            .by_name("THIRD_PARTY_NOTICES.md")
            .unwrap()
            .read_to_string(&mut packaged)
            .unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let notices = fs::read_to_string(root.join("THIRD_PARTY_NOTICES.md")).unwrap();
        assert_eq!(packaged, notices);
        for copyright in [
            "Copyright © 2015-2017 Red Hat, Inc.",
            "Copyright (c) 2024 geezmolycos",
        ] {
            assert!(packaged.contains(copyright), "{copyright}");
        }
        // Both licences are there, not just the copyright lines.
        assert_eq!(
            packaged
                .matches("THE SOFTWARE IS PROVIDED \"AS IS\"")
                .count(),
            2
        );
    }
}
