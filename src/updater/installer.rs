use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    InnoSetup,
    LegacySquirrel,
    PortableOrScoop,
    Scoop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedVersionMetadata {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(rename = "buildDisplayVersion", default)]
    pub build_display_version: Option<String>,
}

#[derive(Debug, Error)]
pub enum UpdateInstallError {
    #[error("{0}")]
    Message(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

/// Scoop writes installation metadata alongside the executable.
pub fn is_scoop_directory<F: FnMut(&Path) -> bool>(dir: &Path, mut exists: F) -> bool {
    (exists(&dir.join("install.json")) && exists(&dir.join("manifest.json")))
        || (exists(&dir.join("scoop-install.json")) && exists(&dir.join("scoop-manifest.json")))
}
pub fn detect_install_kind(exec_path: &Path) -> InstallKind {
    detect_install_kind_with_exists(exec_path, |p| p.exists())
}

pub fn detect_install_kind_with_exists<F>(exec_path: &Path, mut exists: F) -> InstallKind
where
    F: FnMut(&Path) -> bool,
{
    let Some(parent) = exec_path.parent() else {
        return InstallKind::PortableOrScoop;
    };
    if is_scoop_directory(parent, &mut exists) {
        return InstallKind::Scoop;
    }
    if exists(&parent.join("unins000.exe")) {
        return InstallKind::InnoSetup;
    }
    if let Some(dir_name) = parent.file_name().and_then(|s| s.to_str()) {
        if dir_name
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("app-"))
        {
            if let Some(grandparent) = parent.parent() {
                if exists(&grandparent.join("Update.exe")) {
                    return InstallKind::LegacySquirrel;
                }
            }
        }
    }
    InstallKind::PortableOrScoop
}

pub fn verify_install_directory_writable(install_dir: &Path) -> Result<(), UpdateInstallError> {
    let probe = install_dir.join(format!(".rapr-update-write-{}.tmp", std::process::id()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    let _ = f.write_all(b"update-write-check");
    drop(f);
    let _ = fs::remove_file(&probe);
    Ok(())
}

/// Validates an extracted update directory (`stage` or `stage/lib/net45`).
/// Checks executable presence and strict version match against `version.json` (native Rust)
/// or `resources/app/package.json` (legacy nupkg format).
pub fn validate_staged_app_package(
    staged_dir: &Path,
    expected_version: &str,
    executable_name: &str,
    require_display_version: bool,
) -> Result<(), UpdateInstallError> {
    let exe_path = staged_dir.join(executable_name);
    if !exe_path.is_file() {
        return Err(UpdateInstallError::Message(format!(
            "Staged update package is missing executable {executable_name}"
        )));
    }

    let version_json = staged_dir.join("version.json");
    let legacy_pkg_json = staged_dir
        .join("resources")
        .join("app")
        .join("package.json");
    let meta_path = if version_json.is_file() {
        version_json
    } else if legacy_pkg_json.is_file() {
        legacy_pkg_json
    } else {
        return Err(UpdateInstallError::Message(
            "Staged update package is missing its packaged application metadata".to_string(),
        ));
    };

    let raw = fs::read_to_string(&meta_path)?;
    let meta: StagedVersionMetadata = serde_json::from_str(&raw).map_err(|e| {
        UpdateInstallError::Message(format!("Invalid packaged application metadata: {e}"))
    })?;

    let actual_version = if require_display_version {
        meta.build_display_version.as_deref()
    } else {
        meta.build_display_version
            .as_deref()
            .or(meta.version.as_deref())
    };

    let Some(actual) = actual_version.filter(|v| !v.trim().is_empty()) else {
        return Err(UpdateInstallError::Message(
            "Staged update package reported version unknown".to_string(),
        ));
    };

    if actual != expected_version {
        return Err(UpdateInstallError::Message(format!(
            "Staged update package version mismatch: got {actual}, expected {expected_version}"
        )));
    }

    Ok(())
}

/// Extracts a verified portable `.zip` (or legacy `.nupkg`) in-process using pure-Rust `zip`,
/// writing diagnostics to `updater-extraction.log`, and returns the validated payload directory.
pub fn stage_update_package(
    package_path: &Path,
    update_dir: &Path,
    expected_version: &str,
    executable_name: &str,
    require_display_version: bool,
) -> Result<PathBuf, UpdateInstallError> {
    let stage_root = update_dir.join("stage");
    let log_path = update_dir.join("updater-extraction.log");
    let mut log_lines: Vec<String> = Vec::new();
    log_lines.push(format!(
        "[{}] Starting pure-Rust ZIP staging of {}",
        Utc::now().to_rfc3339(),
        package_path.display()
    ));

    let res = (|| -> Result<PathBuf, UpdateInstallError> {
        if stage_root.exists() {
            fs::remove_dir_all(&stage_root)?;
        }
        fs::create_dir_all(&stage_root)?;

        let file = File::open(package_path)?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|e| UpdateInstallError::Message(format!("Archive read error: {e}")))?;

        let mut extracted_count = 0usize;
        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| UpdateInstallError::Message(format!("Archive entry error: {e}")))?;
            let Some(enclosed) = entry.enclosed_name() else {
                let raw_name = entry
                    .name()
                    .map(|n| n.into_owned())
                    .unwrap_or_else(|_| "<invalid entry name>".to_string());
                return Err(UpdateInstallError::Message(format!(
                    "Archive contains unsafe path: {raw_name}"
                )));
            };
            let out_path = stage_root.join(enclosed);
            if entry.is_dir() {
                fs::create_dir_all(&out_path)?;
            } else {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut out_file = File::create(&out_path)?;
                std::io::copy(&mut entry, &mut out_file)?;
                extracted_count += 1;
            }
        }
        log_lines.push(format!(
            "Extraction succeeded ({extracted_count} files extracted)."
        ));

        let legacy_app_dir = stage_root.join("lib").join("net45");
        let payload_dir = if legacy_app_dir.is_dir() {
            legacy_app_dir
        } else {
            stage_root.clone()
        };

        validate_staged_app_package(
            &payload_dir,
            expected_version,
            executable_name,
            require_display_version,
        )?;
        log_lines.push(format!(
            "Validated application payload at {} for version {expected_version}.",
            payload_dir.display()
        ));
        Ok(payload_dir)
    })();

