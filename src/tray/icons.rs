use std::collections::HashMap;
use std::sync::Mutex;

use crate::config::rates::is_valid_polling_rate;

pub const ASSET_125: &[u8] = include_bytes!("../assets/125.png");
pub const ASSET_250: &[u8] = include_bytes!("../assets/250.png");
pub const ASSET_500: &[u8] = include_bytes!("../assets/500.png");
pub const ASSET_1000: &[u8] = include_bytes!("../assets/1000.png");
pub const ASSET_2000: &[u8] = include_bytes!("../assets/2000.png");
pub const ASSET_4000: &[u8] = include_bytes!("../assets/4000.png");
pub const ASSET_8000: &[u8] = include_bytes!("../assets/8000a.png");
pub const ASSET_LOADING: &[u8] = include_bytes!("../assets/loading.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Rgba,
    Bgra,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub pixels: Vec<u8>,
}

/// Exact Razer Synapse polling-rate colors (with 250 Hz midway between magenta and blue).
pub fn polling_rate_color_rgb(rate: u32) -> Option<(u8, u8, u8)> {
    match rate {
        125 => Some((0x8B, 0x00, 0xFF)),  // #8B00FF
        250 => Some((0x46, 0x00, 0xFF)),  // #4600FF
        500 => Some((0x00, 0x00, 0xFF)),  // #0000FF
        1000 => Some((0x00, 0xFF, 0x00)), // #00FF00
        2000 => Some((0xFF, 0xFF, 0x00)), // #FFFF00
        4000 => Some((0xFF, 0x7F, 0x00)), // #FF7F00
        8000 => Some((0xFF, 0x00, 0x00)), // #FF0000
        _ => None,
    }
}

pub fn polling_rate_color_hex(rate: u32) -> Option<&'static str> {
    match rate {
        125 => Some("#8B00FF"),
        250 => Some("#4600FF"),
        500 => Some("#0000FF"),
        1000 => Some("#00FF00"),
        2000 => Some("#FFFF00"),
        4000 => Some("#FF7F00"),
        8000 => Some("#FF0000"),
        _ => None,
    }
}

pub fn template_for_rate(rate: u32) -> Option<String> {
    if !is_valid_polling_rate(rate) {
        return None;
    }
    if rate == 8000 {
        Some("8000a.png".to_string())
    } else {
        Some(format!("{rate}.png"))
    }
}

pub fn get_polling_rate_from_icon_path(icon_path: &str) -> Option<u32> {
    let base = icon_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(icon_path)
        .to_ascii_lowercase();
    let stem = base.strip_suffix(".png")?;
    let digits = stem.strip_suffix('a').unwrap_or(stem);
    let rate: u32 = digits.parse().ok()?;
    if is_valid_polling_rate(rate) {
        Some(rate)
    } else {
        None
    }
}

pub fn detect_pixel_format(bitmap: &[u8]) -> Option<PixelFormat> {
    for px in bitmap.as_chunks::<4>().0 {
        if px[3] < 200 {
            continue;
        }
        if px[0] > 200 && px[1] < 50 && px[2] < 50 {
            return Some(PixelFormat::Rgba);
        }
        if px[2] > 200 && px[1] < 50 && px[0] < 50 {
            return Some(PixelFormat::Bgra);
        }
    }
    None
}

/// Non-mutating premultiplied-alpha tint in either RGBA or BGRA pixel order.
pub fn tint_bitmap(src: &[u8], rgb: (u8, u8, u8), format: PixelFormat) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let (r, g, b) = rgb;
    for px in src.as_chunks::<4>().0 {
        let a = px[3];
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let pr = ((u32::from(r) * u32::from(a) + 127) / 255) as u8;
            let pg = ((u32::from(g) * u32::from(a) + 127) / 255) as u8;
            let pb = ((u32::from(b) * u32::from(a) + 127) / 255) as u8;
            match format {
                PixelFormat::Rgba => out.extend_from_slice(&[pr, pg, pb, a]),
                PixelFormat::Bgra => out.extend_from_slice(&[pb, pg, pr, a]),
            }
        }
    }
    out
}

fn glyph_4x9(ch: char) -> Option<[u8; 9]> {
    // 4-bit rows (bit 3 = left col, bit 0 = right col)
    match ch {
        '0' => Some([
            0b0110, 0b1001, 0b1001, 0b1001, 0b1001, 0b1001, 0b1001, 0b1001, 0b0110,
        ]),
        '1' => Some([
            0b0010, 0b0110, 0b1010, 0b0010, 0b0010, 0b0010, 0b0010, 0b0010, 0b1111,
        ]),
        '2' => Some([
            0b0110, 0b1001, 0b0001, 0b0001, 0b0010, 0b0100, 0b1000, 0b1000, 0b1111,
        ]),
        '4' => Some([
            0b1001, 0b1001, 0b1001, 0b1001, 0b1111, 0b0001, 0b0001, 0b0001, 0b0001,
        ]),
        '5' => Some([
            0b1111, 0b1000, 0b1000, 0b1110, 0b0001, 0b0001, 0b0001, 0b1001, 0b0110,
        ]),
        '8' => Some([
            0b0110, 0b1001, 0b1001, 0b1001, 0b0110, 0b1001, 0b1001, 0b1001, 0b0110,
        ]),
        'K' => Some([
            0b1001, 0b1001, 0b1010, 0b1100, 0b1100, 0b1010, 0b1001, 0b1001, 0b1001,
        ]),
        _ => None,
    }
}

