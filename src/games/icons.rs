use std::collections::HashMap;
use std::sync::Mutex;

use crate::config::rules::normalize_executable_path;

#[derive(Debug, Clone)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

static ICON_CACHE: std::sync::OnceLock<Mutex<HashMap<String, Option<RgbaIcon>>>> =
    std::sync::OnceLock::new();

pub fn get_executable_icon_rgba(executable_path: &str) -> Option<RgbaIcon> {
    let trimmed = executable_path.trim();
    if trimmed.is_empty() || !std::path::Path::new(trimmed).is_file() {
        return None;
    }
    let key = normalize_executable_path(trimmed);
    let cache = ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(cached) = guard.get(&key) {
            return cached.clone();
        }
    }

    let extracted = extract_icon_native(trimmed);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, extracted.clone());
    }
    extracted
}

#[cfg(windows)]
fn extract_icon_native(executable_path: &str) -> Option<RgbaIcon> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::Shell::{
        ExtractIconExW, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    };
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

    let wide: Vec<u16> = OsStr::new(executable_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        // Prefer direct embedded icon extraction first (matches Electron's embedded fallback
        // without ever returning a generic shell placeholder or invoking PowerShell).
        let mut hicon = HICON::default();
        let extracted_count = ExtractIconExW(PCWSTR(wide.as_ptr()), 0, Some(&mut hicon), None, 1);
        if extracted_count == 0 || hicon.0.is_null() {
            let mut shfi = SHFILEINFOW::default();
            let res = SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut shfi),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            );
            if res == 0 || shfi.hIcon.0.is_null() {
                return None;
            }
            hicon = shfi.hIcon;
        }

        let mut icon_info = ICONINFO::default();
        if GetIconInfo(hicon, &mut icon_info).is_err() {
            let _ = DestroyIcon(hicon);
            return None;
        }

        let result = (|| -> Option<RgbaIcon> {
            let color_bmp = icon_info.hbmColor;
            if color_bmp.0.is_null() {
                return None;
            }
            let mut bm = BITMAP::default();
            if GetObjectW(
                color_bmp.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut _),
            ) == 0
            {
                return None;
            }
            let w = bm.bmWidth.max(1) as u32;
            let h = bm.bmHeight.abs().max(1) as u32;

            let hdc = CreateCompatibleDC(None);
            if hdc.0.is_null() {
                return None;
            }
            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            let rows = GetDIBits(
                hdc,
                color_bmp,
                0,
                h,
                Some(bgra.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            let _ = DeleteDC(hdc);
            if rows == 0 {
                return None;
            }

            // Convert BGRA -> RGBA and handle icons that omit alpha (all-zero alpha channel)
            let any_alpha = bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
            let mut rgba = Vec::with_capacity(bgra.len());
            for px in bgra.as_chunks::<4>().0 {
                let a = if any_alpha {
                    px[3]
                } else if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                    255
                } else {
                    0
                };
                rgba.push(px[2]);
                rgba.push(px[1]);
                rgba.push(px[0]);
                rgba.push(a);
            }
            Some(RgbaIcon {
                width: w,
                height: h,
                pixels: rgba,
            })
        })();

        if !icon_info.hbmColor.0.is_null() {
            let _ = DeleteObject(icon_info.hbmColor.into());
        }
        if !icon_info.hbmMask.0.is_null() {
            let _ = DeleteObject(icon_info.hbmMask.into());
        }
        let _ = DestroyIcon(hicon);
        result
    }
}

#[cfg(not(windows))]
fn extract_icon_native(_executable_path: &str) -> Option<RgbaIcon> {
    None
}
