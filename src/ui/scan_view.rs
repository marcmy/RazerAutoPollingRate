//! "Scan my mouse" in Settings > Diagnostics: pick a mouse, scan it, review the report, and open
//! a filled-in GitHub issue.

use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke};

use crate::app::scan_session::{PostWorker, ScanRunner};
use crate::app::state::RuntimeStatus;
use crate::hardware::devices::{classify_known_mouse, is_logitech_receiver};
use crate::hardware::scan::issue::issue_link;
use crate::hardware::scan::layout::{list_scan_targets, same_device_path};
use crate::hardware::scan::report::{clean_text, ScanReport};
use crate::hardware::scan::{Protocol, ScanConnection, ScanEvent, ScanRequest, ScanTarget};
use crate::hardware::win_hid::HidPlatform;
use crate::ui::theme::AppPalette;

/// Only while a step waits for something.
const REPAINT: Duration = Duration::from_millis(100);
const MAX_NAME_CHARS: usize = 60;

/// What the scan needs from the rest of the app.
#[derive(Clone)]
pub struct ScanServices {
    pub hid: &'static dyn HidPlatform,
    pub post_worker: PostWorker,
    /// The device path of the mouse that was used last.
    pub last_moved: Arc<Mutex<Option<String>>>,
    pub app_version: String,
    pub windows_build: String,
}

enum Step {
    Pick,
    Scanning {
        runner: ScanRunner,
        doing: &'static str,
        cancelling: bool,
    },
    Review(Box<Review>),
}

struct Review {
    report: ScanReport,
    json_lines: Vec<String>,
    note: Option<&'static str>,
}

pub struct ScanView {
    services: ScanServices,
    /// `None` while they are being listed.
    targets: Option<Vec<ScanTarget>>,
    listing: Option<Receiver<Vec<ScanTarget>>>,
    /// Vendor and product ID.
    selected: Option<(u16, u16)>,
    /// The user chose it, so moving another mouse doesn't change it.
    picked_by_hand: bool,
    model_name: String,
    /// Why the last scan ended without a report.
    problem: Option<String>,
    step: Step,
}

impl ScanView {
    pub fn new(services: ScanServices) -> Self {
        let mut view = Self {
            services,
            targets: None,
            listing: None,
            selected: None,
            picked_by_hand: false,
            model_name: String::new(),
            problem: None,
            step: Step::Pick,
        };
        view.list_mice();
        view
    }