fn rate_short_label(rate: u32) -> Option<&'static str> {
    match rate {
        125 => Some("125"),
        250 => Some("250"),
        500 => Some("500"),
        1000 => Some("1K"),
        2000 => Some("2K"),
        4000 => Some("4K"),
        8000 => Some("8K"),
        _ => None,
    }
}

fn set_logical_pixel(
    buf: &mut [u8],
    size: usize,
    scale: usize,
    lx: usize,
    ly: usize,
    rgb: (u8, u8, u8),
    format: PixelFormat,
) {
    let (r, g, b) = rgb;
    for dy in 0..scale {
        let py = ly * scale + dy;
        for dx in 0..scale {
            let px = lx * scale + dx;
            let idx = (py * size + px) * 4;
            match format {
                PixelFormat::Rgba => {
                    buf[idx] = r;
                    buf[idx + 1] = g;
                    buf[idx + 2] = b;
                    buf[idx + 3] = 255;
                }
                PixelFormat::Bgra => {
                    buf[idx] = b;
                    buf[idx + 1] = g;
                    buf[idx + 2] = r;
                    buf[idx + 3] = 255;
                }
            }
        }
    }
}

/// Programmatically renders the CrazyLight polling-rate + battery icon on a 16x16 logical grid
/// (scaled to `16*scale x 16*scale`), matching `trayIcons.js` pixel-for-pixel:
/// - Rows 0..9: centered 4x9 glyphs (5px pitch) in Synapse rate color
/// - Rows 9..11: 2px transparent gap
/// - Rows 11..16: battery outline (`x=0..=14`, terminal nub `x=15, y=12..=14`) + fill (`x=1..=13`)
pub fn render_polling_battery_bitmap(
    rate: u32,
    battery_percent: Option<u8>,
    charging: bool,
    scale: u32,
    format: PixelFormat,
) -> Result<IconBitmap, String> {
    let label = rate_short_label(rate).ok_or_else(|| format!("Invalid polling rate: {rate}"))?;
    let rate_rgb =
        polling_rate_color_rgb(rate).ok_or_else(|| format!("Invalid polling rate: {rate}"))?;
    if let Some(pct) = battery_percent {
        if pct > 100 {
            return Err(format!("Invalid battery percentage: {pct}"));
        }
    } else if !charging {
        return Err("Invalid battery state: missing percentage while not charging".to_string());
    }
    if scale == 0 || scale > 4 {
        return Err(format!("Invalid icon scale: {scale}"));
    }

    let scale_usize = scale as usize;
    let size = 16 * scale_usize;
    let mut buf = vec![0u8; size * size * 4];

    // 1. Rate text in rows 0..9
    let chars: Vec<char> = label.chars().collect();
    let text_width = chars.len() * 5 - 1;
    let start_x = (16usize.saturating_sub(text_width)) / 2;
    for (ci, ch) in chars.iter().enumerate() {
        if let Some(rows) = glyph_4x9(*ch) {
            let base_x = start_x + ci * 5;
            for (ry, bits) in rows.iter().enumerate() {
                for cx in 0..4 {
                    if (bits & (1 << (3 - cx))) != 0 {
                        set_logical_pixel(
                            &mut buf,
                            size,
                            scale_usize,
                            base_x + cx,
                            ry,
                            rate_rgb,
                            format,
                        );
                    }
                }
            }
        }
    }

    // 2. Battery outline & fill in rows 11..16
    let low_battery = !charging && battery_percent.map(|p| p <= 20).unwrap_or(false);
    let outline_rgb = if low_battery {
        (0xFF, 0x50, 0x50)
    } else {
        (0xA0, 0xA0, 0xA0)
    };
    let fill_rgb = if low_battery {
        (0xFF, 0x50, 0x50)
    } else {
        (0x00, 0xFF, 0x00)
    };

    // Top & bottom border x=0..=14 at y=11, y=15
    for x in 0..=14 {
        set_logical_pixel(&mut buf, size, scale_usize, x, 11, outline_rgb, format);
        set_logical_pixel(&mut buf, size, scale_usize, x, 15, outline_rgb, format);
    }
    // Left & right border y=12..=14 at x=0, x=14
    for y in 12..=14 {
        set_logical_pixel(&mut buf, size, scale_usize, 0, y, outline_rgb, format);
        set_logical_pixel(&mut buf, size, scale_usize, 14, y, outline_rgb, format);
        // Terminal nub at x=15
        set_logical_pixel(&mut buf, size, scale_usize, 15, y, outline_rgb, format);
    }

    // Interior fill x=1..=13, y=12..=14
    match battery_percent {
        Some(0) => {}
        Some(pct) => {
            let filled = ((13.0 * f64::from(pct) / 100.0).round() as usize).clamp(1, 13);
            for y in 12..=14 {
                for x in 1..=filled {
                    set_logical_pixel(&mut buf, size, scale_usize, x, y, fill_rgb, format);
                }
            }
        }
        None => {
            // Charging without established baseline: odd-column vertical green stripes
            for y in 12..=14 {
                for x in (1..=13).step_by(2) {
                    set_logical_pixel(&mut buf, size, scale_usize, x, y, fill_rgb, format);
                }
            }
        }
    }

    Ok(IconBitmap {
        width: size as u32,
        height: size as u32,
        format,
        pixels: buf,
    })
}