    if let Err(err) = &res {
        log_lines.push(format!("Staging failed: {err}"));
    }
    let _ = fs::write(&log_path, format!("{}\n", log_lines.join("\n")));
    res
}

/// Performs an atomic backup + swap of `staged_dir` into `install_dir` (preserving unrelated files
/// in `install_dir`), with full rollback on error. Used by the detached native self-updater.
pub fn apply_staged_swap(
    parent_pid: u32,
    staged_dir: &Path,
    install_dir: &Path,
    log: &mut Vec<String>,
) -> Result<PathBuf, UpdateInstallError> {
    if !staged_dir.is_dir() {
        return Err(UpdateInstallError::Message(format!(
            "Staged directory missing: {}",
            staged_dir.display()
        )));
    }
    if !install_dir.is_dir() {
        return Err(UpdateInstallError::Message(format!(
            "Install directory missing: {}",
            install_dir.display()
        )));
    }

    let backup_dir = install_dir.parent().unwrap_or(install_dir).join(format!(
        "{}.update-backup-{parent_pid}",
        install_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("app")
    ));
    if backup_dir.exists() {
        fs::remove_dir_all(&backup_dir)?;
    }
    fs::create_dir_all(&backup_dir)?;

    let mut staged_names = Vec::new();
    for entry in fs::read_dir(staged_dir)? {
        let entry = entry?;
        staged_names.push(entry.file_name());
    }

    // Move colliding entries from install_dir to backup_dir
    for name in &staged_names {
        let existing = install_dir.join(name);
        if existing.exists() {
            let dest = backup_dir.join(name);
            fs::rename(&existing, &dest)?;
        }
    }
    log.push(format!(
        "Backed up existing payload to {}",
        backup_dir.display()
    ));

    // Copy staged entries into install_dir
    let copy_res = (|| -> std::io::Result<()> {
        for name in &staged_names {
            copy_recursive(&staged_dir.join(name), &install_dir.join(name))?;
        }
        Ok(())
    })();

    if let Err(err) = copy_res {
        log.push(format!("Payload copy failed ({err}); rolling back..."));
        rollback_swap(&staged_names, install_dir, &backup_dir);
        return Err(UpdateInstallError::Io(err));
    }

    log.push("Copied staged payload into install directory.".to_string());
    Ok(backup_dir)
}

