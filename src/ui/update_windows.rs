use std::sync::{Arc, Mutex};

use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke, Vec2,
};

use crate::platform::dialogs::open_external_url;
use crate::ui::theme::AppPalette;
use crate::ui::win32_host::{EguiWindowContent, WindowControl};
use crate::updater::client::FULL_CHANGELOG_URL;
use crate::updater::version::ChangelogEntry;

pub fn format_byte_count(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        let kb = ((bytes as f64 / 1024.0).round() as u64).max(1);
        format!("{kb} KB")
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

// ============================================================================
// 1. Update Prompt Window (440x230, alwaysOnTop)
// ============================================================================

pub struct UpdatePromptContent {
    version: String,
    current_version: String,
    on_choice: Option<Box<dyn FnOnce(bool)>>,
}

impl UpdatePromptContent {
    pub fn new(
        version: String,
        current_version: String,
        on_choice: impl FnOnce(bool) + 'static,
    ) -> Self {
        Self {
            version,
            current_version,
            on_choice: Some(Box::new(on_choice)),
        }
    }

    fn emit(&mut self, install: bool) {
        if let Some(cb) = self.on_choice.take() {
            cb(install);
        }
    }
}

impl EguiWindowContent for UpdatePromptContent {
    fn ui(&mut self, root: &mut egui::Ui, palette: &AppPalette, _hwnd: isize) -> WindowControl {
        let context = root.ctx().clone();
        let ctx = &context;
        let mut control = WindowControl::default();

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.emit(false);
            control.close_requested = true;
            return control;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
            self.emit(true);
            control.close_requested = true;
            return control;
        }

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg_window)
                    .inner_margin(Margin::same(22)),
            )
            .show(root, |ui| {
                ui.label(
                    RichText::new("Update available")
                        .strong()
                        .size(18.0)
                        .color(palette.text_primary),
                );
                ui.add_space(10.0);
                ui.label(
                    RichText::new(format!(
                        "Razer Auto Polling Rate {} is available.",
                        self.version
                    ))
                    .size(13.5)
                    .color(palette.text_primary),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("Current version: {}", self.current_version))
                        .size(12.5)
                        .color(palette.text_muted),
                );

                ui.with_layout(Layout::bottom_up(Align::RIGHT), |ui| {
                    ui.horizontal(|ui| {
                        let install_btn = egui::Button::new(
                            RichText::new("Download & Install")
                                .strong()
                                .color(Color32::from_rgb(0x0B, 0x12, 0x0B)),
                        )
                        .fill(palette.accent);
                        if ui.add(install_btn).clicked() {
                            self.emit(true);
                            control.close_requested = true;
                        }
                        if ui.button("Later").clicked() {
                            self.emit(false);
                            control.close_requested = true;
                        }
                    });
                });
            });

        control
    }

    fn on_closed(&mut self) {
        self.emit(false);
    }
}

// ============================================================================
// 2. Update Progress Window (420x176, non-closable + Windows Taskbar progress)
// ============================================================================

#[derive(Debug, Clone)]
pub struct UpdateProgressState {
    pub version: String,
    pub status: String,
    pub detail: String,
    pub fraction: Option<f64>,
}

pub struct UpdateProgressContent {
    state: Arc<Mutex<UpdateProgressState>>,
}

impl UpdateProgressContent {
    pub fn new(state: Arc<Mutex<UpdateProgressState>>) -> Self {
        Self { state }
    }
}