    /// Lists the connected mice on another thread, because asking every device takes a moment.
    fn list_mice(&mut self) {
        let hid = self.services.hid;
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(list_scan_targets(hid).unwrap_or_default());
        });
        self.targets = None;
        self.listing = Some(receiver);
    }

    pub fn targets(&self) -> Option<&[ScanTarget]> {
        self.targets.as_deref()
    }

    pub fn selected(&self) -> Option<&ScanTarget> {
        let ids = self.selected?;
        let mut targets = self.targets.iter().flatten();
        targets.find(|t| (t.vendor_id, t.product_id) == ids)
    }

    pub fn select(&mut self, vendor_id: u16, product_id: u16) {
        self.selected = Some((vendor_id, product_id));
        self.picked_by_hand = true;
        self.problem = None;
    }

    pub fn set_model_name(&mut self, name: &str) {
        self.model_name = name.to_string();
    }

    pub fn report(&self) -> Option<&ScanReport> {
        match &self.step {
            Step::Review(review) => Some(&review.report),
            _ => None,
        }
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// The mouse that was used last, if it is listed.
    fn moving(&self) -> Option<(u16, u16)> {
        let path = self.services.last_moved.lock().ok()?.clone()?;
        let has_path = |t: &&ScanTarget| {
            let mut collections = t.collections.iter();
            collections.any(|c| same_device_path(&c.path, &path))
        };
        let target = self.targets.iter().flatten().find(has_path)?;
        Some((target.vendor_id, target.product_id))
    }

    /// Takes in what happened since the last frame.
    pub fn update(&mut self) {
        match self.listing.as_ref().map(Receiver::try_recv) {
            Some(Ok(targets)) => {
                self.targets = Some(targets);
                self.listing = None;
            }
            Some(Err(TryRecvError::Disconnected)) => {
                self.targets = Some(Vec::new());
                self.listing = None;
            }
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        if !self.picked_by_hand && matches!(self.step, Step::Pick) {
            self.selected = self.moving().or(self.selected);
        }
        let events = match &mut self.step {
            Step::Scanning { runner, .. } => runner.poll(),
            _ => return,
        };
        for event in events {
            match event {
                ScanEvent::Identified | ScanEvent::LayoutRead => {}
                ScanEvent::Trying(protocol) => {
                    if let Step::Scanning { doing, .. } = &mut self.step {
                        *doing = match protocol {
                            Protocol::SettingsReports => "Reading the settings it offers…",
                            _ => "Trying known read commands…",
                        };
                    }
                }
                ScanEvent::Finished(report) => {
                    self.step = Step::Review(Box::new(Review {
                        json_lines: report.to_json().lines().map(str::to_string).collect(),
                        note: None,
                        report: *report,
                    }));
                }
                ScanEvent::Failed(message) => {
                    let cancelled = matches!(
                        self.step,
                        Step::Scanning {
                            cancelling: true,
                            ..
                        }
                    );
                    self.problem = (!cancelled).then_some(message);
                    self.step = Step::Pick;
                    // It may have been unplugged.
                    self.list_mice();
                }
            }
        }
    }

    pub fn can_start(&self) -> bool {
        matches!(self.step, Step::Pick)
            && !self.model_name.trim().is_empty()
            && self.selected().is_some_and(|t| !t.duplicate)
    }

    /// Starts the scan if there is everything it needs. `runtime` is what the app currently says
    /// about the mouse it controls.
    pub fn start(&mut self, runtime: &RuntimeStatus) {
        if !self.can_start() {
            return;
        }
        let Some(target) = self.selected().cloned() else {
            return;
        };
        let is_current = runtime.detected_vendor_id == Some(target.vendor_id)
            && runtime.detected_product_id == Some(target.product_id);
        let request = ScanRequest {
            already_supported: is_supported(&target),
            current_app_error: runtime.error.clone().filter(|_| is_current),
            target,
            model_name: self.model_name.trim().to_string(),
            app_version: self.services.app_version.clone(),
            windows_build: self.services.windows_build.clone(),
        };
        self.problem = None;
        self.step = Step::Scanning {
            runner: ScanRunner::start(
                self.services.hid,
                request,
                Arc::clone(&self.services.post_worker),
            ),
            doing: "Waiting for the app to finish with your mouse…",
            cancelling: false,
        };
    }

    /// Shows the current step. Returns true when the user is done with it.
    pub fn ui(&mut self, ui: &mut egui::Ui, palette: &AppPalette, runtime: &RuntimeStatus) -> bool {
        self.update();
        let mut close = false;
        Frame::new()
            .fill(palette.bg_card)
            .stroke(Stroke::new(1.0_f32, palette.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width((ui.available_width() - 10.0).max(360.0));
                ui.spacing_mut().item_spacing.y = 8.0;
                match self.step {
                    Step::Pick => close = self.pick_ui(ui, palette, runtime),
                    Step::Scanning { .. } => self.scanning_ui(ui, palette),
                    Step::Review(_) => close = self.review_ui(ui, palette, runtime),
                }
            });
        if !matches!(self.step, Step::Review(_)) {
            ui.ctx().request_repaint_after(REPAINT);
        }
        close
    }

    fn pick_ui(
        &mut self,
        ui: &mut egui::Ui,
        palette: &AppPalette,
        runtime: &RuntimeStatus,
    ) -> bool {
        heading(ui, palette, "Scan my mouse");
        muted(ui, palette, "Move the mouse you want to scan.");
        if let Some(problem) = &self.problem {
            ui.label(RichText::new(problem).size(12.0).color(palette.danger));
        }

        let moving = self.moving();
        let mut clicked = None;
        match self.targets.as_deref() {
            None => muted(ui, palette, "Looking for mice…"),
            Some([]) => muted(ui, palette, "No mouse was found."),
            Some(targets) => {
                ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                    for target in targets {
                        let ids = (target.vendor_id, target.product_id);
                        let mut text = describe(target);
                        if moving == Some(ids) {
                            text.push_str("   (in use now)");
                        }
                        if ui.radio(self.selected == Some(ids), text).clicked() {
                            clicked = Some(ids);
                        }
                    }
                });
            }
        }
        if let Some((vendor_id, product_id)) = clicked {
            self.select(vendor_id, product_id);
        }

        if let Some(target) = self.selected() {
            if target.duplicate {
                ui.label(
                    RichText::new("Two of this mouse are connected. Unplug one, then refresh.")
                        .size(12.0)
                        .color(palette.danger),
                );
            } else if is_supported(target) {
                muted(
                    ui,
                    palette,
                    "This mouse is already supported. You can still send a report if it isn't \
                     working properly.",
                );
            }
        }

        ui.add_space(4.0);
        ui.label(
            RichText::new("Brand and model")
                .size(12.5)
                .color(palette.text_primary),
        );
        ui.add(
            egui::TextEdit::singleline(&mut self.model_name)
                .hint_text("For example: Logitech G Pro X Superlight 2")
                .desired_width(380.0),
        );

        ui.add_space(4.0);
        let mut close = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.can_start(), primary(palette, "Scan"))
                .clicked()
            {
                self.start(runtime);
            }
            if ui
                .add_enabled(self.listing.is_none(), egui::Button::new("Refresh list"))
                .clicked()
            {
                self.list_mice();
            }
            close = ui.button("Close").clicked();
        });
        close
    }

    fn scanning_ui(&mut self, ui: &mut egui::Ui, palette: &AppPalette) {
        let Step::Scanning {
            runner,
            doing,
            cancelling,
        } = &mut self.step
        else {
            return;
        };
        heading(ui, palette, "Scanning");
        muted(ui, palette, "Nothing on your mouse is being changed.");
        ui.label(
            RichText::new(if *cancelling { "Cancelling…" } else { doing })
                .size(12.5)
                .color(palette.text_primary),
        );
        if ui
            .add_enabled(!*cancelling, egui::Button::new("Cancel"))
            .clicked()
        {
            runner.cancel();
            *cancelling = true;
        }
    }

    fn review_ui(
        &mut self,
        ui: &mut egui::Ui,
        palette: &AppPalette,
        runtime: &RuntimeStatus,
    ) -> bool {
        let Step::Review(review) = &mut self.step else {
            return false;
        };
        heading(ui, palette, "Check your report");
        // The summary puts the name in Markdown code quotes.
        let summary = review.report.summary().replace('`', "");
        ui.label(
            RichText::new(summary)
                .size(12.5)
                .color(palette.text_primary),
        );
        if review.report.may_be_asleep() {
            ui.label(
                RichText::new("The mouse didn't answer. Move your mouse, then scan again.")
                    .size(12.0)
                    .color(palette.danger),
            );
        }
        muted(
            ui,
            palette,
            "Issues on GitHub are public, so check this before sending. We remove your serial \
             number where we recognize it, but the replies are raw data and could contain an ID \
             we can't spot.",
        );

        let (mut close, mut again) = (false, false);
        ui.horizontal_wrapped(|ui| {
            if ui.add(primary(palette, "Open GitHub issue")).clicked() {
                let link = issue_link(&review.report);
                ui.ctx().open_url(egui::OpenUrl::new_tab(&link.url));
                review.note = Some(if link.report_included {
                    "Opened in your browser. Check it there, then submit it."
                } else {
                    ui.ctx().copy_text(review.report.to_json());
                    "The report is copied. Paste it into the last box on GitHub (Ctrl+V)."
                });
            }
            if ui.button("Copy report").clicked() {
                ui.ctx().copy_text(review.report.to_markdown());
                review.note = Some("Copied.");
            }
            again = ui.button("Scan again").clicked();
            close = ui.button("Close").clicked();
        });
        if let Some(note) = review.note {
            ui.label(RichText::new(note).size(12.5).color(palette.accent_text));
        }

        Frame::new()
            .fill(palette.bg_input)
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
                ScrollArea::both()
                    .max_height((ui.available_height() - 24.0).max(160.0))
                    .auto_shrink([false, true])
                    .show_rows(ui, row_height, review.json_lines.len(), |ui, rows| {
                        ui.with_layout(Layout::top_down(Align::Min), |ui| {
                            for line in &review.json_lines[rows] {
                                let text =
                                    RichText::new(line).monospace().color(palette.text_muted);
                                ui.add(egui::Label::new(text).extend());
                            }
                        });
                    });
            });

        if again {
            self.step = Step::Pick;
            self.start(runtime);
        }
        close
    }
}

