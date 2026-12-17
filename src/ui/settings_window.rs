use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use egui::{
    Align, Color32, ColorImage, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Stroke,
    TextureHandle, TextureOptions, Vec2,
};

use crate::app::state::{
    card_activity, EditorRule, GameCard, GameCardKind, RuntimeStatus, SaveCompleteAction,
    SettingsSaveCoordinator, SettingsSavePayload, SettingsSaveResult, SettingsSnapshot,
};
use crate::config::app_config::{
    AppSettings, DetectionMode, MAX_POLLING_CHECK_INTERVAL_MS, MIN_POLLING_CHECK_INTERVAL_MS,
};
use crate::config::game_metadata::{
    normalize_metadata_id, normalize_windows_path, GameMetadataEntry,
};
use crate::config::rates::{VALID_INACTIVE_POLLING_RATES, VALID_POLLING_RATES};
use crate::config::rules::{
    is_full_executable_path, normalize_executable_path, normalize_process_name, win32_basename,
    RuleDetectionMode,
};
use crate::games::activity::GameActivityState;
use crate::games::icons::get_executable_icon_rgba;
use crate::games::libraries::{get_friendly_game_name_from_executable, win32_dirname, GameLibrary};
use crate::hardware::presentation::MouseStatusNormalizer;
use crate::platform::dialogs::{
    browse_executable_dialog, browse_folder_dialog, open_in_explorer, open_in_notepad,
};
use crate::tray::icons::polling_rate_color_rgb;
use crate::ui::theme::AppPalette;
use crate::ui::win32_host::{EguiWindowContent, WindowControl};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    General,
    Games,
    Libraries,
    Diagnostics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamesFilter {
    All,
    Customized,
    Auto,
    Hidden,
}

#[derive(Debug, Clone)]
pub enum SettingsUiAction {
    Save {
        revision: u64,
        payload: SettingsSavePayload,
    },
    RescanLibraries,
    CheckForUpdates,
    OpenConfigIni,
    OpenDiagnosticLogs,
    WindowClosed,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum SettingsBackendUpdate {
    Runtime(RuntimeStatus),
    SaveCompleted {
        revision: u64,
        result: SettingsSaveResult,
    },
    RescanCompleted {
        libraries: Vec<GameLibrary>,
        games: Vec<GameCard>,
    },
}

#[derive(Debug, Clone)]
struct EditModalState {
    card_index: usize,
    name: String,
    executable: String,
    polling_rate: Option<u32>,
    detection_mode: RuleDetectionMode,
    turbo_mode: bool,
    hidden: bool,
    error: Option<String>,
}

pub struct SettingsSharedBridge {
    pub updates: Mutex<Vec<SettingsBackendUpdate>>,
}

impl SettingsSharedBridge {
    pub fn new() -> Self {
        Self {
            updates: Mutex::new(Vec::new()),
        }
    }

    pub fn push(&self, update: SettingsBackendUpdate) {
        if let Ok(mut guard) = self.updates.lock() {
            guard.push(update);
        }
    }

    pub fn drain(&self) -> Vec<SettingsBackendUpdate> {
        self.updates
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }
}

impl Default for SettingsSharedBridge {
    fn default() -> Self {
        Self::new()
    }
}

pub struct SettingsWindowContent {
    app_version: String,
    settings: AppSettings,
    rules: Vec<EditorRule>,
    game_folders: Vec<String>,
    game_metadata: Vec<GameMetadataEntry>,
    libraries: Vec<GameLibrary>,
    games: Vec<GameCard>,
    runtime: RuntimeStatus,
    normalizer: MouseStatusNormalizer,

    page: SettingsPage,
    filter: GamesFilter,
    search_query: String,
    polling_interval_text: String,
    status_text: String,
    status_is_error: bool,
    scanning: bool,
    save_coord: SettingsSaveCoordinator,
    modal: Option<EditModalState>,
    icon_textures: HashMap<String, TextureHandle>,

    bridge: Arc<SettingsSharedBridge>,
    on_action: Box<dyn Fn(SettingsUiAction)>,
    config_ini_path: std::path::PathBuf,
    diagnostic_logs_dir: std::path::PathBuf,
}

impl SettingsWindowContent {
    pub fn new(
        snapshot: SettingsSnapshot,
        bridge: Arc<SettingsSharedBridge>,
        config_ini_path: std::path::PathBuf,
        diagnostic_logs_dir: std::path::PathBuf,
        on_action: impl Fn(SettingsUiAction) + 'static,
    ) -> Self {
        let status_is_error = !snapshot.warnings.is_empty();
        let status_text = if status_is_error {
            snapshot.warnings.join(" ")
        } else {
            "Saved".to_string()
        };
        let polling_interval_text = snapshot.settings.polling_check_interval_ms.to_string();

        Self {
            app_version: snapshot.app_version,
            settings: snapshot.settings,
            rules: snapshot.rules,
            game_folders: snapshot.game_folders,
            game_metadata: snapshot.game_metadata,
            libraries: snapshot.libraries,
            games: snapshot.games,
            runtime: snapshot.runtime,
            normalizer: MouseStatusNormalizer::new(),
            page: SettingsPage::General,
            filter: GamesFilter::All,
            search_query: String::new(),
            polling_interval_text,
            status_text,
            status_is_error,
            scanning: false,
            save_coord: SettingsSaveCoordinator::new(true),
            modal: None,
            icon_textures: HashMap::new(),
            bridge,
            on_action: Box::new(on_action),
            config_ini_path,
            diagnostic_logs_dir,
        }
    }

    fn current_payload(&self) -> SettingsSavePayload {
        SettingsSavePayload {
            settings: self.settings.clone(),
            rules: self.rules.clone(),
            game_folders: self.game_folders.clone(),
            game_metadata: self.game_metadata.clone(),
        }
    }

    fn trigger_save(&mut self, rescan_after: bool) {
        self.status_text = "Saving…".to_string();
        self.status_is_error = false;
        if let Some(revision) = self.save_coord.schedule_save(rescan_after) {
            (self.on_action)(SettingsUiAction::Save {
                revision,
                payload: self.current_payload(),
            });
        }
    }

