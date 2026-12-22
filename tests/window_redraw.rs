//! The settings window must cost nothing while nobody touches it, and little while they do.

use std::time::Duration;

use egui::epaint::{ClippedPrimitive, Mesh, Primitive, Vertex};
use egui::{pos2, vec2, Color32, Context, Modifiers, Pos2, RawInput, Rect, TextureId, ViewportId};
use razerautopollingrate::ui::rasterizer::SoftwareRenderer;
use razerautopollingrate::ui::win32_host::modifiers_event;

#[test]
fn an_untouched_window_stops_redrawing() {
    let ctx = Context::default();
    let mut known = None;
    let mut delay = Duration::ZERO;
    for frame in 0..10 {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0))),
            time: Some(f64::from(frame)),
            events: modifiers_event(&mut known, Modifiers::default())
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let _ = ui.button("Button");
        });
        output.textures_delta.clear();
        delay = output.viewport_output[&ViewportId::ROOT].repaint_delay;
    }
    assert!(delay > Duration::from_secs(3600), "{delay:?}");
}

#[test]
fn modifiers_are_sent_when_they_change() {
    let mut known = None;
    let none = Modifiers::default();
    let sent: Vec<bool> = [none, none, Modifiers::SHIFT, Modifiers::SHIFT, none]
        .into_iter()
        .map(|now| modifiers_event(&mut known, now).is_some())
        .collect();
    assert_eq!(sent, [true, false, true, false, true]);
}

fn triangle(points: [Pos2; 3], size: f32) -> ClippedPrimitive {
    let vertices = points.map(|pos| Vertex {
        pos,
        uv: Pos2::ZERO,
        color: Color32::WHITE,
    });
    ClippedPrimitive {
        clip_rect: Rect::from_min_size(Pos2::ZERO, vec2(size, size)),
        primitive: Primitive::Mesh(Mesh {
            indices: vec![0, 1, 2],
            vertices: vertices.to_vec(),
            texture_id: TextureId::default(),
        }),
    }
}

#[test]
fn triangles_cover_exactly_the_pixels_inside_their_edges() {
    const SIZE: usize = 64;
    let mut seed = 1u32;
    // From outside the framebuffer on both sides, on whole, half and odd positions.
    let mut coordinate = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((seed >> 16) % 800) as f32 / 8.0 - 18.0
    };
    let mut renderer = SoftwareRenderer::new();
    let mut pixels = vec![0u8; SIZE * SIZE * 4];
    for case in 0..2_000 {
        let mut p = [(); 3].map(|()| pos2(coordinate(), coordinate()));
        if case % 4 == 0 {
            // Long and thin, like the ones that make up rounded corners.
            p[2] = p[1] + vec2(0.125, 0.5);
        }
        let edge =
            |a: Pos2, b: Pos2, c: Pos2| (c.x - a.x) * (b.y - a.y) - (c.y - a.y) * (b.x - a.x);
        let area = edge(p[0], p[1], p[2]);
        if area == 0.0 {
            continue;
        }
        if area < 0.0 {
            p.swap(1, 2);
        }
        renderer.paint(
            SIZE,
            SIZE,
            1.0,
            [0, 0, 0, 255],
            &[triangle(p, SIZE as f32)],
            &mut pixels,
        );
        for (i, pixel) in pixels.chunks(4).enumerate() {
            let at = pos2((i % SIZE) as f32 + 0.5, (i / SIZE) as f32 + 0.5);
            let inside = (0..3).all(|k| edge(p[k], p[(k + 1) % 3], at) >= 0.0);
            assert_eq!(pixel[0] == 255, inside, "{p:?} at {at:?}");
        }
    }
}

#[test]
fn an_unchanged_frame_is_not_drawn_again() {
    let mut renderer = SoftwareRenderer::new();
    let mut pixels = vec![0u8; 16 * 16 * 4];
    let shape = |x| {
        vec![triangle(
            [pos2(x, 1.0), pos2(1.0, 9.0), pos2(9.0, 9.0)],
            16.0,
        )]
    };
    let mut paint = |renderer: &mut SoftwareRenderer, x| {
        renderer.paint_if_changed(16, 16, 1.0, [0, 0, 0, 255], shape(x), &mut pixels)
    };
    assert!(paint(&mut renderer, 1.0));
    assert!(!paint(&mut renderer, 1.0));
    assert!(paint(&mut renderer, 2.0));
    renderer.forget_last_frame();
    assert!(paint(&mut renderer, 2.0));
}