fn is_supported(target: &ScanTarget) -> bool {
    // Which mouse is behind a Logitech receiver is not known before the scan.
    classify_known_mouse(target.vendor_id, target.product_id, None).is_some()
        && !is_logitech_receiver(target.vendor_id, target.product_id)
}

fn describe(target: &ScanTarget) -> String {
    let name = target.product_name.as_deref().unwrap_or("");
    let name = match clean_text(name, MAX_NAME_CHARS) {
        name if name.is_empty() => "Unnamed mouse".to_string(),
        name => name,
    };
    let maker = target.manufacturer.as_deref().unwrap_or("");
    let maker = clean_text(maker, MAX_NAME_CHARS);
    let connection = match target.connection {
        ScanConnection::Usb => ", USB",
        ScanConnection::Bluetooth => ", Bluetooth",
        ScanConnection::Unknown => "",
    };
    let maker = match maker.is_empty() || name.starts_with(&maker) {
        true => String::new(),
        false => format!("{maker} "),
    };
    format!(
        "{maker}{name} ({:04X}:{:04X}{connection})",
        target.vendor_id, target.product_id
    )
}

fn heading(ui: &mut egui::Ui, palette: &AppPalette, text: &str) {
    ui.label(
        RichText::new(text)
            .strong()
            .size(14.0)
            .color(palette.text_primary),
    );
}

fn muted(ui: &mut egui::Ui, palette: &AppPalette, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(palette.text_muted));
}

fn primary(palette: &AppPalette, text: &str) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(text)
            .strong()
            .color(Color32::from_rgb(0x06, 0x12, 0x06)),
    )
    .fill(palette.accent)
    .stroke(Stroke::NONE)
}
