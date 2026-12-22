use std::collections::HashMap;

use egui::epaint::{ClippedPrimitive, ImageData, Primitive, TextureId, Vertex};
use egui::TexturesDelta;

#[derive(Debug, Clone)]
struct CpuTexture {
    width: usize,
    height: usize,
    /// Premultiplied sRGB RGBA pixels (`width * height * 4`).
    pixels: Vec<u8>,
}

/// Zero-GPU pure-Rust software rasterizer for `egui` tessellated primitives, outputting
/// directly into a 32-bit BGRA Win32 DIB framebuffer (`[B, G, R, A]`).
/// Keeping rendering 100% CPU-based avoids permanently loading 40–100 MB of GPU driver DLLs
/// into a resident system tray application.
#[derive(Debug, Default)]
pub struct SoftwareRenderer {
    textures: HashMap<TextureId, CpuTexture>,
    /// What the framebuffer holds now, as long as no texture has changed since.
    last_frame: Option<Frame>,
}

#[derive(Debug)]
struct Frame {
    width: usize,
    height: usize,
    pixels_per_point: f32,
    clear_bgra: [u8; 4],
    primitives: Vec<ClippedPrimitive>,
}

impl Frame {
    fn looks_like(&self, other: &Frame) -> bool {
        let same = |(a, b): (&ClippedPrimitive, &ClippedPrimitive)| {
            a.clip_rect == b.clip_rect
                && match (&a.primitive, &b.primitive) {
                    (Primitive::Mesh(a), Primitive::Mesh(b)) => a == b,
                    _ => false,
                }
        };
        self.width == other.width
            && self.height == other.height
            && self.pixels_per_point == other.pixels_per_point
            && self.clear_bgra == other.clear_bgra
            && self.primitives.len() == other.primitives.len()
            && self.primitives.iter().zip(&other.primitives).all(same)
    }
}

