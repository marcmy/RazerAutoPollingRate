use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Style, Visuals};

pub const RAZER_GREEN: Color32 = Color32::from_rgb(0x44, 0xD6, 0x2C);
pub const RAZER_GREEN_DARK: Color32 = Color32::from_rgb(0x2E, 0xA8, 0x1B);
pub const DANGER_RED: Color32 = Color32::from_rgb(0xF9, 0x70, 0x66);
pub const AMBER_WARN: Color32 = Color32::from_rgb(0xF0, 0xA8, 0x30);
pub const TURBO_BLUE: Color32 = Color32::from_rgb(0x4E, 0xB8, 0xFF);

/// Exact sRGB color interpolation matching CSS `color-mix(in srgb, tint W%, base)`.
/// Returns an opaque `Color32` so tinted pills/cards never suffer from linear-alpha blowout.
pub fn mix_rgb(base: Color32, tint: Color32, weight: f32) -> Color32 {
    let w = weight.clamp(0.0, 1.0);
    let inv = 1.0 - w;
    let r = (f32::from(base.r()) * inv + f32::from(tint.r()) * w + 0.5).clamp(0.0, 255.0) as u8;
    let g = (f32::from(base.g()) * inv + f32::from(tint.g()) * w + 0.5).clamp(0.0, 255.0) as u8;
    let b = (f32::from(base.b()) * inv + f32::from(tint.b()) * w + 0.5).clamp(0.0, 255.0) as u8;
    Color32::from_rgb(r, g, b)
}

#[derive(Debug, Clone, Copy)]
pub struct AppPalette {
    pub dark: bool,
    pub bg_window: Color32,
    pub bg_sidebar: Color32,
    pub bg_card: Color32,
    pub bg_card_hover: Color32,
    pub bg_input: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text_primary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub accent_bg: Color32,
    pub accent_border: Color32,
    pub danger: Color32,
    pub warn: Color32,
    pub warn_bg: Color32,
    pub turbo: Color32,
    pub turbo_bg: Color32,
}

impl AppPalette {
    pub fn for_mode(dark: bool) -> Self {
        if dark {
            let bg_window = Color32::from_rgb(0x12, 0x12, 0x12);
            let text_primary = Color32::from_rgb(0xF2, 0xF4, 0xF7);
            Self {
                dark: true,
                bg_window,
                bg_sidebar: Color32::from_rgb(0x17, 0x17, 0x17),
                bg_card: Color32::from_rgb(0x1B, 0x1B, 0x1B),
                bg_card_hover: Color32::from_rgb(0x23, 0x23, 0x23),
                bg_input: Color32::from_rgb(0x25, 0x25, 0x25),
                border: Color32::from_rgb(0x2E, 0x2E, 0x2E),
                border_strong: Color32::from_rgb(0x44, 0x44, 0x44),
                text_primary,
                text_muted: Color32::from_rgb(0x9E, 0xA4, 0xAE),
                accent: RAZER_GREEN,
                accent_text: mix_rgb(text_primary, RAZER_GREEN, 0.72),
                accent_bg: mix_rgb(bg_window, RAZER_GREEN, 0.16),
                accent_border: mix_rgb(bg_window, RAZER_GREEN, 0.42),
                danger: DANGER_RED,
                warn: AMBER_WARN,
                warn_bg: mix_rgb(bg_window, AMBER_WARN, 0.16),
                turbo: TURBO_BLUE,
                turbo_bg: mix_rgb(bg_window, TURBO_BLUE, 0.16),
            }
        } else {
            let bg_window = Color32::from_rgb(0xF5, 0xF7, 0xFA);
            let text_primary = Color32::from_rgb(0x14, 0x18, 0x1F);
            Self {
                dark: false,
                bg_window,
                bg_sidebar: Color32::from_rgb(0xEC, 0xEF, 0xF4),
                bg_card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                bg_card_hover: Color32::from_rgb(0xF4, 0xF6, 0xFA),
                bg_input: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                border: Color32::from_rgb(0xD8, 0xDF, 0xE8),
                border_strong: Color32::from_rgb(0xB4, 0xBF, 0xCC),
                text_primary,
                text_muted: Color32::from_rgb(0x5A, 0x65, 0x74),
                accent: RAZER_GREEN_DARK,
                accent_text: Color32::from_rgb(0x1F, 0x7A, 0x12),
                accent_bg: mix_rgb(bg_window, RAZER_GREEN_DARK, 0.14),
                accent_border: mix_rgb(bg_window, RAZER_GREEN_DARK, 0.40),
                danger: Color32::from_rgb(0xC8, 0x30, 0x30),
                warn: Color32::from_rgb(0xB8, 0x6E, 0x0C),
                warn_bg: mix_rgb(bg_window, AMBER_WARN, 0.16),
                turbo: Color32::from_rgb(0x18, 0x78, 0xC8),
                turbo_bg: mix_rgb(bg_window, TURBO_BLUE, 0.16),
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
    visuals.widgets.inactive.bg_fill = palette.bg_input;
    visuals.widgets.inactive.weak_bg_fill = palette.bg_input;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, palette.border_strong);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
    visuals.widgets.hovered.bg_fill = palette.bg_card_hover;
    visuals.widgets.hovered.weak_bg_fill = palette.bg_card_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, palette.accent_border);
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
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    style.spacing.interact_size.y = 32.0;
    style.spacing.combo_height = 240.0;
    style.spacing.scroll.bar_width = 7.0;
    let theme = if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(theme);
    ctx.set_style_of(theme, style);

    palette
}
