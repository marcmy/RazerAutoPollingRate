use std::path::Path;

pub const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const STARTUP_APPROVED_RUN_PATH: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
pub const STARTUP_APPROVED_FOLDER_PATH: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
pub const STARTUP_FOLDER_VALUE_NAME: &str = "Razer Auto Polling Rate.lnk";

pub const STARTUP_APPROVED_ENABLED_BYTES: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
pub const STARTUP_APPROVED_DISABLED_BYTES: [u8; 12] = [3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// Matches `auto-launch`'s Windows registry value name (`razerautopollingrate`) so toggling
/// autostart seamlessly updates or cleans up entries created by the previous Electron build.
pub fn run_value_name_for_exe(exec_path: &Path) -> String {
    exec_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("razerautopollingrate")
        .to_string()
}

/// Use Scoop's stable current junction instead of a version-specific directory.
pub fn stable_autostart_path<F: FnMut(&Path) -> bool>(
    exec_path: &Path,
    mut exists: F,
) -> std::path::PathBuf {
    if let Some(dir) = exec_path.parent() {
        if crate::updater::installer::is_scoop_directory(dir, &mut exists) {
            if let (Some(root), Some(name)) = (dir.parent(), exec_path.file_name()) {
                let current = root.join("current").join(name);
                if exists(&current) {
                    return current;
                }
            }
        }
    }
    exec_path.to_path_buf()
}
pub fn format_run_command(exec_path: &Path) -> String {
    format!("\"{}\"", exec_path.display())
}

pub fn startup_approved_bytes(enabled: bool) -> [u8; 12] {
    if enabled {
        STARTUP_APPROVED_ENABLED_BYTES
    } else {
        STARTUP_APPROVED_DISABLED_BYTES
    }
}

#[cfg(windows)]
pub fn apply_autostart(enabled: bool, exec_path: &Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_BINARY, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn open_hkcu(subkey: &str) -> Result<HKEY, String> {
        let wide = to_wide(subkey);
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(wide.as_ptr()),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        };
        if status.is_ok() {
            Ok(hkey)
        } else {
            Err(format!(
                "RegCreateKeyExW({subkey}) failed (code {})",
                status.0
            ))
        }
    }

    let value_name = run_value_name_for_exe(exec_path);
    let value_name_w = to_wide(&value_name);

    // 1. HKCU\...\Run
    let run_key = open_hkcu(RUN_KEY_PATH)?;
    let run_res = if enabled {
        let stable_path = stable_autostart_path(exec_path, |p| p.exists());
        let cmd_w = to_wide(&format_run_command(&stable_path));
        let bytes =
            unsafe { std::slice::from_raw_parts(cmd_w.as_ptr() as *const u8, cmd_w.len() * 2) };
        let st = unsafe {
            RegSetValueExW(
                run_key,
                PCWSTR(value_name_w.as_ptr()),
                None,
                REG_SZ,
                Some(bytes),
            )
        };
        if st.is_ok() {
            Ok(())
        } else {
            Err(format!("RegSetValueExW(Run) failed (code {})", st.0))
        }
    } else {
        let _ = unsafe { RegDeleteValueW(run_key, PCWSTR(value_name_w.as_ptr())) };
        Ok(())
    };
    unsafe {
        let _ = RegCloseKey(run_key);
    }
    run_res?;

    // 2. HKCU\...\StartupApproved\Run (ensures Windows Startup Apps toggle honors our Run key!)
    let approved = startup_approved_bytes(enabled);
    if let Ok(key) = open_hkcu(STARTUP_APPROVED_RUN_PATH) {
        let _ = unsafe {
            RegSetValueExW(
                key,
                PCWSTR(value_name_w.as_ptr()),
                None,
                REG_BINARY,
                Some(&approved),
            )
        };
        unsafe {
            let _ = RegCloseKey(key);
        }
    }

    // 3. HKCU\...\StartupApproved\StartupFolder (backward compatibility with legacy StartupFolder entry)
    if let Ok(key) = open_hkcu(STARTUP_APPROVED_FOLDER_PATH) {
        let lnk_w = to_wide(STARTUP_FOLDER_VALUE_NAME);
        let _ = unsafe {
            RegSetValueExW(
                key,
                PCWSTR(lnk_w.as_ptr()),
                None,
                REG_BINARY,
                Some(&approved),
            )
        };
        unsafe {
            let _ = RegCloseKey(key);
        }
    }

    Ok(())
}

#[cfg(not(windows))]
pub fn apply_autostart(_enabled: bool, _exec_path: &Path) -> Result<(), String> {
    Ok(())
}