impl SoftwareRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply_textures_delta(&mut self, delta: &mut TexturesDelta) {
        if !delta.set.is_empty() {
            self.last_frame = None;
        }
        for (id, updates) in delta.set.drain() {
            for image_delta in updates {
                let (src_w, src_h, src_pixels) = extract_premultiplied_rgba(&image_delta.image);
                if let Some([pos_x, pos_y]) = image_delta.pos {
                    if let Some(tex) = self.textures.get_mut(&id) {
                        if pos_x >= tex.width || pos_y >= tex.height {
                            continue;
                        }
                        for row in 0..src_h {
                            let dst_y = pos_y + row;
                            if dst_y >= tex.height {
                                break;
                            }
                            let copy_w = src_w.min(tex.width.saturating_sub(pos_x));
                            let src_off = row * src_w * 4;
                            let dst_off = (dst_y * tex.width + pos_x) * 4;
                            tex.pixels[dst_off..dst_off + copy_w * 4]
                                .copy_from_slice(&src_pixels[src_off..src_off + copy_w * 4]);
                        }
                    }
                } else {
                    self.textures.insert(
                        id,
                        CpuTexture {
                            width: src_w,
                            height: src_h,
                            pixels: src_pixels,
                        },
                    );
                }
            }
        }
    }

    pub fn free_textures(&mut self, delta: &mut TexturesDelta) {
        for id in delta.free.drain() {
            self.textures.remove(&id);
        }
    }

    /// Makes the next `paint_if_changed` draw, for when it gets a new framebuffer.
    pub fn forget_last_frame(&mut self) {
        self.last_frame = None;
    }

    /// Draws unless the framebuffer, which must be the one from the last call, already shows
    /// exactly this. Returns whether it drew.
    pub fn paint_if_changed(
        &mut self,
        width: usize,
        height: usize,
        pixels_per_point: f32,
        clear_bgra: [u8; 4],
        primitives: Vec<ClippedPrimitive>,
        out_bgra: &mut [u8],
    ) -> bool {
        let frame = Frame {
            width,
            height,
            pixels_per_point,
            clear_bgra,
            primitives,
        };
        if self
            .last_frame
            .as_ref()
            .is_some_and(|last| last.looks_like(&frame))
        {
            return false;
        }
        self.paint(
            width,
            height,
            pixels_per_point,
            clear_bgra,
            &frame.primitives,
            out_bgra,
        );
        self.last_frame = Some(frame);
        true
    }

    pub fn paint(
        &mut self,
        width: usize,
        height: usize,
        pixels_per_point: f32,
        clear_bgra: [u8; 4],
        primitives: &[ClippedPrimitive],
        out_bgra: &mut [u8],
    ) {
        if width == 0 || height == 0 || out_bgra.len() < width * height * 4 {
            return;
        }

        // Fill clear background
        for px in out_bgra[..width * height * 4].as_chunks_mut::<4>().0 {
            px.copy_from_slice(&clear_bgra);
        }

        for ClippedPrimitive {
            clip_rect,
            primitive,
        } in primitives
        {
            let Primitive::Mesh(mesh) = primitive else {
                continue;
            };
            if mesh.indices.len() < 3 || mesh.vertices.is_empty() {
                continue;
            }

            let min_x = (clip_rect.min.x * pixels_per_point).floor().max(0.0) as i32;
            let min_y = (clip_rect.min.y * pixels_per_point).floor().max(0.0) as i32;
            let max_x = (clip_rect.max.x * pixels_per_point)
                .ceil()
                .min(width as f32) as i32;
            let max_y = (clip_rect.max.y * pixels_per_point)
                .ceil()
                .min(height as f32) as i32;
            if min_x >= max_x || min_y >= max_y {
                continue;
            }

            let texture = self.textures.get(&mesh.texture_id);

            // Fast-path: detect axis-aligned quads (pairs of triangles sharing a 4-vertex rect)
            let mut idx = 0usize;
            while idx + 2 < mesh.indices.len() {
                if idx + 5 < mesh.indices.len()
                    && try_rasterize_quad(
                        &mesh.vertices,
                        &mesh.indices[idx..idx + 6],
                        pixels_per_point,
                        min_x,
                        min_y,
                        max_x,
                        max_y,
                        width,
                        texture,
                        out_bgra,
                    )
                {
                    idx += 6;
                    continue;
                }

                let i0 = mesh.indices[idx] as usize;
                let i1 = mesh.indices[idx + 1] as usize;
                let i2 = mesh.indices[idx + 2] as usize;
                if i0 < mesh.vertices.len() && i1 < mesh.vertices.len() && i2 < mesh.vertices.len()
                {
                    rasterize_triangle(
                        &mesh.vertices[i0],
                        &mesh.vertices[i1],
                        &mesh.vertices[i2],
                        pixels_per_point,
                        min_x,
                        min_y,
                        max_x,
                        max_y,
                        width,
                        texture,
                        out_bgra,
                    );
                }
                idx += 3;
            }
        }
    }
}

fn extract_premultiplied_rgba(image: &ImageData) -> (usize, usize, Vec<u8>) {
    match image {
        ImageData::Color(color_img) => {
            let [w, h] = color_img.resolution();
            let mut out = Vec::with_capacity(w * h * 4);
            for c in color_img.pixels() {
                out.extend_from_slice(&c.to_array());
            }
            (w, h, out)
        }
    }
}
#[inline(always)]
fn mul_u8(a: u8, b: u8) -> u8 {
    ((u16::from(a) * u16::from(b) + 127) / 255) as u8
}

#[inline(always)]
fn blend_premul_over_bgra(dst: &mut [u8], sr: u8, sg: u8, sb: u8, sa: u8) {
    if sa == 0 {
        return;
    }
    if sa == 255 {
        dst[0] = sb;
        dst[1] = sg;
        dst[2] = sr;
        dst[3] = 255;
        return;
    }
    let inv = 255 - u16::from(sa);
    dst[0] = sb.saturating_add(((u16::from(dst[0]) * inv + 127) / 255) as u8);
    dst[1] = sg.saturating_add(((u16::from(dst[1]) * inv + 127) / 255) as u8);
    dst[2] = sr.saturating_add(((u16::from(dst[2]) * inv + 127) / 255) as u8);
    dst[3] = sa.saturating_add(((u16::from(dst[3]) * inv + 127) / 255) as u8);
}