    fn drain_backend_updates(&mut self) {
        for update in self.bridge.drain() {
            match update {
                SettingsBackendUpdate::Runtime(rt) => {
                    self.runtime = rt;
                }
                SettingsBackendUpdate::SaveCompleted { revision, result } => {
                    match self.save_coord.on_save_completed(revision, result.ok) {
                        SaveCompleteAction::DispatchNext(next_rev) => {
                            (self.on_action)(SettingsUiAction::Save {
                                revision: next_rev,
                                payload: self.current_payload(),
                            });
                        }
                        SaveCompleteAction::Applied { trigger_rescan } => {
                            if let Some(payload) = result.payload {
                                self.settings = payload.settings;
                                self.rules = payload.rules;
                                self.game_folders = payload.game_folders;
                                self.game_metadata = payload.game_metadata;
                                self.polling_interval_text =
                                    self.settings.polling_check_interval_ms.to_string();
                            }
                            self.status_text = "Saved".to_string();
                            self.status_is_error = false;
                            if trigger_rescan {
                                self.scanning = true;
                                self.status_text = "Scanning libraries…".to_string();
                                (self.on_action)(SettingsUiAction::RescanLibraries);
                            }
                        }
                        SaveCompleteAction::Failed => {
                            self.status_is_error = true;
                            self.status_text = if result.warnings.is_empty() {
                                "Save failed".to_string()
                            } else {
                                result.warnings.join(" ")
                            };
                        }
                    }
                }
                SettingsBackendUpdate::RescanCompleted { libraries, games } => {
                    self.libraries = libraries;
                    self.games = games;
                    self.scanning = false;
                    self.status_text = "Scan complete".to_string();
                    self.status_is_error = false;
                }
            }
        }
    }

    fn get_or_upload_icon(
        &mut self,
        ctx: &egui::Context,
        card_id: &str,
        rgba: &crate::games::icons::RgbaIcon,
    ) -> TextureHandle {
        if let Some(handle) = self.icon_textures.get(card_id) {
            return handle.clone();
        }
        let img = ColorImage::from_rgba_unmultiplied(
            [rgba.width as usize, rgba.height as usize],
            &rgba.pixels,
        );
        let handle = ctx.load_texture(format!("icon:{card_id}"), img, TextureOptions::LINEAR);
        self.icon_textures
            .insert(card_id.to_string(), handle.clone());
        handle
    }

    fn open_modal_for(&mut self, index: usize) {
        let Some(card) = self.games.get(index) else {
            return;
        };
        let target = card
            .override_target
            .clone()
            .or_else(|| card.executable_path.clone())
            .unwrap_or_else(|| card.process_name.clone());
        self.modal = Some(EditModalState {
            card_index: index,
            name: card.name.clone(),
            executable: target,
            polling_rate: card.polling_rate,
            detection_mode: card.detection_mode,
            turbo_mode: card.turbo_mode,
            hidden: card.hidden,
            error: None,
        });
    }

    fn find_rule_index_for_card(&self, card: &GameCard) -> Option<usize> {
        if let Some(ov) = &card.override_target {
            let norm = if is_full_executable_path(ov) {
                normalize_executable_path(ov)
            } else {
                normalize_process_name(ov)
            };
            if let Some(idx) = self.rules.iter().position(|r| {
                let r_norm = if is_full_executable_path(&r.target) {
                    normalize_executable_path(&r.target)
                } else {
                    normalize_process_name(&r.target)
                };
                r_norm == norm
            }) {
                return Some(idx);
            }
        }
        if let Some(exe) = &card.executable_path {
            let norm = normalize_executable_path(exe);
            if let Some(idx) = self.rules.iter().position(|r| {
                is_full_executable_path(&r.target) && normalize_executable_path(&r.target) == norm
            }) {
                return Some(idx);
            }
        }
        let proc_norm = normalize_process_name(&card.process_name);
        self.rules.iter().position(|r| {
            !is_full_executable_path(&r.target) && normalize_process_name(&r.target) == proc_norm
        })
    }

    fn upsert_metadata(
        &mut self,
        id: &str,
        old_id: Option<&str>,
        custom_name: Option<String>,
        hidden: bool,
        target: Option<String>,
    ) {
        let norm_id = normalize_metadata_id(id);
        let norm_old = old_id.map(normalize_metadata_id);
        self.game_metadata.retain(|m| {
            let mid = normalize_metadata_id(&m.id);
            mid != norm_id && norm_old.as_deref() != Some(mid.as_str())
        });
        if custom_name.is_some() || hidden {
            self.game_metadata.push(GameMetadataEntry {
                id: norm_id,
                name: custom_name,
                hidden: if hidden { Some(true) } else { None },
                target,
            });
        }
    }

    fn apply_modal(&mut self) {
        let Some(modal) = self.modal.clone() else {
            return;
        };
        let target = modal.executable.trim().to_string();
        if target.is_empty() {
            if let Some(m) = &mut self.modal {
                m.error = Some("Choose an executable first.".to_string());
            }
            return;
        }
        let Some(existing_card) = self.games.get(modal.card_index).cloned() else {
            self.modal = None;
            return;
        };

        // Preserve existing turbo_mode when Turbo toggle is hidden (no CrazyLight Turbo capability).
        let turbo_mode = if self.runtime.turbo_supported {
            modal.turbo_mode
        } else {
            existing_card.turbo_mode
        };

        let trimmed_name = modal.name.trim().chars().take(80).collect::<String>();
        let custom_name = if !trimmed_name.is_empty() && trimmed_name != existing_card.default_name
        {
            Some(trimmed_name)
        } else {
            None
        };

        let is_auto = existing_card.kind == GameCardKind::Auto;
        let same_exe_as_auto = existing_card
            .executable_path
            .as_deref()
            .map(|e| normalize_windows_path(e) == normalize_windows_path(&target))
            .unwrap_or(false);

        let collapse_auto_override = is_auto
            && !turbo_mode
            && modal.polling_rate.is_none()
            && modal.detection_mode == RuleDetectionMode::Default
            && same_exe_as_auto;

        let rule_idx = self.find_rule_index_for_card(&existing_card);
        if collapse_auto_override {
            if let Some(idx) = rule_idx {
                self.rules.remove(idx);
            }
        } else {
            let new_rule = EditorRule {
                target: target.clone(),
                polling_rate: modal.polling_rate,
                detection_mode: modal.detection_mode,
                turbo_mode,
                is_path_rule: is_full_executable_path(&target),
            };
            if let Some(idx) = rule_idx {
                self.rules[idx] = new_rule;
            } else {
                self.rules.push(new_rule);
            }
        }

        let old_id = existing_card.id.clone();
        let new_id = if existing_card.kind == GameCardKind::Manual {
            normalize_metadata_id(&format!("manual:{target}"))
        } else {
            old_id.clone()
        };

        self.upsert_metadata(
            &new_id,
            if new_id != old_id {
                Some(&old_id)
            } else {
                None
            },
            custom_name.clone(),
            modal.hidden,
            Some(target.clone()),
        );

        let new_icon = if is_full_executable_path(&target) {
            get_executable_icon_rgba(&target).or(existing_card.icon.clone())
        } else {
            existing_card.icon.clone()
        };

        if let Some(card) = self.games.get_mut(modal.card_index) {
            card.id = new_id;
            card.custom_name = custom_name.clone();
            card.name = custom_name
                .clone()
                .unwrap_or_else(|| card.default_name.clone());
            card.hidden = modal.hidden;
            card.has_rule_override = !collapse_auto_override;
            card.customized = !collapse_auto_override || custom_name.is_some() || modal.hidden;
            card.polling_rate = modal.polling_rate;
            card.detection_mode = modal.detection_mode;
            card.turbo_mode = turbo_mode;
            card.override_target = if collapse_auto_override {
                None
            } else {
                Some(target.clone())
            };
            if is_full_executable_path(&target) {
                card.executable_path = Some(target.clone());
            }
            card.process_name = win32_basename(&target).to_string();
            card.icon = new_icon;
        }

        self.modal = None;
        self.trigger_save(false);
    }