pub fn rollback_swap(staged_names: &[std::ffi::OsString], install_dir: &Path, backup_dir: &Path) {
    for name in staged_names {
        let p = install_dir.join(name);
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        } else if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }
    if let Ok(rd) = fs::read_dir(backup_dir) {
        for entry in rd.flatten() {
            let src = entry.path();
            let dst = install_dir.join(entry.file_name());
            let _ = fs::rename(&src, &dst);
        }
    }
    let _ = fs::remove_dir_all(backup_dir);
}

fn copy_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(src, dst)?;
    }
    Ok(())
}

#[cfg(windows)]
pub fn wait_for_parent_exit(parent_pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
    };

    if parent_pid == 0 {
        return;
    }
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) {
            let _ = WaitForSingleObject(handle, INFINITE);
            let _ = CloseHandle(handle);
        }
    }
    // Brief settle so Windows releases the executable image lock cleanly.
    std::thread::sleep(Duration::from_millis(200));
}

#[cfg(not(windows))]
pub fn wait_for_parent_exit(_parent_pid: u32) {}

/// Spawns a detached native copy of `razerautopollingrate.exe` (`rapr-updater.exe`) and waits
/// for its explicit `updater.ready` sentinel (10s timeout + 250ms settle) before returning so
/// the caller can safely exit. Zero PowerShell, zero `cmd.exe`.
#[cfg(windows)]
pub fn launch_detached_native_updater(
    current_exe: &Path,
    update_dir: &Path,
    args: &[String],
) -> Result<(), UpdateInstallError> {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fs::create_dir_all(update_dir)?;
    let helper_exe = update_dir.join("rapr-updater.exe");
    let ready_path = update_dir.join("updater.ready");
    let startup_log_path = update_dir.join("updater-startup.log");
    let _ = fs::remove_file(&ready_path);
    let _ = fs::remove_file(&startup_log_path);
    fs::copy(current_exe, &helper_exe)?;

    let mut cmd = std::process::Command::new(&helper_exe);
    cmd.args(args)
        .arg("--ready-file")
        .arg(&ready_path)
        .arg("--startup-log")
        .arg(&startup_log_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);

    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ready_seen_at: Option<Instant> = None;

    loop {
        if ready_path.is_file() {
            let seen = *ready_seen_at.get_or_insert_with(Instant::now);
            if seen.elapsed() >= Duration::from_millis(250) {
                return Ok(());
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            if !ready_path.is_file() {
                let details = fs::read_to_string(&startup_log_path).unwrap_or_default();
                return Err(UpdateInstallError::Message(format!(
                    "Native updater helper exited before initialization (status {status}){}",
                    if details.trim().is_empty() {
                        String::new()
                    } else {
                        format!(": {}", details.trim())
                    }
                )));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let details = fs::read_to_string(&startup_log_path).unwrap_or_default();
            return Err(UpdateInstallError::Message(format!(
                "Native updater helper did not initialize within 10 seconds{}",
                if details.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", details.trim())
                }
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(not(windows))]
pub fn launch_detached_native_updater(
    _current_exe: &Path,
    _update_dir: &Path,
    _args: &[String],
) -> Result<(), UpdateInstallError> {
    Err(UpdateInstallError::Message(
        "Detached updater is Windows-only".to_string(),
    ))
}

/// Runs inside detached `rapr-updater.exe --apply-in-place-update ...`.
pub fn run_in_place_update_worker(
    parent_pid: u32,
    staged_dir: &Path,
    install_dir: &Path,
    target_exe: &Path,
    ready_file: &Path,
    startup_log: &Path,
    log_file: &Path,
) -> i32 {
    let _ = fs::write(
        startup_log,
        format!(
            "{} Native in-place updater started.\n",
            Utc::now().to_rfc3339()
        ),
    );
    let _ = fs::write(ready_file, format!("{}\n", Utc::now().to_rfc3339()));

    let mut log = vec![format!(
        "[{}] Waiting for parent PID {parent_pid} to exit...",
        Utc::now().to_rfc3339()
    )];
    wait_for_parent_exit(parent_pid);

    let staged_names: Vec<std::ffi::OsString> = fs::read_dir(staged_dir)
        .ok()
        .map(|rd| rd.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();

    let backup_dir = match apply_staged_swap(parent_pid, staged_dir, install_dir, &mut log) {
        Ok(b) => b,
        Err(err) => {
            log.push(format!("Swap failed: {err}"));
            let _ = fs::write(log_file, format!("{}\n", log.join("\n")));
            return 1;
        }
    };

    let launch_res = std::process::Command::new(target_exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();

    match launch_res {
        Ok(mut child) => {
            std::thread::sleep(Duration::from_secs(2));
            match child.try_wait() {
                Ok(Some(status)) => {
                    log.push(format!(
                        "Relaunched executable exited immediately ({status}); rolling back..."
                    ));
                    rollback_swap(&staged_names, install_dir, &backup_dir);
                    if target_exe.is_file() {
                        let _ = std::process::Command::new(target_exe).spawn();
                    }
                    let _ = fs::write(log_file, format!("{}\n", log.join("\n")));
                    1
                }
                _ => {
                    let _ = fs::remove_dir_all(&backup_dir);
                    log.push("Update applied and relaunched successfully.".to_string());
                    let _ = fs::write(log_file, format!("{}\n", log.join("\n")));
                    0
                }
            }
        }
        Err(err) => {
            log.push(format!("Relaunch failed ({err}); rolling back..."));
            rollback_swap(&staged_names, install_dir, &backup_dir);
            if target_exe.is_file() {
                let _ = std::process::Command::new(target_exe).spawn();
            }
            let _ = fs::write(log_file, format!("{}\n", log.join("\n")));
            1
        }
    }
}

/// Runs inside detached `rapr-updater.exe --apply-installer-update ...`.
pub fn run_installer_update_worker(
    parent_pid: u32,
    installer_path: &Path,
    relaunch_exe: &Path,
    ready_file: &Path,
    startup_log: &Path,
    log_file: &Path,
) -> i32 {
    let _ = fs::write(
        startup_log,
        format!(
            "{} Native installer updater started.\n",
            Utc::now().to_rfc3339()
        ),
    );
    let _ = fs::write(ready_file, format!("{}\n", Utc::now().to_rfc3339()));

    let mut log = vec![format!(
        "[{}] Waiting for parent PID {parent_pid} to exit...",
        Utc::now().to_rfc3339()
    )];
    wait_for_parent_exit(parent_pid);

    let status = std::process::Command::new(installer_path)
        .args([
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
            "/SP-",
        ])
        .status();

    match status {
        Ok(s) if s.success() => {
            log.push("Silent Inno Setup installer completed.".to_string());
            if relaunch_exe.is_file() {
                let _ = std::process::Command::new(relaunch_exe).spawn();
            } else if let Ok(local) = std::env::var("LOCALAPPDATA") {
                let default_exe = PathBuf::from(local)
                    .join("Programs")
                    .join("RazerAutoPollingRate")
                    .join("razerautopollingrate.exe");
                if default_exe.is_file() {
                    let _ = std::process::Command::new(&default_exe).spawn();
                }
            }
            let _ = fs::write(log_file, format!("{}\n", log.join("\n")));
            0
        }
        Ok(s) => {
            let code = s.code().unwrap_or(1);
            log.push(format!("Installer exited with code {code}"));
            let _ = fs::write(log_file, format!("{}\n", log.join("\n")));
            code
        }
        Err(err) => {
            log.push(format!("Failed to launch installer: {err}"));
            let _ = fs::write(log_file, format!("{}\n", log.join("\n")));
            1
        }
    }
}

/// Checks if a file begins with the Windows PE `MZ` header.
pub fn has_pe_header(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic).is_ok() && magic == *b"MZ"
}
