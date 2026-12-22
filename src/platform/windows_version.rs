/// The Windows build number, such as `26100`, or an empty text if it can't be read.
#[cfg(windows)]
pub fn windows_build() -> String {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

    let mut text = [0u16; 32];
    let mut size = std::mem::size_of_val(&text) as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if result.is_err() {
        return String::new();
    }
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

#[cfg(not(windows))]
pub fn windows_build() -> String {
    String::new()
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn the_build_number_is_a_number() {
        assert!(super::windows_build().parse::<u32>().unwrap() > 10_000);
    }
}
