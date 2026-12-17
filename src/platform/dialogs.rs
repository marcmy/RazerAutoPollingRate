use std::path::{Path, PathBuf};

pub fn is_allowed_external_url(url: &str) -> bool {
    url.starts_with("https://github.com/marcmy/RazerAutoPollingRate/")
        || url == "https://github.com/marcmy/RazerAutoPollingRate"
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
pub fn browse_executable_dialog(owner_hwnd: isize) -> Option<PathBuf> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH,
    };

    unsafe {
        let com_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Option<PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
            let title = to_wide("Choose game executable");
            let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));

            let opts = dialog.GetOptions().ok()?;
            let _ = dialog.SetOptions(opts | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);

            let name = to_wide("Executables");
            let spec = to_wide("*.exe");
            let filter = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(name.as_ptr()),
                pszSpec: PCWSTR(spec.as_ptr()),
            }];
            let _ = dialog.SetFileTypes(&filter);

            let owner = if owner_hwnd != 0 {
                Some(HWND(owner_hwnd as *mut _))
            } else {
                None
            };
            dialog.Show(owner).ok()?;
            let item = dialog.GetResult().ok()?;
            let raw_pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = raw_pwstr.to_string().ok();
            CoTaskMemFree(Some(raw_pwstr.0 as *const _));
            path_str.map(PathBuf::from)
        })();
        if com_init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

#[cfg(not(windows))]
pub fn browse_executable_dialog(_owner_hwnd: isize) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
pub fn browse_folder_dialog(owner_hwnd: isize) -> Option<PathBuf> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };

    unsafe {
        let com_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Option<PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
            let title = to_wide("Choose game library folder");
            let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));

            let opts = dialog.GetOptions().ok()?;
            let _ = dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);

            let owner = if owner_hwnd != 0 {
                Some(HWND(owner_hwnd as *mut _))
            } else {
                None
            };
            dialog.Show(owner).ok()?;
            let item = dialog.GetResult().ok()?;
            let raw_pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = raw_pwstr.to_string().ok();
            CoTaskMemFree(Some(raw_pwstr.0 as *const _));
            path_str.map(PathBuf::from)
        })();
        if com_init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

#[cfg(not(windows))]
pub fn browse_folder_dialog(_owner_hwnd: isize) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
pub fn show_message_box(title: &str, message: &str, is_error: bool) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND,
    };

    let title_w = to_wide(title);
    let msg_w = to_wide(message);
    let flags = MB_OK
        | MB_SETFOREGROUND
        | if is_error {
            MB_ICONERROR
        } else {
            MB_ICONINFORMATION
        };
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            flags,
        );
    }
}

#[cfg(not(windows))]
pub fn show_message_box(_title: &str, _message: &str, _is_error: bool) {}

#[cfg(windows)]
pub fn open_external_url(url: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    if !is_allowed_external_url(url) {
        return Err(format!("Blocked non-allowlisted external URL: {url}"));
    }
    let verb = to_wide("open");
    let target = to_wide(url);
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed (code {})", res.0 as isize))
    }
}

#[cfg(not(windows))]
pub fn open_external_url(url: &str) -> Result<(), String> {
    if !is_allowed_external_url(url) {
        return Err(format!("Blocked non-allowlisted external URL: {url}"));
    }
    Ok(())
}

pub fn open_in_notepad(file_path: &Path) -> std::io::Result<()> {
    std::process::Command::new("notepad.exe")
        .arg(file_path)
        .spawn()?;
    Ok(())
}

pub fn open_in_explorer(dir_path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir_path)?;
    std::process::Command::new("explorer.exe")
        .arg(dir_path)
        .spawn()?;
    Ok(())
}