impl EguiWindowContent for UpdateProgressContent {
    fn ui(&mut self, root: &mut egui::Ui, palette: &AppPalette, _hwnd: isize) -> WindowControl {
        let context = root.ctx().clone();
        let ctx = &context;
        let snap = self
            .state
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| UpdateProgressState {
                version: String::new(),
                status: "Working…".to_string(),
                detail: String::new(),
                fraction: None,
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg_window)
                    .inner_margin(Margin::same(22)),
            )
            .show(root, |ui| {
                ui.label(
                    RichText::new("Installing update")
                        .strong()
                        .size(17.0)
                        .color(palette.text_primary),
                );
                ui.label(
                    RichText::new(format!("Version {}", snap.version))
                        .size(12.0)
                        .color(palette.text_muted),
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(&snap.status)
                        .size(13.0)
                        .color(palette.text_primary),
                );
                ui.add_space(6.0);

                let bar_w = ui.available_width();
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(bar_w, 10.0), egui::Sense::hover());
                ui.painter().rect_filled(rect, 5.0, palette.bg_card);
                if let Some(frac) = snap.fraction {
                    let f = frac.clamp(0.0, 1.0) as f32;
                    let fill_rect = egui::Rect::from_min_size(rect.min, Vec2::new(bar_w * f, 10.0));
                    ui.painter().rect_filled(fill_rect, 5.0, palette.accent);
                } else {
                    let t = (ctx.input(|i| i.time) % 1.4) as f32 / 1.4;
                    let seg_w = bar_w * 0.35;
                    let x = rect.min.x + (bar_w - seg_w) * t;
                    let fill_rect = egui::Rect::from_min_size(
                        egui::pos2(x, rect.min.y),
                        Vec2::new(seg_w, 10.0),
                    );
                    ui.painter().rect_filled(fill_rect, 5.0, palette.accent);
                    ctx.request_repaint();
                }

                if !snap.detail.is_empty() {
                    ui.add_space(5.0);
                    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                        ui.label(
                            RichText::new(&snap.detail)
                                .size(11.5)
                                .color(palette.text_muted),
                        );
                    });
                }
            });

        let taskbar_progress = match snap.fraction {
            Some(f) if f.is_finite() => Some(((f.clamp(0.0, 1.0) * 1000.0) as u64, 1000)),
            _ => Some((u64::MAX, u64::MAX)),
        };

        WindowControl {
            close_requested: false,
            taskbar_progress,
        }
    }
}

// ============================================================================
// 3. Post-Update Changelog Window (580x620, min 460x320)
// ============================================================================

pub struct UpdateChangelogContent {
    releases: Vec<ChangelogEntry>,
    on_closed_cb: Option<Box<dyn FnOnce()>>,
}

impl UpdateChangelogContent {
    pub fn new(releases: Vec<ChangelogEntry>, on_closed_cb: impl FnOnce() + 'static) -> Self {
        Self {
            releases,
            on_closed_cb: Some(Box::new(on_closed_cb)),
        }
    }
}

impl EguiWindowContent for UpdateChangelogContent {
    fn ui(&mut self, root: &mut egui::Ui, palette: &AppPalette, _hwnd: isize) -> WindowControl {
        let mut control = WindowControl::default();

        egui::Panel::bottom("changelog_footer")
            .frame(
                Frame::new()
                    .fill(palette.bg_sidebar)
                    .inner_margin(Margin::symmetric(20, 12)),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("View full changelog").clicked() {
                        let _ = open_external_url(FULL_CHANGELOG_URL);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            control.close_requested = true;
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg_window)
                    .inner_margin(Margin::same(20)),
            )
            .show(root, |ui| {
                ui.label(
                    RichText::new("What's new")
                        .strong()
                        .size(20.0)
                        .color(palette.text_primary),
                );
                ui.add_space(10.0);

                ScrollArea::vertical().show(ui, |ui| {
                    for entry in &self.releases {
                        Frame::new()
                            .fill(palette.bg_card)
                            .stroke(Stroke::new(1.0_f32, palette.border))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(Margin::same(14))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(format!("Version {}", entry.version))
                                        .strong()
                                        .size(14.5)
                                        .color(palette.accent),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(&entry.notes)
                                        .size(12.5)
                                        .color(palette.text_primary),
                                );
                            });
                        ui.add_space(10.0);
                    }
                });
            });

        control
    }

    fn on_closed(&mut self) {
        if let Some(cb) = self.on_closed_cb.take() {
            cb();
        }
    }
}
