pub const SINGLE_INSTANCE_MUTEX_NAME: &str = "Local\\RazerAutoPollingRate_SingleInstance_Mutex";

/// Trait-abstracted single-instance lock so tests can verify first/second-instance semantics.
pub fn acquire_single_instance_with<FLock, FQuit>(lock_fn: FLock, mut quit_fn: FQuit) -> bool
where
    FLock: FnOnce() -> bool,
    FQuit: FnMut(),
{
    if lock_fn() {
        true
    } else {
        quit_fn();
        false
    }
}

pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

pub fn resolved_single_instance_mutex_name(user_data_override: Option<&str>) -> String {
    match user_data_override.map(str::trim).filter(|s| !s.is_empty()) {
        None => SINGLE_INSTANCE_MUTEX_NAME.to_string(),
        Some(dir) => {
            // Stable FNV-1a 64-bit hash of the case-folded override path so isolated
            // test/benchmark instances do not collide with a live tray instance.
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for b in dir.to_ascii_lowercase().bytes() {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            format!("{SINGLE_INSTANCE_MUTEX_NAME}_{hash:016x}")
        }
    }
}

impl SingleInstanceGuard {
    #[cfg(windows)]
    pub fn try_acquire() -> Option<Self> {
        let override_dir = std::env::var("RAPR_USER_DATA_DIR").ok();
        let name = resolved_single_instance_mutex_name(override_dir.as_deref());
        Self::try_acquire_named(&name)
    }

    #[cfg(windows)]
    pub fn try_acquire_named(name: &str) -> Option<Self> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;

        let wide: Vec<u16> = OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(wide.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
    }

    #[cfg(not(windows))]
    pub fn try_acquire() -> Option<Self> {
        Some(Self {})
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if !self.handle.0.is_null() {
                let _ = windows::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}