pub fn decode_png_rgba(bytes: &[u8]) -> Result<IconBitmap, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG decode header failed: {e}"))?;
    let mut buf = vec![
        0u8;
        reader
            .output_buffer_size()
            .ok_or("PNG output size exceeds limits")?
    ];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG decode frame failed: {e}"))?;
    let raw = &buf[..info.buffer_size()];

    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => return Err(format!("Unsupported PNG color type: {other:?}")),
    };

    Ok(IconBitmap {
        width: info.width,
        height: info.height,
        format: PixelFormat::Rgba,
        pixels: rgba,
    })
}

pub fn load_colorized_rate_icon(rate: u32, format: PixelFormat) -> Result<IconBitmap, String> {
    let asset = match rate {
        125 => ASSET_125,
        250 => ASSET_250,
        500 => ASSET_500,
        1000 => ASSET_1000,
        2000 => ASSET_2000,
        4000 => ASSET_4000,
        8000 => ASSET_8000,
        _ => return Err(format!("Unsupported polling rate icon: {rate}")),
    };
    let rgb = polling_rate_color_rgb(rate).ok_or_else(|| format!("Unknown rate color: {rate}"))?;
    let decoded = decode_png_rgba(asset)?;
    let tinted = tint_bitmap(&decoded.pixels, rgb, format);
    Ok(IconBitmap {
        width: decoded.width,
        height: decoded.height,
        format,
        pixels: tinted,
    })
}

pub fn load_loading_icon(format: PixelFormat) -> Result<IconBitmap, String> {
    let decoded = decode_png_rgba(ASSET_LOADING)?;
    let pixels = match format {
        PixelFormat::Rgba => decoded.pixels,
        PixelFormat::Bgra => {
            let mut out = Vec::with_capacity(decoded.pixels.len());
            for px in decoded.pixels.as_chunks::<4>().0 {
                out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
            out
        }
    };
    Ok(IconBitmap {
        width: decoded.width,
        height: decoded.height,
        format,
        pixels,
    })
}

#[derive(Debug, Default)]
pub struct TrayIconBitmapCache {
    cache: Mutex<HashMap<String, IconBitmap>>,
}

impl TrayIconBitmapCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_or_render_battery(
        &self,
        rate: u32,
        battery_percent: Option<u8>,
        charging: bool,
        scale: u32,
        format: PixelFormat,
    ) -> Result<IconBitmap, String> {
        let key = format!("{rate}:{battery_percent:?}:{charging}:{scale}:{format:?}");
        if let Ok(guard) = self.cache.lock() {
            if let Some(bm) = guard.get(&key) {
                return Ok(bm.clone());
            }
        }
        let bm = render_polling_battery_bitmap(rate, battery_percent, charging, scale, format)?;
        if let Ok(mut guard) = self.cache.lock() {
            if guard.len() >= 32 {
                guard.clear();
            }
            guard.insert(key, bm.clone());
        }
        Ok(bm)
    }
}

#[cfg(windows)]
pub fn create_hicon_from_bgra(
    bitmap: &IconBitmap,
) -> Result<windows::Win32::UI::WindowsAndMessaging::HICON, String> {
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateDIBSection, DeleteObject, BITMAPV5HEADER, BI_BITFIELDS, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};

    debug_assert_eq!(bitmap.format, PixelFormat::Bgra);
    let w = bitmap.width as i32;
    let h = bitmap.height as i32;

    let header = BITMAPV5HEADER {
        bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: w,
        bV5Height: -h, // top-down
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        ..Default::default()
    };

    unsafe {
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbm_color = CreateDIBSection(
            None,
            &header as *const BITMAPV5HEADER as *const _,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        )
        .map_err(|e| format!("CreateDIBSection failed: {e}"))?;

        if bits_ptr.is_null() {
            let _ = DeleteObject(hbm_color.into());
            return Err("CreateDIBSection returned null pixel pointer".to_string());
        }
        std::ptr::copy_nonoverlapping(
            bitmap.pixels.as_ptr(),
            bits_ptr as *mut u8,
            bitmap.pixels.len(),
        );

        let hbm_mask = CreateBitmap(w, h, 1, 1, None);
        let icon_info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let hicon = CreateIconIndirect(&icon_info);
        let _ = DeleteObject(hbm_color.into());
        let _ = DeleteObject(hbm_mask.into());
        hicon.map_err(|e| format!("CreateIconIndirect failed: {e}"))
    }
}
