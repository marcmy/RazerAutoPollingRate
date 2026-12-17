use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Style, Visuals};

pub const RAZER_GREEN: Color32 = Color32::from_rgb(0x44, 0xD6, 0x2C);
pub const RAZER_GREEN_DARK: Color32 = Color32::from_rgb(0x2E, 0xA8, 0x1B);
pub const DANGER_RED: Color32 = Color32::from_rgb(0xE0, 0x52, 0x52);
pub const AMBER_WARN: Color32 = Color32::from_rgb(0xF0, 0xA8, 0x30);

#[derive(Debug, Clone, Copy)]
pub struct AppPalette {
    pub dark: bool,
    pub bg_window: Color32,
    pub bg_sidebar: Color32,
    pub bg_card: Color32,
    pub bg_card_hover: Color32,
    pub bg_input: Color32,
    pub border: Color32,
    pub text_primary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_bg: Color32,
    pub danger: Color32,
    pub warn: Color32,
}

impl AppPalette {
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                bg_window: Color32::from_rgb(0x14, 0x16, 0x19),
                bg_sidebar: Color32::from_rgb(0x10, 0x12, 0x15),
                bg_card: Color32::from_rgb(0x1C, 0x20, 0x25),
                bg_card_hover: Color32::from_rgb(0x23, 0x28, 0x2F),
                bg_input: Color32::from_rgb(0x12, 0x15, 0x19),
                border: Color32::from_rgb(0x2C, 0x32, 0x3A),
                text_primary: Color32::from_rgb(0xEC, 0xF0, 0xF4),
                text_muted: Color32::from_rgb(0x96, 0xA0, 0xAC),
                accent: RAZER_GREEN,
                accent_bg: Color32::from_rgba_unmultiplied(0x44, 0xD6, 0x2C, 28),
                danger: DANGER_RED,
                warn: AMBER_WARN,
            }
        } else {
            Self {
                dark: false,
                bg_window: Color32::from_rgb(0xF5, 0xF7, 0xFA),
                bg_sidebar: Color32::from_rgb(0xEB, 0xEF, 0xF4),
                bg_card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                bg_card_hover: Color32::from_rgb(0xF8, 0xFA, 0xFC),
                bg_input: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                border: Color32::from_rgb(0xD8, 0xDF, 0xE8),
                text_primary: Color32::from_rgb(0x14, 0x18, 0x1F),
                text_muted: Color32::from_rgb(0x5A, 0x65, 0x74),
                accent: RAZER_GREEN_DARK,
                accent_bg: Color32::from_rgba_unmultiplied(0x2E, 0xA8, 0x1B, 28),
                danger: Color32::from_rgb(0xC8, 0x30, 0x30),
                warn: Color32::from_rgb(0xC4, 0x7A, 0x10),
            }
        }
    }

    pub fn clear_bgra(&self) -> [u8; 4] {
        [
            self.bg_window.b(),
            self.bg_window.g(),
            self.bg_window.r(),
            255,
        ]
    }
}

#[cfg(windows)]
pub fn system_prefers_dark_mode() -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    };

    let subkey: Vec<u16> =
        OsStr::new(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
    let value: Vec<u16> = OsStr::new("AppsUseLightTheme")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return true;
        }
        let mut data = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(value.as_ptr()),
            None,
            None,
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok {
            data == 0
        } else {
            true
        }
    }
}

#[cfg(not(windows))]
pub fn system_prefers_dark_mode() -> bool {
    true
}

#[cfg(windows)]
pub fn apply_dwm_dark_titlebar(hwnd: windows::Win32::Foundation::HWND, dark: bool) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};

    let flag: i32 = i32::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &flag as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn configure_egui_context(ctx: &egui::Context, dark: bool) -> AppPalette {
    let mut fonts = FontDefinitions::default();
    if let Ok(segoe_bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts.font_data.insert(
            "segoe_ui".to_string(),
            std::sync::Arc::new(FontData::from_owned(segoe_bytes)),
        );
        if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
            prop.insert(0, "segoe_ui".to_string());
        }
    }
    if let Ok(mono_bytes) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts.font_data.insert(
            "consolas".to_string(),
            std::sync::Arc::new(FontData::from_owned(mono_bytes)),
        );
        if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
            mono.insert(0, "consolas".to_string());
        }
    }
    ctx.set_fonts(fonts);

    let palette = AppPalette::for_mode(dark);
    let mut visuals = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.window_fill = palette.bg_window;
    visuals.panel_fill = palette.bg_window;
    visuals.extreme_bg_color = palette.bg_input;
    visuals.faint_bg_color = palette.bg_card;
    visuals.selection.bg_fill = palette.accent_bg;
    visuals.selection.stroke = Stroke::new(1.2_f32, palette.accent);
    visuals.override_text_color = Some(palette.text_primary);
    visuals.widgets.noninteractive.bg_fill = palette.bg_card;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);
    visuals.widgets.inactive.bg_fill = palette.bg_card;
    visuals.widgets.inactive.weak_bg_fill = palette.bg_card;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
    visuals.widgets.hovered.bg_fill = palette.bg_card_hover;
    visuals.widgets.hovered.weak_bg_fill = palette.bg_card_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, palette.accent);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
    visuals.widgets.active.bg_fill = palette.accent_bg;
    visuals.widgets.active.bg_stroke = Stroke::new(1.2_f32, palette.accent);
    visuals.widgets.active.corner_radius = CornerRadius::same(7);
    visuals.window_corner_radius = CornerRadius::same(10);

    let mut style = Style {
        visuals,
        ..Default::default()
    };
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.scroll.bar_width = 7.0;
    ctx.set_style(style);

    palette
}