/// Blends one colour over a run of pixels.
fn fill_span(row: &mut [u8], [r, g, b, a]: [u8; 4]) {
    let pixels = row.as_chunks_mut::<4>().0;
    if a == 255 {
        pixels.fill([b, g, r, 255]);
    } else if a != 0 {
        for px in pixels {
            blend_premul_over_bgra(px, r, g, b, a);
        }
    }
}

#[inline(always)]
fn sample_texture_bilinear(tex: &CpuTexture, u: f32, v: f32) -> [u8; 4] {
    if tex.width == 0 || tex.height == 0 {
        return [255, 255, 255, 255];
    }
    let fx = (u * tex.width as f32 - 0.5).clamp(0.0, (tex.width - 1) as f32);
    let fy = (v * tex.height as f32 - 0.5).clamp(0.0, (tex.height - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(tex.width - 1);
    let y1 = (y0 + 1).min(tex.height - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    if tx < 0.001 && ty < 0.001 {
        let idx = (y0 * tex.width + x0) * 4;
        return [
            tex.pixels[idx],
            tex.pixels[idx + 1],
            tex.pixels[idx + 2],
            tex.pixels[idx + 3],
        ];
    }

    let i00 = (y0 * tex.width + x0) * 4;
    let i10 = (y0 * tex.width + x1) * 4;
    let i01 = (y1 * tex.width + x0) * 4;
    let i11 = (y1 * tex.width + x1) * 4;

    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;

    let mut out = [0u8; 4];
    for c in 0..4 {
        let val = tex.pixels[i00 + c] as f32 * w00
            + tex.pixels[i10 + c] as f32 * w10
            + tex.pixels[i01 + c] as f32 * w01
            + tex.pixels[i11 + c] as f32 * w11;
        out[c] = (val + 0.5).clamp(0.0, 255.0) as u8;
    }
    out
}

/// Fast-path rasterizer for uniform-color axis-aligned quads (e.g. `egui` glyphs, solid rects,
/// icons). Matches the standard `egui` quad index layout `[a, b, c, a, c, d]` where all 4
/// vertices share the same color and form an axis-aligned rectangle.
#[allow(clippy::too_many_arguments)]
fn try_rasterize_quad(
    vertices: &[Vertex],
    tri_pair: &[u32],
    ppp: f32,
    clip_min_x: i32,
    clip_min_y: i32,
    clip_max_x: i32,
    clip_max_y: i32,
    fb_width: usize,
    texture: Option<&CpuTexture>,
    out_bgra: &mut [u8],
) -> bool {
    let i0 = tri_pair[0] as usize;
    let i1 = tri_pair[1] as usize;
    let i2 = tri_pair[2] as usize;
    let i3 = tri_pair[3] as usize;
    let i4 = tri_pair[4] as usize;
    let i5 = tri_pair[5] as usize;
    if i0 != i3 || i2 != i4 {
        return false;
    }
    if i0 >= vertices.len() || i1 >= vertices.len() || i2 >= vertices.len() || i5 >= vertices.len()
    {
        return false;
    }
    let v0 = &vertices[i0];
    let v1 = &vertices[i1];
    let v2 = &vertices[i2];
    let v3 = &vertices[i5];
    if v0.color != v1.color || v0.color != v2.color || v0.color != v3.color {
        return false;
    }
    // Check axis-aligned rectangle: (v0=TL, v1=TR, v2=BR, v3=BL)
    let eps = 1e-3;
    if (v0.pos.y - v1.pos.y).abs() > eps
        || (v2.pos.y - v3.pos.y).abs() > eps
        || (v0.pos.x - v3.pos.x).abs() > eps
        || (v1.pos.x - v2.pos.x).abs() > eps
    {
        return false;
    }
    if v1.pos.x <= v0.pos.x || v2.pos.y <= v0.pos.y {
        return false;
    }
    if (v0.uv.y - v1.uv.y).abs() > eps
        || (v2.uv.y - v3.uv.y).abs() > eps
        || (v0.uv.x - v3.uv.x).abs() > eps
        || (v1.uv.x - v2.uv.x).abs() > eps
    {
        return false;
    }

    let x0 = v0.pos.x * ppp;
    let y0 = v0.pos.y * ppp;
    let x1 = v1.pos.x * ppp;
    let y1 = v2.pos.y * ppp;

    let start_x = (x0.ceil() as i32).max(clip_min_x);
    let end_x = (x1.ceil() as i32).min(clip_max_x);
    let start_y = (y0.ceil() as i32).max(clip_min_y);
    let end_y = (y1.ceil() as i32).min(clip_max_y);
    if start_x >= end_x || start_y >= end_y {
        return true;
    }

    let [vr, vg, vb, va] = v0.color.to_array();
    let untextured = v0.uv.x == 0.0
        && v0.uv.y == 0.0
        && v1.uv.x == 0.0
        && v1.uv.y == 0.0
        && v2.uv.x == 0.0
        && v2.uv.y == 0.0;

    if untextured || texture.is_none() {
        for y in start_y..end_y {
            let row_off = (y as usize) * fb_width * 4;
            let row = row_off + start_x as usize * 4..row_off + end_x as usize * 4;
            fill_span(&mut out_bgra[row], [vr, vg, vb, va]);
        }
        return true;
    }

    let tex = texture.expect("checked some");
    let inv_w = 1.0 / (x1 - x0);
    let inv_h = 1.0 / (y1 - y0);
    let du = v1.uv.x - v0.uv.x;
    let dv = v2.uv.y - v0.uv.y;

    for y in start_y..end_y {
        let v = v0.uv.y + (((y as f32 + 0.5) - y0) * inv_h) * dv;
        let row_off = (y as usize) * fb_width * 4;
        for x in start_x..end_x {
            let u = v0.uv.x + (((x as f32 + 0.5) - x0) * inv_w) * du;
            let [tr, tg, tb, ta] = sample_texture_bilinear(tex, u, v);
            let sa = mul_u8(ta, va);
            if sa == 0 {
                continue;
            }
            let sr = mul_u8(tr, vr);
            let sg = mul_u8(tg, vg);
            let sb = mul_u8(tb, vb);
            let off = row_off + (x as usize) * 4;
            blend_premul_over_bgra(&mut out_bgra[off..off + 4], sr, sg, sb, sa);
        }
    }
    true
}

#[inline(always)]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32) -> f32 {
    (cx - ax) * (by - ay) - (cy - ay) * (bx - ax)
}

#[allow(clippy::too_many_arguments)]
fn rasterize_triangle(
    v0: &Vertex,
    v1: &Vertex,
    v2: &Vertex,
    ppp: f32,
    clip_min_x: i32,
    clip_min_y: i32,
    clip_max_x: i32,
    clip_max_y: i32,
    fb_width: usize,
    texture: Option<&CpuTexture>,
    out_bgra: &mut [u8],
) {
    let x0 = v0.pos.x * ppp;
    let y0 = v0.pos.y * ppp;
    let x1 = v1.pos.x * ppp;
    let y1 = v1.pos.y * ppp;
    let x2 = v2.pos.x * ppp;
    let y2 = v2.pos.y * ppp;

    let area = edge_fn(x0, y0, x1, y1, x2, y2);
    if area.abs() < 1e-4 {
        return;
    }

    let (x0, y0, v0, x1, y1, v1, x2, y2, v2, area) = if area < 0.0 {
        (x0, y0, v0, x2, y2, v2, x1, y1, v1, -area)
    } else {
        (x0, y0, v0, x1, y1, v1, x2, y2, v2, area)
    };

    let min_x = (x0.min(x1).min(x2).floor() as i32).max(clip_min_x);
    let max_x = (x0.max(x1).max(x2).ceil() as i32).min(clip_max_x);
    let min_y = (y0.min(y1).min(y2).floor() as i32).max(clip_min_y);
    let max_y = (y0.max(y1).max(y2).ceil() as i32).min(clip_max_y);
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    let inv_area = 1.0 / area;
    let c0 = v0.color.to_array();
    let c1 = v1.color.to_array();
    let c2 = v2.color.to_array();
    let uniform_color = c0 == c1 && c0 == c2;
    let untextured = v0.uv.x == 0.0
        && v0.uv.y == 0.0
        && v1.uv.x == 0.0
        && v1.uv.y == 0.0
        && v2.uv.x == 0.0
        && v2.uv.y == 0.0;

    for py in min_y..max_y {
        let fy = py as f32 + 0.5;
        let row_off = (py as usize) * fb_width * 4;
        let inside = |px: i32| {
            let fx = px as f32 + 0.5;
            edge_fn(x1, y1, x2, y2, fx, fy) >= 0.0
                && edge_fn(x2, y2, x0, y0, fx, fy) >= 0.0
                && edge_fn(x0, y0, x1, y1, fx, fy) >= 0.0
        };
        // A row of a triangle is one run of pixels. Estimate its ends from the edges, one pixel
        // too wide, then let the exact test decide: long thin triangles are mostly empty space.
        let (mut from, mut to) = (min_x as f32, max_x as f32);
        for (ax, ay, bx, by) in [(x1, y1, x2, y2), (x2, y2, x0, y0), (x0, y0, x1, y1)] {
            let slope = by - ay;
            let crossing = ax + (fy - ay) * (bx - ax) / slope;
            if slope > 0.0 {
                from = from.max(crossing - 2.0);
            } else if slope < 0.0 {
                to = to.min(crossing + 2.0);
            }
        }
        let (mut from, mut to) = (from.floor() as i32, to.ceil() as i32);
        while from < to && !inside(from) {
            from += 1;
        }
        while from < to && !inside(to - 1) {
            to -= 1;
        }
        if from >= to {
            continue;
        }
        if uniform_color && (untextured || texture.is_none()) {
            let row = row_off + from as usize * 4..row_off + to as usize * 4;
            fill_span(&mut out_bgra[row], c0);
            continue;
        }
        for px in from..to {
            let fx = px as f32 + 0.5;
            let w0 = edge_fn(x1, y1, x2, y2, fx, fy);
            let w1 = edge_fn(x2, y2, x0, y0, fx, fy);
            let w2 = edge_fn(x0, y0, x1, y1, fx, fy);

            let l0 = w0 * inv_area;
            let l1 = w1 * inv_area;
            let l2 = w2 * inv_area;

            let (vr, vg, vb, va) = if uniform_color {
                (c0[0], c0[1], c0[2], c0[3])
            } else {
                (
                    (c0[0] as f32 * l0 + c1[0] as f32 * l1 + c2[0] as f32 * l2 + 0.5)
                        .clamp(0.0, 255.0) as u8,
                    (c0[1] as f32 * l0 + c1[1] as f32 * l1 + c2[1] as f32 * l2 + 0.5)
                        .clamp(0.0, 255.0) as u8,
                    (c0[2] as f32 * l0 + c1[2] as f32 * l1 + c2[2] as f32 * l2 + 0.5)
                        .clamp(0.0, 255.0) as u8,
                    (c0[3] as f32 * l0 + c1[3] as f32 * l1 + c2[3] as f32 * l2 + 0.5)
                        .clamp(0.0, 255.0) as u8,
                )
            };

            let (sr, sg, sb, sa) = match texture {
                Some(tex) if !untextured => {
                    let u = v0.uv.x * l0 + v1.uv.x * l1 + v2.uv.x * l2;
                    let v = v0.uv.y * l0 + v1.uv.y * l1 + v2.uv.y * l2;
                    let [tr, tg, tb, ta] = sample_texture_bilinear(tex, u, v);
                    (
                        mul_u8(tr, vr),
                        mul_u8(tg, vg),
                        mul_u8(tb, vb),
                        mul_u8(ta, va),
                    )
                }
                _ => (vr, vg, vb, va),
            };

            let off = row_off + (px as usize) * 4;
            blend_premul_over_bgra(&mut out_bgra[off..off + 4], sr, sg, sb, sa);
        }
    }
}