    fn remove_override_from_modal(&mut self) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        let Some(card_clone) = self.games.get(modal.card_index).cloned() else {
            return;
        };
        if let Some(idx) = self.find_rule_index_for_card(&card_clone) {
            self.rules.remove(idx);
        }
        if let Some(card) = self.games.get_mut(modal.card_index) {
            card.has_rule_override = false;
            card.polling_rate = None;
            card.turbo_mode = false;
            card.detection_mode = RuleDetectionMode::Default;
            card.override_target = None;
            card.customized = card.custom_name.is_some() || card.hidden;
        }
        self.trigger_save(false);
    }

    fn delete_manual_game_from_modal(&mut self) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        let Some(card_clone) = self.games.get(modal.card_index).cloned() else {
            return;
        };
        if let Some(idx) = self.find_rule_index_for_card(&card_clone) {
            self.rules.remove(idx);
        }
        let norm_id = normalize_metadata_id(&card_clone.id);
        self.game_metadata
            .retain(|m| normalize_metadata_id(&m.id) != norm_id);
        self.games.remove(modal.card_index);
        self.trigger_save(false);
    }

    fn handle_add_game(&mut self, hwnd: isize) {
        let Some(path) = browse_executable_dialog(hwnd) else {
            return;
        };
        let exe_str = path.to_string_lossy().to_string();
        let norm = normalize_windows_path(&exe_str);
        if let Some(existing_idx) = self.games.iter().position(|g| {
            g.executable_path
                .as_deref()
                .map(normalize_windows_path)
                .as_deref()
                == Some(norm.as_str())
        }) {
            self.open_modal_for(existing_idx);
            return;
        }

        let name = get_friendly_game_name_from_executable(&exe_str);
        let id = normalize_metadata_id(&format!("manual:{exe_str}"));
        let icon = get_executable_icon_rgba(&exe_str);
        let card = GameCard {
            id,
            name: name.clone(),
            default_name: name,
            custom_name: None,
            hidden: false,
            source: "Manual".to_string(),
            provider: "manual".to_string(),
            game_root: Some(win32_dirname(&exe_str)),
            executable_path: Some(exe_str.clone()),
            process_name: win32_basename(&exe_str).to_string(),
            kind: GameCardKind::Manual,
            customized: true,
            has_rule_override: true,
            polling_rate: None,
            turbo_mode: false,
            detection_mode: RuleDetectionMode::Default,
            override_target: Some(exe_str.clone()),
            icon,
        };
        self.rules.push(EditorRule {
            target: exe_str,
            polling_rate: None,
            detection_mode: RuleDetectionMode::Default,
            turbo_mode: false,
            is_path_rule: true,
        });
        let idx = self.games.len();
        self.games.push(card);
        self.trigger_save(false);
        self.open_modal_for(idx);
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui, palette: &AppPalette) {
        ui.vertical(|ui| {
            ui.add_space(6.0);
            // Brand mark + Title
            ui.horizontal(|ui| {
                Frame::new()
                    .fill(palette.accent)
                    .corner_radius(CornerRadius::same(7))
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("4K")
                                .strong()
                                .size(13.0)
                                .color(Color32::from_rgb(0x0B, 0x12, 0x0B)),
                        );
                    });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        RichText::new("Auto Polling Rate")
                            .strong()
                            .size(14.0)
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new(format!("v{}", self.app_version))
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                });
            });

            ui.add_space(12.0);

            // Live Hardware Status Card
            let mouse_text = self.runtime.normalized_mouse_status_text(&mut self.normalizer);
            let mouse_tooltip = self.runtime.mouse_status_tooltip();
            let card_resp = Frame::new()
                .fill(palette.bg_card)
                .stroke(Stroke::new(1.0_f32, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(&mouse_text)
                            .size(12.0)
                            .color(palette.text_primary),
                    );

                    if let Some(rate) = self.runtime.current_rate {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            let (r, g, b) =
                                polling_rate_color_rgb(rate).unwrap_or((0x44, 0xD6, 0x2C));
                            let rate_col = Color32::from_rgb(r, g, b);
                            Frame::new()
                                .fill(Color32::from_rgba_unmultiplied(r, g, b, 30))
                                .stroke(Stroke::new(1.0_f32, rate_col))
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::symmetric(6, 2))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("{rate} Hz"))
                                            .strong()
                                            .size(11.5)
                                            .color(rate_col),
                                    );
                                });
                            if self.runtime.queries_paused {
                                ui.label(
                                    RichText::new("Idle")
                                        .size(11.0)
                                        .color(palette.text_muted),
                                );
                            }
                        });
                    }

                    if self.runtime.battery_percent.is_some() || self.runtime.charging == Some(true) {
                        ui.add_space(6.0);
                        let pct_opt = self.runtime.battery_percent;
                        let charging = self.runtime.charging == Some(true);
                        let low = !charging && pct_opt.map(|p| p <= 20).unwrap_or(false);
                        let bar_col = if low { palette.danger } else { palette.accent };
                        ui.horizontal(|ui| {
                            let bar_w = 80.0;
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::new(bar_w, 8.0), egui::Sense::hover());
                            ui.painter().rect_filled(rect, 4.0, palette.bg_input);
                            if let Some(pct) = pct_opt {
                                let fill_w = (bar_w * (f32::from(pct) / 100.0)).clamp(2.0, bar_w);
                                let fill_rect =
                                    egui::Rect::from_min_size(rect.min, Vec2::new(fill_w, 8.0));
                                ui.painter().rect_filled(fill_rect, 4.0, bar_col);
                            }
                            let label = match (pct_opt, charging) {
                                (Some(p), true) => format!("{p}% ⚡"),
                                (Some(p), false) => format!("{p}%"),
                                (None, true) => "Charging".to_string(),
                                (None, false) => String::new(),
                            };
                            ui.label(RichText::new(label).size(11.0).color(palette.text_muted));
                        });
                    }
                })
                .response;

            if !mouse_tooltip.is_empty() {
                card_resp.on_hover_text(mouse_tooltip);
            }

            ui.add_space(14.0);

            // Navigation Tabs
            let visible_games = self.games.iter().filter(|g| !g.hidden).count();
            let lib_count = self.libraries.len();
            let nav_items = [
                (SettingsPage::General, "General".to_string()),
                (SettingsPage::Games, format!("Games  ({visible_games})")),
                (
                    SettingsPage::Libraries,
                    format!("Game Libraries  ({lib_count})"),
                ),
                (SettingsPage::Diagnostics, "Diagnostics".to_string()),
            ];

            for (page, label) in nav_items {
                let selected = self.page == page;
                let fill = if selected {
                    palette.accent_bg
                } else {
                    Color32::TRANSPARENT
                };
                let stroke = if selected {
                    Stroke::new(1.0_f32, palette.accent)
                } else {
                    Stroke::NONE
                };
                let text_col = if selected {
                    palette.text_primary
                } else {
                    palette.text_muted
                };
                let btn = egui::Button::new(RichText::new(label).size(13.0).color(text_col))
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(CornerRadius::same(7))
                    .min_size(Vec2::new(ui.available_width(), 32.0));
                if ui.add(btn).clicked() {
                    self.page = page;
                }
            }

            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Changes save automatically. Explicit game overrides always win over automatic library detection.",
                    )
                    .size(11.0)
                    .color(palette.text_muted),
                );
            });
        });
    }

    fn render_topbar(&self, ui: &mut egui::Ui, palette: &AppPalette) {
        let (title, subtitle) = match self.page {
            SettingsPage::General => ("General", "Default polling and detection behavior."),
            SettingsPage::Games => ("Games", "Automatic discoveries and per-game overrides."),
            SettingsPage::Libraries => (
                "Game Libraries",
                "Detected launcher libraries and custom roots.",
            ),
            SettingsPage::Diagnostics => (
                "Diagnostics",
                "Logging, troubleshooting and advanced settings.",
            ),
        };

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(
                    RichText::new(title)
                        .strong()
                        .size(20.0)
                        .color(palette.text_primary),
                );
                ui.label(RichText::new(subtitle).size(12.5).color(palette.text_muted));
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let status_col = if self.status_is_error {
                    palette.danger
                } else {
                    palette.text_muted
                };
                ui.label(
                    RichText::new(&self.status_text)
                        .size(12.0)
                        .color(status_col),
                );

                ui.add_space(8.0);
                let (pill_text, pill_col) = if self.runtime.enabled {
                    ("Detection Active", palette.accent)
                } else {
                    ("Detection Paused", palette.warn)
                };
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(
                        pill_col.r(),
                        pill_col.g(),
                        pill_col.b(),
                        28,
                    ))
                    .stroke(Stroke::new(1.0_f32, pill_col))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(9, 3))
                    .show(ui, |ui| {
                        ui.label(RichText::new(pill_text).size(11.5).color(pill_col));
                    });
            });
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(8.0);
    }

    fn render_general_page(&mut self, ui: &mut egui::Ui, palette: &AppPalette) {
        let mut changed = false;
        let mut changed_auto_detect = false;

        let card_frame = || {
            Frame::new()
                .fill(palette.bg_card)
                .stroke(Stroke::new(1.0_f32, palette.border))
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::same(14))
        };

        ScrollArea::vertical().show(ui, |ui| {
            let half_w = ((ui.available_width() - 12.0) / 2.0).max(260.0);

            ui.horizontal_top(|ui| {
                // Inactive polling rate
                card_frame().show(ui, |ui| {
                    ui.set_width(half_w - 28.0);
                    ui.label(
                        RichText::new("Inactive polling rate")
                            .strong()
                            .size(13.5)
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new("Used on desktop or whenever no game matches.")
                            .size(12.0)
                            .color(palette.text_muted),
                    );
                    ui.add_space(6.0);
                    egui::ComboBox::from_id_salt("inactive_rate")
                        .selected_text(format!("{} Hz", self.settings.inactive_polling_rate))
                        .show_ui(ui, |ui| {
                            for rate in VALID_INACTIVE_POLLING_RATES {
                                if ui
                                    .selectable_value(
                                        &mut self.settings.inactive_polling_rate,
                                        rate,
                                        format!("{rate} Hz"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                });

                ui.add_space(8.0);

                // Default game polling rate
                card_frame().show(ui, |ui| {
                    ui.set_width(half_w - 28.0);
                    ui.label(
                        RichText::new("Default game polling rate")
                            .strong()
                            .size(13.5)
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new("Applied to auto-detected games and newly picked apps.")
                            .size(12.0)
                            .color(palette.text_muted),
                    );
                    ui.add_space(6.0);
                    egui::ComboBox::from_id_salt("default_game_rate")
                        .selected_text(format!("{} Hz", self.settings.default_game_polling_rate))
                        .show_ui(ui, |ui| {
                            for rate in VALID_POLLING_RATES {
                                if ui
                                    .selectable_value(
                                        &mut self.settings.default_game_polling_rate,
                                        rate,
                                        format!("{rate} Hz"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                });
            });

            ui.add_space(10.0);

            ui.horizontal_top(|ui| {
                // Detection mode
                card_frame().show(ui, |ui| {
                    ui.set_width(half_w - 28.0);
                    ui.label(
                        RichText::new("Detection mode")
                            .strong()
                            .size(13.5)
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new(
                            "Foreground window switches instantly on focus change; running process holds rate while open.",
                        )
                        .size(12.0)
                        .color(palette.text_muted),
                    );
                    ui.add_space(6.0);
                    let label = match self.settings.detection_mode {
                        DetectionMode::Foreground => "Foreground window",
                        DetectionMode::Running => "Running process",
                    };
                    egui::ComboBox::from_id_salt("detection_mode")
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_value(
                                    &mut self.settings.detection_mode,
                                    DetectionMode::Foreground,
                                    "Foreground window",
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            if ui
                                .selectable_value(
                                    &mut self.settings.detection_mode,
                                    DetectionMode::Running,
                                    "Running process",
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        });
                });

                ui.add_space(8.0);

                // Autostart
                card_frame().show(ui, |ui| {
                    ui.set_width(half_w - 28.0);
                    ui.label(
                        RichText::new("Startup")
                            .strong()
                            .size(13.5)
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new(
                            "Updates both Windows Run registry and Startup Apps approved state.",
                        )
                        .size(12.0)
                        .color(palette.text_muted),
                    );
                    ui.add_space(8.0);
                    if ui
                        .checkbox(&mut self.settings.autostart, "Start with Windows")
                        .changed()
                    {
                        changed = true;
                    }
                });
            });

            ui.add_space(10.0);

            // Updates card
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Updates")
                                .strong()
                                .size(13.5)
                                .color(palette.text_primary),
                        );
                        ui.label(
                            RichText::new(
                                "Check GitHub once a day for a newer app build. Manual checks remain available here and in the tray menu.",
                            )
                            .size(12.0)
                            .color(palette.text_muted),
                        );
                        ui.add_space(6.0);
                        if ui
                            .checkbox(
                                &mut self.settings.automatic_update_checks,
                                "Automatically check for updates",
                            )
                            .changed()
                        {
                            changed = true;
                        }
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Check now").clicked() {
                            (self.on_action)(SettingsUiAction::CheckForUpdates);
                        }
                    });
                });
            });

            ui.add_space(10.0);

            // Automatic game library discovery card
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Game Library Discovery")
                        .strong()
                        .size(13.5)
                        .color(palette.text_primary),
                );
                ui.label(
                    RichText::new(
                        "Automatically detect Steam, Xbox, Epic, EA, GOG, Ubisoft, Riot, Rockstar, Amazon Games, Heroic, itch.io, and HoYoPlay. Custom folders are always honored.",
                    )
                    .size(12.0)
                    .color(palette.text_muted),
                );
                ui.add_space(6.0);
                if ui
                    .checkbox(
                        &mut self.settings.auto_detect_games,
                        "Automatically detect game libraries",
                    )
                    .changed()
                {
                    changed_auto_detect = true;
                }
            });
        });

        if changed_auto_detect {
            self.trigger_save(true);
        } else if changed {
            self.trigger_save(false);
        }
    }

    fn render_games_page(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        palette: &AppPalette,
        hwnd: isize,
    ) {
        // Toolbar: Search + Segmented Filters + Add Game
        ui.horizontal(|ui| {
            let search = egui::TextEdit::singleline(&mut self.search_query)
                .hint_text("Search games, executables, or launchers…")
                .desired_width(250.0);
            ui.add(search);
            if !self.search_query.is_empty() && ui.button("✕").clicked() {
                self.search_query.clear();
            }

            ui.add_space(8.0);
            let all_count = self.games.iter().filter(|g| !g.hidden).count();
            let custom_count = self
                .games
                .iter()
                .filter(|g| !g.hidden && g.customized)
                .count();
            let auto_count = self
                .games
                .iter()
                .filter(|g| !g.hidden && g.kind == GameCardKind::Auto)
                .count();
            let hidden_count = self.games.iter().filter(|g| g.hidden).count();

            let filters = [
                (GamesFilter::All, format!("All ({all_count})")),
                (
                    GamesFilter::Customized,
                    format!("Customized ({custom_count})"),
                ),
                (GamesFilter::Auto, format!("Auto ({auto_count})")),
                (GamesFilter::Hidden, format!("Hidden ({hidden_count})")),
            ];
            for (flt, lbl) in filters {
                let active = self.filter == flt;
                let btn = egui::Button::new(RichText::new(lbl).size(12.0).color(if active {
                    palette.text_primary
                } else {
                    palette.text_muted
                }))
                .fill(if active {
                    palette.accent_bg
                } else {
                    palette.bg_card
                })
                .stroke(Stroke::new(
                    1.0_f32,
                    if active {
                        palette.accent
                    } else {
                        palette.border
                    },
                ));
                if ui.add(btn).clicked() {
                    self.filter = flt;
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let add_btn = egui::Button::new(
                    RichText::new("+ Add Game")
                        .strong()
                        .size(12.5)
                        .color(Color32::from_rgb(0x0B, 0x12, 0x0B)),
                )
                .fill(palette.accent);
                if ui.add(add_btn).clicked() {
                    self.handle_add_game(hwnd);
                }
            });
        });

        ui.add_space(10.0);

        let query = self.search_query.trim().to_ascii_lowercase();
        let filtered_indices: Vec<usize> = self
            .games
            .iter()
            .enumerate()
            .filter(|(_, card)| {
                let filter_ok = match self.filter {
                    GamesFilter::All => !card.hidden,
                    GamesFilter::Customized => !card.hidden && card.customized,
                    GamesFilter::Auto => !card.hidden && card.kind == GameCardKind::Auto,
                    GamesFilter::Hidden => card.hidden,
                };
                if !filter_ok {
                    return false;
                }
                if query.is_empty() {
                    return true;
                }
                card.name.to_ascii_lowercase().contains(&query)
                    || card.process_name.to_ascii_lowercase().contains(&query)
                    || card
                        .executable_path
                        .as_deref()
                        .map(|p| p.to_ascii_lowercase().contains(&query))
                        .unwrap_or(false)
                    || card.source.to_ascii_lowercase().contains(&query)
            })
            .map(|(i, _)| i)
            .collect();

        if self.games.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(
                        "No games discovered yet. Add a game manually or rescan your game libraries.",
                    )
                    .color(palette.text_muted),
                );
            });
            return;
        }

        if filtered_indices.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("No games match this filter.").color(palette.text_muted));
            });
            return;
        }

        let mut clicked_index: Option<usize> = None;
        let avail_w = ui.available_width();
        let cols = ((avail_w / 265.0).floor() as usize).clamp(1, 4);
        let spacing = 10.0;
        let card_w = ((avail_w - spacing * (cols as f32 - 1.0) - 12.0) / cols as f32).max(200.0);

        // Pre-compute activities and upload icon textures
        let activities: Vec<GameActivityState> = filtered_indices
            .iter()
            .map(|&idx| card_activity(&self.games[idx], &self.runtime, &self.games))
            .collect();

        let mut textures: Vec<Option<TextureHandle>> = Vec::with_capacity(filtered_indices.len());
        for &idx in &filtered_indices {
            let id = self.games[idx].id.clone();
            let icon = self.games[idx].icon.clone();
            let handle = icon
                .as_ref()
                .map(|rgba| self.get_or_upload_icon(ctx, &id, rgba));
            textures.push(handle);
        }

        ScrollArea::vertical().show(ui, |ui| {
            for (row_idx, chunk) in filtered_indices.chunks(cols).enumerate() {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = spacing;
                    for (col_idx, &game_idx) in chunk.iter().enumerate() {
                        let flat_pos = row_idx * cols + col_idx;
                        let card = &self.games[game_idx];
                        let activity = activities[flat_pos];
                        let tex = textures[flat_pos].as_ref();

                        let border_col = match activity {
                            GameActivityState::Active => palette.accent,
                            GameActivityState::Ambiguous => palette.warn,
                            GameActivityState::Inactive => palette.border,
                        };
                        let stroke_w = if activity == GameActivityState::Inactive {
                            1.0_f32
                        } else {
                            1.6_f32
                        };

                        let resp = Frame::new()
                            .fill(palette.bg_card)
                            .stroke(Stroke::new(stroke_w, border_col))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(Margin::same(11))
                            .show(ui, |ui| {
                                ui.set_width(card_w - 22.0);
                                ui.set_min_height(108.0);

                                // Header row: Icon + Name + exe
                                ui.horizontal(|ui| {
                                    if let Some(handle) = tex {
                                        ui.add(
                                            egui::Image::new((handle.id(), Vec2::splat(30.0)))
                                                .corner_radius(CornerRadius::same(6)),
                                        );
                                    } else {
                                        let initial = card
                                            .name
                                            .chars()
                                            .next()
                                            .unwrap_or('G')
                                            .to_ascii_uppercase()
                                            .to_string();
                                        Frame::new()
                                            .fill(palette.bg_input)
                                            .stroke(Stroke::new(1.0_f32, palette.border))
                                            .corner_radius(CornerRadius::same(6))
                                            .show(ui, |ui| {
                                                ui.allocate_ui_with_layout(
                                                    Vec2::splat(30.0),
                                                    Layout::centered_and_justified(
                                                        egui::Direction::LeftToRight,
                                                    ),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(initial)
                                                                .strong()
                                                                .color(palette.accent),
                                                        );
                                                    },
                                                );
                                            });
                                    }

                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 1.0;
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&card.name)
                                                    .strong()
                                                    .size(13.0)
                                                    .color(palette.text_primary),
                                            )
                                            .truncate(),
                                        );
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&card.process_name)
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(palette.text_muted),
                                            )
                                            .truncate(),
                                        );
                                    });
                                });

                                ui.add_space(6.0);

                                // Badges row
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 3.0);
                                    badge(ui, &card.source, palette.text_muted, palette.bg_input);
                                    if card.customized && !card.hidden {
                                        badge(ui, "Customized", palette.accent, palette.accent_bg);
                                    }
                                    if card.hidden {
                                        badge(
                                            ui,
                                            "Ignored",
                                            palette.warn,
                                            Color32::from_rgba_unmultiplied(0xF0, 0xA8, 0x30, 28),
                                        );
                                    }
                                    if card.turbo_mode {
                                        badge(
                                            ui,
                                            "Turbo",
                                            Color32::from_rgb(0x4E, 0xB8, 0xFF),
                                            Color32::from_rgba_unmultiplied(0x4E, 0xB8, 0xFF, 28),
                                        );
                                    }
                                });

                                ui.add_space(5.0);

                                // Rate & Detection summary
                                let rate_text = match card.polling_rate {
                                    Some(r) => format!("{r} Hz"),
                                    None => format!(
                                        "Default · {} Hz",
                                        self.settings.default_game_polling_rate
                                    ),
                                };
                                let mode_text = match card.detection_mode {
                                    RuleDetectionMode::Default => match self.settings.detection_mode
                                    {
                                        DetectionMode::Foreground => "Default · Foreground",
                                        DetectionMode::Running => "Default · Running",
                                    },
                                    RuleDetectionMode::Foreground => "Foreground",
                                    RuleDetectionMode::Running => "Running process",
                                };
                                ui.label(
                                    RichText::new(format!("{rate_text}  ·  {mode_text}"))
                                        .size(11.5)
                                        .color(palette.text_muted),
                                );

                                ui.add_space(4.0);

                                // Live status row
                                let (dot_col, status_lbl, hover_tip) = if card.hidden {
                                    (palette.text_muted, "Ignored".to_string(), None)
                                } else {
                                    match activity {
                                        GameActivityState::Active => {
                                            let prefix = if self.runtime.detection_mode
                                                == Some(DetectionMode::Running)
                                            {
                                                "Running"
                                            } else {
                                                "Focused"
                                            };
                                            let active_rate = self.runtime.target_rate;
                                            (
                                                palette.accent,
                                                format!("{prefix} · {active_rate} Hz active"),
                                                None,
                                            )
                                        }
                                        GameActivityState::Ambiguous => {
                                            let shared_rate = self.runtime.target_rate;
                                            (
                                                palette.warn,
                                                format!("Copy unknown · {shared_rate} Hz shared"),
                                                Some("Windows did not expose the executable path, so the running installation cannot be identified. The shared polling rate still applies."),
                                            )
                                        }
                                        GameActivityState::Inactive => {
                                            (palette.text_muted, "Not active".to_string(), None)
                                        }
                                    }
                                };

                                let live_resp = ui.horizontal(|ui| {
                                    let (dot_rect, _) = ui.allocate_exact_size(
                                        Vec2::splat(7.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().circle_filled(dot_rect.center(), 3.5, dot_col);
                                    ui.label(
                                        RichText::new(status_lbl).size(11.5).color(dot_col),
                                    );
                                });
                                if let Some(tip) = hover_tip {
                                    live_resp.response.on_hover_text(tip);
                                }
                            })
                            .response
                            .interact(egui::Sense::click());

                        if resp.hovered() {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            clicked_index = Some(game_idx);
                        }
                    }
                });
                ui.add_space(spacing);
            }
        });

        if let Some(idx) = clicked_index {
            self.open_modal_for(idx);
        }
    }

    fn render_libraries_page(&mut self, ui: &mut egui::Ui, palette: &AppPalette, hwnd: isize) {
        let card_frame = || {
            Frame::new()
                .fill(palette.bg_card)
                .stroke(Stroke::new(1.0_f32, palette.border))
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::same(14))
        };

        ScrollArea::vertical().show(ui, |ui| {
            // Detected Libraries
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Detected libraries")
                            .strong()
                            .size(14.0)
                            .color(palette.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let rescan_btn =
                            ui.add_enabled(!self.scanning, egui::Button::new("Rescan"));
                        if rescan_btn.clicked() {
                            self.scanning = true;
                            self.status_text = "Scanning libraries…".to_string();
                            self.status_is_error = false;
                            (self.on_action)(SettingsUiAction::RescanLibraries);
                        }
                    });
                });
                ui.add_space(8.0);
                if self.libraries.is_empty() {
                    ui.label(
                        RichText::new("No game libraries detected.").color(palette.text_muted),
                    );
                } else {
                    for lib in &self.libraries {
                        Frame::new()
                            .fill(palette.bg_input)
                            .stroke(Stroke::new(1.0_f32, palette.border))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 1.0;
                                        ui.label(
                                            RichText::new(&lib.name)
                                                .strong()
                                                .size(12.5)
                                                .color(palette.text_primary),
                                        );
                                        ui.label(
                                            RichText::new(&lib.root)
                                                .monospace()
                                                .size(11.5)
                                                .color(palette.text_muted),
                                        )
                                        .on_hover_text(&lib.root);
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        badge(
                                            ui,
                                            if lib.custom { "Custom" } else { "Detected" },
                                            if lib.custom {
                                                palette.accent
                                            } else {
                                                palette.text_muted
                                            },
                                            if lib.custom {
                                                palette.accent_bg
                                            } else {
                                                palette.bg_card
                                            },
                                        );
                                    });
                                });
                            });
                        ui.add_space(5.0);
                    }
                }
            });

            ui.add_space(12.0);

            // Custom Game Folders
            let mut folder_changed = false;
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Custom game folders")
                            .strong()
                            .size(14.0)
                            .color(palette.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("+ Add Folder").clicked() {
                            if let Some(dir) = browse_folder_dialog(hwnd) {
                                let dir_str = dir.to_string_lossy().to_string();
                                let norm = normalize_windows_path(&dir_str);
                                if !self
                                    .game_folders
                                    .iter()
                                    .any(|f| normalize_windows_path(f) == norm)
                                {
                                    self.game_folders.push(dir_str);
                                    folder_changed = true;
                                } else {
                                    self.scanning = true;
                                    self.status_text = "Scanning libraries…".to_string();
                                    (self.on_action)(SettingsUiAction::RescanLibraries);
                                }
                            }
                        }
                    });
                });
                ui.add_space(8.0);
                if self.game_folders.is_empty() {
                    ui.label(RichText::new("No custom folders added.").color(palette.text_muted));
                } else {
                    let mut remove_idx = None;
                    for (idx, folder) in self.game_folders.iter().enumerate() {
                        Frame::new()
                            .fill(palette.bg_input)
                            .stroke(Stroke::new(1.0_f32, palette.border))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(folder)
                                            .monospace()
                                            .size(12.0)
                                            .color(palette.text_primary),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.button("Remove").clicked() {
                                            remove_idx = Some(idx);
                                        }
                                    });
                                });
                            });
                        ui.add_space(5.0);
                    }
                    if let Some(idx) = remove_idx {
                        self.game_folders.remove(idx);
                        folder_changed = true;
                    }
                }
            });

            if folder_changed {
                self.trigger_save(true);
            }
        });
    }

    fn render_diagnostics_page(&mut self, ui: &mut egui::Ui, palette: &AppPalette) {
        let mut changed = false;

        let card_frame = || {
            Frame::new()
                .fill(palette.bg_card)
                .stroke(Stroke::new(1.0_f32, palette.border))
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::same(14))
        };

        ScrollArea::vertical().show(ui, |ui| {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Diagnostic logging")
                        .strong()
                        .size(14.0)
                        .color(palette.text_primary),
                );
                ui.label(
                    RichText::new(
                        "Starts a dated per-program log in diagnostic-logs only while a configured executable is running. Keeps up to 10 log files.",
                    )
                    .size(12.0)
                    .color(palette.text_muted),
                );
                ui.add_space(8.0);
                if ui
                    .checkbox(
                        &mut self.settings.diagnostic_logging,
                        "Enable diagnostic logging",
                    )
                    .changed()
                {
                    changed = true;
                }
                if self.settings.diagnostic_logging {
                    ui.horizontal(|ui| {
                        ui.add_space(22.0);
                        if ui
                            .checkbox(
                                &mut self.settings.verbose_diagnostic_logging,
                                "Verbose diagnostics (process-scan & polling-loop details)",
                            )
                            .changed()
                        {
                            changed = true;
                        }
                    });
                }
                ui.add_space(8.0);
                if ui.button("Open logs folder").clicked() {
                    let _ = open_in_explorer(&self.diagnostic_logs_dir);
                    (self.on_action)(SettingsUiAction::OpenDiagnosticLogs);
                }
            });

            ui.add_space(12.0);

            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Advanced")
                        .strong()
                        .size(14.0)
                        .color(palette.text_primary),
                );
                ui.label(
                    RichText::new(format!(
                        "Recovery check interval ({MIN_POLLING_CHECK_INTERVAL_MS}–{MAX_POLLING_CHECK_INTERVAL_MS} ms, default 1500 ms). Foreground switching is event-driven."
                    ))
                    .size(12.0)
                    .color(palette.text_muted),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("Polling check interval (ms):");
                    let edit = egui::TextEdit::singleline(&mut self.polling_interval_text)
                        .desired_width(90.0);
                    let resp = ui.add(edit);
                    if resp.lost_focus() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if let Ok(val) = self.polling_interval_text.trim().parse::<u64>() {
                            if (MIN_POLLING_CHECK_INTERVAL_MS..=MAX_POLLING_CHECK_INTERVAL_MS)
                                .contains(&val)
                            {
                                if val != self.settings.polling_check_interval_ms {
                                    self.settings.polling_check_interval_ms = val;
                                    changed = true;
                                }
                            } else {
                                self.polling_interval_text =
                                    self.settings.polling_check_interval_ms.to_string();
                            }
                        } else {
                            self.polling_interval_text =
                                self.settings.polling_check_interval_ms.to_string();
                        }
                    }
                });

                ui.add_space(10.0);
                if ui.button("Open config.ini").clicked() {
                    let _ = open_in_notepad(&self.config_ini_path);
                    (self.on_action)(SettingsUiAction::OpenConfigIni);
                }
            });
        });

        if changed {
            self.trigger_save(false);
        }
    }

    fn render_modal(&mut self, ctx: &egui::Context, palette: &AppPalette, hwnd: isize) {
        if self.modal.is_none() {
            return;
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.modal = None;
            return;
        }

        // Dimmed backdrop
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("game_modal_backdrop"))
            .fixed_pos(screen.min)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                let resp = ui.allocate_response(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    0.0,
                    Color32::from_rgba_unmultiplied(0, 0, 0, 150),
                );
                if resp.clicked() {
                    self.modal = None;
                }
            });

        let Some(card_index) = self.modal.as_ref().map(|m| m.card_index) else {
            return;
        };
        let Some(card_snapshot) = self.games.get(card_index).cloned() else {
            self.modal = None;
            return;
        };

        let mut action_apply = false;
        let mut action_cancel = false;
        let mut action_remove_override = false;
        let mut action_delete = false;
        let turbo_supported = self.runtime.turbo_supported;
        let default_game_rate = self.settings.default_game_polling_rate;

        egui::Window::new("Configure Game")
            .id(egui::Id::new("game_edit_modal"))
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(470.0, 0.0))
            .order(egui::Order::Foreground)
            .frame(
                Frame::new()
                    .fill(palette.bg_card)
                    .stroke(Stroke::new(1.2_f32, palette.border))
                    .corner_radius(CornerRadius::same(11))
                    .inner_margin(Margin::same(18)),
            )
            .show(ctx, |ui| {
                let Some(modal) = &mut self.modal else {
                    return;
                };

                // Header
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(&card_snapshot.name)
                                .strong()
                                .size(16.0)
                                .color(palette.text_primary),
                        );
                        let kind_lbl = if card_snapshot.kind == GameCardKind::Auto {
                            "Automatically detected"
                        } else {
                            "Manual game"
                        };
                        ui.label(
                            RichText::new(format!("{} · {kind_lbl}", card_snapshot.source))
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("✕").clicked() {
                            action_cancel = true;
                        }
                    });
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(10.0);

                // Display Name
                ui.label(RichText::new("Display name").size(12.0).color(palette.text_muted));
                ui.add(
                    egui::TextEdit::singleline(&mut modal.name)
                        .char_limit(80)
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);

                // Executable
                ui.label(
                    RichText::new("Executable path or process name")
                        .size(12.0)
                        .color(palette.text_muted),
                );
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut modal.executable)
                            .desired_width(ui.available_width() - 84.0),
                    );
                    if ui.button("Browse…").clicked() {
                        if let Some(p) = browse_executable_dialog(hwnd) {
                            modal.executable = p.to_string_lossy().to_string();
                            modal.error = None;
                        }
                    }
                });
                ui.add_space(8.0);

                // Polling rate + Detection mode side-by-side
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Polling rate")
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                        let rate_lbl = match modal.polling_rate {
                            None => format!("Use default ({default_game_rate} Hz)"),
                            Some(r) => format!("{r} Hz"),
                        };
                        egui::ComboBox::from_id_salt("modal_rate")
                            .width(205.0)
                            .selected_text(rate_lbl)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut modal.polling_rate,
                                    None,
                                    format!("Use default ({default_game_rate} Hz)"),
                                );
                                for r in VALID_POLLING_RATES {
                                    ui.selectable_value(
                                        &mut modal.polling_rate,
                                        Some(r),
                                        format!("{r} Hz"),
                                    );
                                }
                            });
                    });

                    ui.add_space(12.0);

                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Detection mode")
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                        let det_lbl = match modal.detection_mode {
                            RuleDetectionMode::Default => "Use default",
                            RuleDetectionMode::Foreground => "Foreground window",
                            RuleDetectionMode::Running => "Running process",
                        };
                        egui::ComboBox::from_id_salt("modal_detection")
                            .width(205.0)
                            .selected_text(det_lbl)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut modal.detection_mode,
                                    RuleDetectionMode::Default,
                                    "Use default",
                                );
                                ui.selectable_value(
                                    &mut modal.detection_mode,
                                    RuleDetectionMode::Foreground,
                                    "Foreground window",
                                );
                                ui.selectable_value(
                                    &mut modal.detection_mode,
                                    RuleDetectionMode::Running,
                                    "Running process",
                                );
                            });
                    });
                });

                if turbo_supported {
                    ui.add_space(10.0);
                    ui.checkbox(&mut modal.turbo_mode, "Turbo Mode for this game");
                    ui.label(
                        RichText::new(
                            "Pulsar X2 CrazyLight only. Automatically turns off when this game no longer matches. Uses this game's detection mode.",
                        )
                        .size(11.0)
                        .color(palette.text_muted),
                    );
                }

                ui.add_space(8.0);
                ui.checkbox(&mut modal.hidden, "Hide and ignore this game");

                if let Some(err) = &modal.error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).size(12.0).color(palette.danger));
                }

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    if card_snapshot.kind == GameCardKind::Auto && card_snapshot.has_rule_override {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Remove override").color(palette.danger),
                                )
                                .stroke(Stroke::new(1.0_f32, palette.danger)),
                            )
                            .clicked()
                        {
                            action_remove_override = true;
                        }
                    } else if card_snapshot.kind == GameCardKind::Manual
                        && ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Delete game").color(palette.danger),
                                )
                                .stroke(Stroke::new(1.0_f32, palette.danger)),
                            )
                            .clicked()
                    {
                        action_delete = true;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let apply_btn = egui::Button::new(
                            RichText::new("Apply")
                                .strong()
                                .color(Color32::from_rgb(0x0B, 0x12, 0x0B)),
                        )
                        .fill(palette.accent);
                        if ui.add(apply_btn).clicked() {
                            action_apply = true;
                        }
                        if ui.button("Cancel").clicked() {
                            action_cancel = true;
                        }
                    });
                });
            });

        if action_apply {
            self.apply_modal();
        } else if action_remove_override {
            self.remove_override_from_modal();
        } else if action_delete {
            self.delete_manual_game_from_modal();
        } else if action_cancel {
            self.modal = None;
        }
    }
}

fn badge(ui: &mut egui::Ui, label: &str, text_col: Color32, fill: Color32) {
    Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(10.5).color(text_col));
        });
}

impl EguiWindowContent for SettingsWindowContent {
    fn ui(&mut self, ctx: &egui::Context, palette: &AppPalette, hwnd: isize) -> WindowControl {
        self.drain_backend_updates();

        egui::SidePanel::left("settings_sidebar")
            .resizable(false)
            .exact_width(226.0)
            .frame(
                Frame::new()
                    .fill(palette.bg_sidebar)
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                self.render_sidebar(ui, palette);
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg_window)
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                self.render_topbar(ui, palette);
                match self.page {
                    SettingsPage::General => self.render_general_page(ui, palette),
                    SettingsPage::Games => self.render_games_page(ctx, ui, palette, hwnd),
                    SettingsPage::Libraries => self.render_libraries_page(ui, palette, hwnd),
                    SettingsPage::Diagnostics => self.render_diagnostics_page(ui, palette),
                }
            });

        self.render_modal(ctx, palette, hwnd);
        WindowControl::default()
    }

    fn on_closed(&mut self) {
        (self.on_action)(SettingsUiAction::WindowClosed);
    }
}
