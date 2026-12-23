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
use crate::hardware::devices::LOGITECH_VENDOR_ID;
use crate::hardware::presentation::MouseStatusNormalizer;
use crate::platform::dialogs::{
    browse_executable_dialog, browse_folder_dialog, open_in_explorer, open_in_notepad,
};
use crate::tray::icons::polling_rate_color_rgb;
use crate::ui::scan_view::{ScanServices, ScanView};
use crate::ui::theme::{mix_rgb, AppPalette};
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
    ExternalConfigReloaded {
        rules: Vec<EditorRule>,
        game_metadata: Vec<GameMetadataEntry>,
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
    scan_services: ScanServices,
    /// Takes the place of the Diagnostics page while it is open.
    scan_view: Option<ScanView>,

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
        scan_services: ScanServices,
        on_action: impl Fn(SettingsUiAction) + 'static,
    ) -> Self {
        let status_is_error = !snapshot.warnings.is_empty();
        let status_text = if status_is_error {
            snapshot.warnings.join(" ")
        } else {
            String::new()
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
            scan_services,
            scan_view: None,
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
                SettingsBackendUpdate::ExternalConfigReloaded {
                    rules,
                    game_metadata,
                    libraries,
                    games,
                } => {
                    if !self.save_coord.is_saving() {
                        let open_modal_id = self
                            .modal
                            .as_ref()
                            .and_then(|m| self.games.get(m.card_index))
                            .map(|c| c.id.clone());
                        self.rules = rules;
                        self.game_metadata = game_metadata;
                        self.libraries = libraries;
                        self.games = games;
                        if let Some(modal_id) = open_modal_id {
                            if let Some(new_idx) = self.games.iter().position(|c| c.id == modal_id)
                            {
                                if let Some(modal) = &mut self.modal {
                                    modal.card_index = new_idx;
                                }
                            } else {
                                self.modal = None;
                            }
                        }
                    }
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
            ui.add_space(4.0);
            // Brand mark + Title
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (mark_rect, _) =
                    ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::hover());
                ui.painter().rect_filled(mark_rect, 8.0, palette.accent);
                ui.painter().text(
                    mark_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "4K",
                    egui::FontId::proportional(13.0),
                    Color32::from_rgb(0x06, 0x10, 0x06),
                );
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        RichText::new("Auto Polling Rate")
                            .strong()
                            .size(13.5)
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
                .corner_radius(CornerRadius::same(9))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.label(
                            RichText::new(&mouse_text)
                                .size(11.5)
                                .color(palette.text_primary),
                        );

                        if let Some(err) = self.runtime.error.as_deref().filter(|s| !s.is_empty()) {
                            if self.runtime.device_name.is_some() {
                                let badge = self
                                    .runtime
                                    .error_kind
                                    .map(|k| k.ui_badge_label())
                                    .unwrap_or("HID ERROR");
                                let pill_fill = mix_rgb(palette.bg_card, palette.danger, 0.18);
                                let pill_border = mix_rgb(palette.bg_card, palette.danger, 0.55);
                                pill_badge(ui, badge, palette.danger, pill_fill, Some(pill_border));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(err).size(10.5).color(palette.text_muted),
                                    )
                                    .truncate(),
                                );
                            }
                        }

                        if let Some(rate) = self.runtime.current_rate {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let (r, g, b) =
                                    polling_rate_color_rgb(rate).unwrap_or((0x44, 0xD6, 0x2C));
                                let rate_col = Color32::from_rgb(r, g, b);
                                let pill_fill = mix_rgb(palette.bg_card, rate_col, 0.20);
                                let pill_border = mix_rgb(palette.bg_card, rate_col, 0.55);
                                let pill_text = if palette.dark {
                                    mix_rgb(palette.text_primary, rate_col, 0.45)
                                } else {
                                    mix_rgb(palette.text_primary, rate_col, 0.65)
                                };
                                pill_badge(
                                    ui,
                                    &format!("{rate} Hz"),
                                    pill_text,
                                    pill_fill,
                                    Some(pill_border),
                                );
                                if self.runtime.queries_paused {
                                    ui.label(
                                        RichText::new("Idle")
                                            .size(11.0)
                                            .color(palette.text_muted),
                                    );
                                }
                            });
                        }

                        if self.runtime.battery_percent.is_some()
                            || self.runtime.charging == Some(true)
                        {
                            let pct_opt = self.runtime.battery_percent;
                            let charging = self.runtime.charging == Some(true);
                            let low = !charging && pct_opt.map(|p| p <= 20).unwrap_or(false);
                            let bar_col = if low { palette.danger } else { palette.accent };
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if let Some(pct) = pct_opt {
                                    let bar_w = 88.0;
                                    let (rect, _) = ui.allocate_exact_size(
                                        Vec2::new(bar_w, 7.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(rect, 3.5, palette.bg_input);
                                    let fill_w =
                                        (bar_w * (f32::from(pct) / 100.0)).clamp(2.0, bar_w);
                                    let fill_rect = egui::Rect::from_min_size(
                                        rect.min,
                                        Vec2::new(fill_w, 7.0),
                                    );
                                    ui.painter().rect_filled(fill_rect, 3.5, bar_col);
                                    let label = if charging {
                                        format!("{pct}% · Charging")
                                    } else {
                                        format!("{pct}%")
                                    };
                                    ui.label(
                                        RichText::new(label)
                                            .size(11.0)
                                            .color(palette.text_muted),
                                    );
                                } else if charging {
                                    let (dot_r, _) = ui.allocate_exact_size(
                                        Vec2::splat(7.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter()
                                        .circle_filled(dot_r.center(), 3.2, palette.accent);
                                    ui.label(
                                        RichText::new("Charging")
                                            .size(11.0)
                                            .color(palette.text_muted),
                                    );
                                }
                            });
                        }
                    });
                })
                .response;

            if !mouse_tooltip.is_empty() {
                card_resp.on_hover_text(mouse_tooltip);
            }

            ui.add_space(14.0);

            // Navigation Tabs with crisp vector icons
            let visible_games = self.games.iter().filter(|g| !g.hidden).count();
            let lib_count = self.libraries.len();
            let nav_items: [(SettingsPage, &str, Option<usize>); 4] = [
                (SettingsPage::General, "General", None),
                (SettingsPage::Games, "Games", Some(visible_games)),
                (SettingsPage::Libraries, "Game Libraries", Some(lib_count)),
                (SettingsPage::Diagnostics, "Diagnostics", None),
            ];

            ui.spacing_mut().item_spacing.y = 4.0;
            for (page, label, count_opt) in nav_items {
                let selected = self.page == page;
                let avail_w = ui.available_width();
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(avail_w, 36.0), egui::Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let bg = if selected {
                    palette.accent_bg
                } else if resp.hovered() {
                    palette.bg_card_hover
                } else {
                    Color32::TRANSPARENT
                };
                if bg != Color32::TRANSPARENT {
                    ui.painter().rect_filled(rect, 8.0, bg);
                }
                let icon_col = if selected {
                    palette.accent
                } else {
                    palette.text_muted
                };
                let text_col = if selected {
                    palette.accent_text
                } else {
                    palette.text_primary
                };

                let icon_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.left() + 20.0, rect.center().y),
                    Vec2::splat(15.0),
                );
                draw_nav_icon(ui.painter(), icon_rect, page, icon_col);

                ui.painter().text(
                    egui::pos2(rect.left() + 36.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    label,
                    egui::FontId::proportional(13.0),
                    text_col,
                );

                if let Some(count) = count_opt {
                    ui.painter().text(
                        egui::pos2(rect.right() - 12.0, rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        count.to_string(),
                        egui::FontId::proportional(11.5),
                        if selected {
                            palette.accent_text
                        } else {
                            palette.text_muted
                        },
                    );
                }

                if resp.clicked() {
                    self.page = page;
                }
            }

            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                ui.add_space(4.0);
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
                        .size(21.0)
                        .color(palette.text_primary),
                );
                ui.label(RichText::new(subtitle).size(12.5).color(palette.text_muted));
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.status_text.is_empty() {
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
                    ui.add_space(10.0);
                }
                let (pill_text, dot_col, text_col, bg_col, border_col) = if self.runtime.enabled {
                    (
                        "Detection Active",
                        palette.accent,
                        palette.accent_text,
                        palette.accent_bg,
                        palette.accent_border,
                    )
                } else {
                    (
                        "Detection Paused",
                        palette.warn,
                        palette.warn,
                        palette.warn_bg,
                        mix_rgb(palette.bg_window, palette.warn, 0.42),
                    )
                };
                let galley = ui.painter().layout_no_wrap(
                    pill_text.to_string(),
                    egui::FontId::proportional(11.5),
                    text_col,
                );
                let pill_size = Vec2::new(galley.size().x + 30.0, 24.0);
                let (pill_rect, _) = ui.allocate_exact_size(pill_size, egui::Sense::hover());
                ui.painter().rect_filled(pill_rect, 12.0, bg_col);
                ui.painter().rect_stroke(
                    pill_rect,
                    12.0,
                    Stroke::new(1.0_f32, border_col),
                    egui::StrokeKind::Inside,
                );
                let dot_center = egui::pos2(pill_rect.left() + 12.0, pill_rect.center().y);
                ui.painter().circle_filled(dot_center, 3.2, dot_col);
                let text_pos = egui::pos2(
                    pill_rect.left() + 21.0,
                    pill_rect.center().y - galley.size().y * 0.5,
                );
                ui.painter().galley(text_pos, galley, text_col);
            });
        });
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(10.0);
    }

    fn render_general_page(&mut self, ui: &mut egui::Ui, palette: &AppPalette) {
        let mut changed = false;
        let mut changed_auto_detect = false;

        let card_frame = || {
            Frame::new()
                .fill(palette.bg_card)
                .stroke(Stroke::new(1.0_f32, palette.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
        };

        ScrollArea::vertical().show(ui, |ui| {
            let content_w = (ui.available_width() - 10.0).max(540.0);
            let gap = 12.0;
            let col_w = ((content_w - gap) / 2.0).floor();
            let inner_col_w = (col_w - 32.0).max(180.0);
            let full_inner_w = (content_w - 32.0).max(360.0);

            // Section header
            ui.label(
                RichText::new("Behavior")
                    .strong()
                    .size(15.0)
                    .color(palette.text_primary),
            );
            ui.label(
                RichText::new("Defaults used when a game does not have its own override.")
                    .size(12.0)
                    .color(palette.text_muted),
            );
            ui.add_space(8.0);

            // Row 1: Inactive polling rate | Default game polling rate
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;

                ui.allocate_ui_with_layout(
                    Vec2::new(col_w, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        card_frame().show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(inner_col_w);
                                ui.set_min_height(92.0);
                                ui.spacing_mut().item_spacing.y = 6.0;
                                ui.label(
                                    RichText::new("Inactive polling rate")
                                        .strong()
                                        .size(13.5)
                                        .color(palette.text_primary),
                                );
                                ui.label(
                                    RichText::new(
                                        "Used when no configured or automatically detected game is active.",
                                    )
                                    .size(12.0)
                                    .color(palette.text_muted),
                                );
                                ui.add_space(4.0);
                                egui::ComboBox::from_id_salt("inactive_rate")
                                    .width(inner_col_w)
                                    .selected_text(format!(
                                        "{} Hz",
                                        self.settings.inactive_polling_rate
                                    ))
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
                        });
                    },
                );

                ui.allocate_ui_with_layout(
                    Vec2::new(col_w, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        card_frame().show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(inner_col_w);
                                ui.set_min_height(92.0);
                                ui.spacing_mut().item_spacing.y = 6.0;
                                ui.label(
                                    RichText::new("Default game polling rate")
                                        .strong()
                                        .size(13.5)
                                        .color(palette.text_primary),
                                );
                                ui.label(
                                    RichText::new(
                                        "Automatically detected games inherit this unless customized.",
                                    )
                                    .size(12.0)
                                    .color(palette.text_muted),
                                );
                                ui.add_space(4.0);
                                egui::ComboBox::from_id_salt("default_game_rate")
                                    .width(inner_col_w)
                                    .selected_text(format!(
                                        "{} Hz",
                                        self.settings.default_game_polling_rate
                                    ))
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
                    },
                );
            });

            ui.add_space(12.0);

            // Row 2: Default detection mode | Startup
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;

                ui.allocate_ui_with_layout(
                    Vec2::new(col_w, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        card_frame().show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(inner_col_w);
                                ui.set_min_height(98.0);
                                ui.spacing_mut().item_spacing.y = 6.0;
                                ui.label(
                                    RichText::new("Default detection mode")
                                        .strong()
                                        .size(13.5)
                                        .color(palette.text_primary),
                                );
                                ui.label(
                                    RichText::new(
                                        "Individual games can override this when foreground detection is blocked by elevation.",
                                    )
                                    .size(12.0)
                                    .color(palette.text_muted),
                                );
                                ui.add_space(4.0);
                                let label = match self.settings.detection_mode {
                                    DetectionMode::Foreground => "Foreground window",
                                    DetectionMode::Running => "Running process",
                                };
                                egui::ComboBox::from_id_salt("detection_mode")
                                    .width(inner_col_w)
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
                        });
                    },
                );

                ui.allocate_ui_with_layout(
                    Vec2::new(col_w, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        card_frame().show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(inner_col_w);
                                ui.set_min_height(98.0);
                                ui.spacing_mut().item_spacing.y = 6.0;
                                ui.label(
                                    RichText::new("Startup")
                                        .strong()
                                        .size(13.5)
                                        .color(palette.text_primary),
                                );
                                ui.label(
                                    RichText::new(
                                        "Launch the polling-rate switcher automatically with Windows.",
                                    )
                                    .size(12.0)
                                    .color(palette.text_muted),
                                );
                                ui.add_space(8.0);
                                if razer_checkbox(
                                    ui,
                                    palette,
                                    &mut self.settings.autostart,
                                    "Start with Windows",
                                )
                                .changed()
                                {
                                    changed = true;
                                }
                            });
                        });
                    },
                );
            });

            ui.add_space(12.0);

            // Row 3: Updates card (full width with right-aligned Check now button)
            static SCOOP_MANAGED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let scoop_managed = *SCOOP_MANAGED.get_or_init(|| {
                std::env::current_exe().is_ok_and(|exe| {
                    crate::updater::installer::detect_install_kind(&exe)
                        == crate::updater::installer::InstallKind::Scoop
                })
            });
            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Updates")
                                .strong()
                                .size(13.5)
                                .color(palette.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button(if scoop_managed {"Scoop update instructions"} else {"Check for Updates"}).clicked() {
                                (self.on_action)(SettingsUiAction::CheckForUpdates);
                            }
                        });
                    });
                    ui.label(
                        RichText::new(
                            if scoop_managed {"Updates are managed by Scoop. Exit the tray app before updating."} else {"Check GitHub once a day for a newer app build. Manual checks remain available here and in the tray menu."},
                        )
                        .size(12.0)
                        .color(palette.text_muted),
                    );
                    ui.add_space(4.0);
                    if !scoop_managed && razer_checkbox(
                        ui,
                        palette,
                        &mut self.settings.automatic_update_checks,
                        "Automatically check for updates",
                    )
                    .changed()
                    {
                        changed = true;
                    }
                });
            });

            ui.add_space(12.0);

            // Row 4: Automatic game detection card
            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.label(
                        RichText::new("Automatic game detection")
                            .strong()
                            .size(13.5)
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new(
                            "Discover common Steam, Xbox, Epic, EA, GOG, Ubisoft, Riot, Rockstar, Amazon Games, itch.io, Heroic, and HoYoPlay library locations. Custom folders are always honored.",
                        )
                        .size(12.0)
                        .color(palette.text_muted),
                    );
                    ui.add_space(4.0);
                    if razer_checkbox(
                        ui,
                        palette,
                        &mut self.settings.auto_detect_games,
                        "Automatically detect game libraries",
                    )
                    .changed()
                    {
                        changed_auto_detect = true;
                    }
                });
            });

            ui.add_space(12.0);

            // Row 5: Battery status card
            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.label(
                        RichText::new("Battery status")
                            .strong()
                            .size(13.5)
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new(
                            "Check wireless mouse battery every 5 minutes in the background for the tray icon and tooltip. Turning this off eliminates background wireless battery queries; wired charging status and open-Settings reads still work.",
                        )
                        .size(12.0)
                        .color(palette.text_muted),
                    );
                    ui.add_space(4.0);
                    if razer_checkbox(
                        ui,
                        palette,
                        &mut self.settings.background_battery_polling,
                        "Poll wireless battery in the background (every 5 minutes)",
                    )
                    .changed()
                    {
                        changed = true;
                    }
                });
            });

            // Row 6: only for the mouse it is about, or to switch it off again
            if self.settings.override_onboard_profile
                || self.runtime.detected_vendor_id == Some(LOGITECH_VENDOR_ID)
            {
                ui.add_space(12.0);
                card_frame().show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(full_inner_w);
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.label(
                            RichText::new("Logitech onboard profile")
                                .strong()
                                .size(13.5)
                                .color(palette.text_primary),
                        );
                        ui.label(
                            RichText::new(
                                "The mouse refuses other polling rates while it uses the profile in its own memory, which it does whenever G HUB is closed. With this on, the app switches that profile off while another rate is needed, then back on. Button and click settings from the profile may not apply in the meantime.",
                            )
                            .size(12.0)
                            .color(palette.text_muted),
                        );
                        ui.add_space(4.0);
                        if razer_checkbox(
                            ui,
                            palette,
                            &mut self.settings.override_onboard_profile,
                            "Switch off the onboard profile when needed",
                        )
                        .changed()
                        {
                            changed = true;
                        }
                    });
                });
            }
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
        ui.label(
            RichText::new("Click a game to customize its polling rate or detection mode.")
                .size(12.0)
                .color(palette.text_muted),
        );
        ui.add_space(6.0);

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

        // Toolbar: Expanding Search + Segmented Filter Pill Group + Add Game Button
        let toolbar_w = ui.available_width();
        let search_w = (toolbar_w - 495.0).clamp(180.0, 380.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let search = egui::TextEdit::singleline(&mut self.search_query)
                .hint_text("Search games or executables…")
                .desired_width(search_w);
            ui.add_sized(Vec2::new(search_w, 32.0), search);
            if !self.search_query.is_empty() && ui.button("✕").clicked() {
                self.search_query.clear();
            }

            // Segmented filter control matching Electron's clean unified container
            Frame::new()
                .fill(palette.bg_card)
                .stroke(Stroke::new(1.0_f32, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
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
                            let btn =
                                egui::Button::new(RichText::new(lbl).size(12.0).color(if active {
                                    palette.text_primary
                                } else {
                                    palette.text_muted
                                }))
                                .fill(if active {
                                    palette.bg_input
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .stroke(if active {
                                    Stroke::new(1.0_f32, palette.border_strong)
                                } else {
                                    Stroke::NONE
                                })
                                .corner_radius(CornerRadius::same(6))
                                .min_size(Vec2::new(0.0, 26.0));
                            if ui.add(btn).clicked() {
                                self.filter = flt;
                            }
                        }
                    });
                });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let add_btn = egui::Button::new(
                    RichText::new("+ Add Game")
                        .strong()
                        .size(12.5)
                        .color(Color32::from_rgb(0x06, 0x12, 0x06)),
                )
                .fill(palette.accent)
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(7))
                .min_size(Vec2::new(104.0, 32.0));
                if ui.add(add_btn).clicked() {
                    self.handle_add_game(hwnd);
                }
            });
        });

        ui.add_space(12.0);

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
        let spacing = 10.0;
        // Reserve 12px for scrollbar gutter so right-hand column never clips
        let grid_w = (ui.available_width() - 12.0).max(420.0);
        let cols = ((grid_w + spacing) / 205.0).floor().clamp(2.0, 4.0) as usize;
        let card_w = ((grid_w - spacing * (cols as f32 - 1.0)) / cols as f32).floor();
        let inner_w = (card_w - 24.0).max(140.0);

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

                        // Strict vertical fixed-width cell so cards NEVER lay out horizontally!
                        ui.allocate_ui_with_layout(
                            Vec2::new(card_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                let card_id = ui.make_persistent_id(("game_card", &card.id));
                                let is_hovered = ui
                                    .ctx()
                                    .read_response(card_id)
                                    .map(|r| r.hovered())
                                    .unwrap_or(false);

                                let fill_col = if is_hovered {
                                    palette.bg_card_hover
                                } else {
                                    palette.bg_card
                                };
                                let border_col = match activity {
                                    GameActivityState::Active => palette.accent,
                                    GameActivityState::Ambiguous => palette.warn,
                                    GameActivityState::Inactive => {
                                        if is_hovered {
                                            palette.border_strong
                                        } else {
                                            palette.border
                                        }
                                    }
                                };
                                let stroke_w = if activity == GameActivityState::Inactive {
                                    1.0_f32
                                } else {
                                    1.5_f32
                                };

                                let frame_resp = Frame::new()
                                    .fill(fill_col)
                                    .stroke(Stroke::new(stroke_w, border_col))
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.vertical(|ui| {
                                            ui.set_width(inner_w);
                                            ui.set_max_width(inner_w);
                                            ui.set_min_height(136.0);
                                            ui.spacing_mut().item_spacing.y = 6.0;

                                            // Header row: 34x34 Icon + bounded vertical Name & exe
                                            ui.horizontal_top(|ui| {
                                                ui.spacing_mut().item_spacing.x = 10.0;
                                                if let Some(handle) = tex {
                                                    ui.add(
                                                        egui::Image::new((
                                                            handle.id(),
                                                            Vec2::splat(34.0),
                                                        ))
                                                        .corner_radius(CornerRadius::same(7)),
                                                    );
                                                } else {
                                                    let initial = card
                                                        .name
                                                        .chars()
                                                        .next()
                                                        .unwrap_or('G')
                                                        .to_ascii_uppercase()
                                                        .to_string();
                                                    let (ic_rect, _) = ui.allocate_exact_size(
                                                        Vec2::splat(34.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    ui.painter().rect_filled(
                                                        ic_rect,
                                                        7.0,
                                                        palette.bg_input,
                                                    );
                                                    ui.painter().rect_stroke(
                                                        ic_rect,
                                                        7.0,
                                                        Stroke::new(1.0_f32, palette.border),
                                                        egui::StrokeKind::Inside,
                                                    );
                                                    ui.painter().text(
                                                        ic_rect.center(),
                                                        egui::Align2::CENTER_CENTER,
                                                        initial,
                                                        egui::FontId::proportional(15.0),
                                                        palette.text_primary,
                                                    );
                                                }

                                                let text_w = (inner_w - 44.0).max(80.0);
                                                ui.allocate_ui_with_layout(
                                                    Vec2::new(text_w, 0.0),
                                                    Layout::top_down(Align::Min),
                                                    |ui| {
                                                        ui.set_max_width(text_w);
                                                        ui.spacing_mut().item_spacing.y = 2.0;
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
                                                    },
                                                );
                                            });

                                            // Non-wrapping uppercase pill badges
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().interact_size.y = 16.0;
                                                ui.spacing_mut().item_spacing =
                                                    Vec2::new(4.0, 4.0);
                                                let src_upper = card.source.to_ascii_uppercase();
                                                pill_badge(
                                                    ui,
                                                    &src_upper,
                                                    palette.text_muted,
                                                    palette.bg_input,
                                                    Some(palette.border),
                                                );
                                                if card.customized && !card.hidden {
                                                    pill_badge(
                                                        ui,
                                                        "CUSTOMIZED",
                                                        palette.accent_text,
                                                        palette.accent_bg,
                                                        Some(palette.accent_border),
                                                    );
                                                }
                                                if card.hidden {
                                                    pill_badge(
                                                        ui,
                                                        "IGNORED",
                                                        palette.warn,
                                                        palette.warn_bg,
                                                        Some(mix_rgb(
                                                            palette.bg_card,
                                                            palette.warn,
                                                            0.45,
                                                        )),
                                                    );
                                                }
                                                if card.turbo_mode {
                                                    pill_badge(
                                                        ui,
                                                        "TURBO",
                                                        palette.turbo,
                                                        palette.turbo_bg,
                                                        Some(mix_rgb(
                                                            palette.bg_card,
                                                            palette.turbo,
                                                            0.45,
                                                        )),
                                                    );
                                                }
                                            });

                                            ui.add_space(2.0);

                                            // Compact stacked metadata footer
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 2.0;
                                                let (rate_text, rate_col) = match card.polling_rate
                                                {
                                                    Some(r) => (
                                                        format!("{r} Hz"),
                                                        palette.text_primary,
                                                    ),
                                                    None => (
                                                        format!(
                                                            "Default · {} Hz",
                                                            self.settings.default_game_polling_rate
                                                        ),
                                                        palette.text_muted,
                                                    ),
                                                };
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(rate_text)
                                                            .size(11.5)
                                                            .color(rate_col),
                                                    )
                                                    .truncate(),
                                                );

                                                let mode_text = match card.detection_mode {
                                                    RuleDetectionMode::Default => {
                                                        match self.settings.detection_mode {
                                                            DetectionMode::Foreground => {
                                                                "Default · Foreground"
                                                            }
                                                            DetectionMode::Running => {
                                                                "Default · Running"
                                                            }
                                                        }
                                                    }
                                                    RuleDetectionMode::Foreground => "Foreground",
                                                    RuleDetectionMode::Running => "Running process",
                                                };
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(mode_text)
                                                            .size(11.5)
                                                            .color(palette.text_muted),
                                                    )
                                                    .truncate(),
                                                );

                                                let (dot_col, status_lbl, hover_tip) = if card
                                                    .hidden
                                                {
                                                    (
                                                        palette.text_muted,
                                                        "Ignored".to_string(),
                                                        None,
                                                    )
                                                } else {
                                                    match activity {
                                                        GameActivityState::Active => {
                                                            let prefix =
                                                                if self.runtime.detection_mode
                                                                    == Some(DetectionMode::Running)
                                                                {
                                                                    "Running"
                                                                } else {
                                                                    "Focused"
                                                                };
                                                            let active_rate =
                                                                self.runtime.target_rate;
                                                            (
                                                                palette.accent,
                                                                format!(
                                                                    "{prefix} · {active_rate} Hz"
                                                                ),
                                                                None,
                                                            )
                                                        }
                                                        GameActivityState::Ambiguous => {
                                                            let shared_rate =
                                                                self.runtime.target_rate;
                                                            (
                                                                palette.warn,
                                                                format!(
                                                                    "Copy unknown · {shared_rate} Hz"
                                                                ),
                                                                Some("Windows did not expose the executable path, so the running installation cannot be identified. The shared polling rate still applies."),
                                                            )
                                                        }
                                                        GameActivityState::Inactive => (
                                                            palette.text_muted,
                                                            "Not active".to_string(),
                                                            None,
                                                        ),
                                                    }
                                                };

                                                let live_resp = ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 5.0;
                                                    let (dot_rect, _) = ui.allocate_exact_size(
                                                        Vec2::splat(7.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    ui.painter().circle_filled(
                                                        dot_rect.center(),
                                                        3.2,
                                                        dot_col,
                                                    );
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(status_lbl)
                                                                .size(11.5)
                                                                .color(dot_col),
                                                        )
                                                        .truncate(),
                                                    );
                                                });
                                                if let Some(tip) = hover_tip {
                                                    live_resp.response.on_hover_text(tip);
                                                }
                                            });
                                        });
                                    })
                                    .response;

                                let resp =
                                    ui.interact(frame_resp.rect, card_id, egui::Sense::click());
                                if resp.hovered() {
                                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    clicked_index = Some(game_idx);
                                }
                            },
                        );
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
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
        };

        ScrollArea::vertical().show(ui, |ui| {
            let full_inner_w = (ui.available_width() - 42.0).max(360.0);

            // Detected Libraries
            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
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
                                .corner_radius(CornerRadius::same(7))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(full_inner_w - 24.0);
                                    ui.horizontal(|ui| {
                                        let path_w = (full_inner_w - 110.0).max(160.0);
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(path_w, 0.0),
                                            Layout::top_down(Align::Min),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.y = 2.0;
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&lib.name)
                                                            .strong()
                                                            .size(12.5)
                                                            .color(palette.text_primary),
                                                    )
                                                    .truncate(),
                                                );
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&lib.root)
                                                            .monospace()
                                                            .size(11.5)
                                                            .color(palette.text_muted),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(&lib.root);
                                            },
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                pill_badge(
                                                    ui,
                                                    if lib.custom { "CUSTOM" } else { "DETECTED" },
                                                    if lib.custom {
                                                        palette.accent_text
                                                    } else {
                                                        palette.text_muted
                                                    },
                                                    if lib.custom {
                                                        palette.accent_bg
                                                    } else {
                                                        palette.bg_card
                                                    },
                                                    Some(if lib.custom {
                                                        palette.accent_border
                                                    } else {
                                                        palette.border
                                                    }),
                                                );
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                        }
                    }
                });
            });

            ui.add_space(12.0);

            // Custom Game Folders
            let mut folder_changed = false;
            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Custom game folders")
                                .strong()
                                .size(14.0)
                                .color(palette.text_primary),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let add_btn = egui::Button::new(
                                RichText::new("+ Add Folder")
                                    .strong()
                                    .size(12.0)
                                    .color(Color32::from_rgb(0x06, 0x12, 0x06)),
                            )
                            .fill(palette.accent)
                            .stroke(Stroke::NONE);
                            if ui.add(add_btn).clicked() {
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
                        ui.label(
                            RichText::new("No custom folders added.").color(palette.text_muted),
                        );
                    } else {
                        let mut remove_idx = None;
                        for (idx, folder) in self.game_folders.iter().enumerate() {
                            Frame::new()
                                .fill(palette.bg_input)
                                .stroke(Stroke::new(1.0_f32, palette.border))
                                .corner_radius(CornerRadius::same(7))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(full_inner_w - 24.0);
                                    ui.horizontal(|ui| {
                                        let path_w = (full_inner_w - 110.0).max(160.0);
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(path_w, 0.0),
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(folder)
                                                            .monospace()
                                                            .size(12.0)
                                                            .color(palette.text_primary),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(folder);
                                            },
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui.button("Remove").clicked() {
                                                    remove_idx = Some(idx);
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                        }
                        if let Some(idx) = remove_idx {
                            self.game_folders.remove(idx);
                            folder_changed = true;
                        }
                    }
                });
            });

            if folder_changed {
                self.trigger_save(true);
            }
        });
    }

    fn render_diagnostics_page(&mut self, ui: &mut egui::Ui, palette: &AppPalette) {
        if let Some(view) = &mut self.scan_view {
            if view.ui(ui, palette, &self.runtime) {
                self.scan_view = None;
            }
            return;
        }
        let mut changed = false;

        let card_frame = || {
            Frame::new()
                .fill(palette.bg_card)
                .stroke(Stroke::new(1.0_f32, palette.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(16))
        };

        ScrollArea::vertical().show(ui, |ui| {
            let full_inner_w = (ui.available_width() - 42.0).max(360.0);

            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.label(
                        RichText::new("Hardware status")
                            .strong()
                            .size(14.0)
                            .color(palette.text_primary),
                    );
                    let dev_line = match (
                        self.runtime.device_name.as_deref(),
                        self.runtime.detected_vendor_id,
                        self.runtime.detected_product_id,
                        self.runtime.backend.as_deref(),
                    ) {
                        (Some(name), Some(vid), Some(pid), Some(backend)) => {
                            format!("{name} ({vid:04X}:{pid:04X}, backend: {backend})")
                        }
                        (Some(name), _, _, Some(backend)) => {
                            format!("{name} (backend: {backend})")
                        }
                        (Some(name), _, _, None) => name.to_string(),
                        _ => "No supported mouse detected".to_string(),
                    };
                    ui.label(
                        RichText::new(format!("Detected device: {dev_line}"))
                            .size(12.0)
                            .color(palette.text_primary),
                    );
                    if let Some(rate) = self.runtime.current_rate {
                        ui.label(
                            RichText::new(format!("Current polling rate: {rate} Hz"))
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                    }
                    if let Some(err) = self.runtime.error.as_deref().filter(|s| !s.is_empty()) {
                        let kind_label = self
                            .runtime
                            .error_kind
                            .map(|k| k.ui_detail_prefix())
                            .unwrap_or("Hardware error");
                        ui.label(
                            RichText::new(format!("{kind_label}: {err}"))
                                .size(12.0)
                                .color(palette.danger),
                        );
                    }
                });
            });

            ui.add_space(12.0);

            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.label(
                        RichText::new("Mouse not supported?")
                            .strong()
                            .size(14.0)
                            .color(palette.text_primary),
                    );
                    ui.label(
                        RichText::new("Scan it and send us a report so we can add it.")
                            .size(12.0)
                            .color(palette.text_muted),
                    );
                    ui.add_space(4.0);
                    if ui.button("Scan my mouse").clicked() {
                        self.scan_view = Some(ScanView::new(self.scan_services.clone()));
                    }
                });
            });

            ui.add_space(12.0);

            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
                    ui.spacing_mut().item_spacing.y = 6.0;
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
                    ui.add_space(4.0);
                    if razer_checkbox(
                        ui,
                        palette,
                        &mut self.settings.diagnostic_logging,
                        "Enable diagnostic logging",
                    )
                    .changed()
                    {
                        changed = true;
                    }
                    if self.settings.diagnostic_logging {
                        ui.horizontal(|ui| {
                            ui.add_space(26.0);
                            if razer_checkbox(
                                ui,
                                palette,
                                &mut self.settings.verbose_diagnostic_logging,
                                "Verbose diagnostics (process-scan & polling-loop details)",
                            )
                            .changed()
                            {
                                changed = true;
                            }
                        });
                    }
                    ui.add_space(6.0);
                    if ui.button("Open logs folder").clicked() {
                        let _ = open_in_explorer(&self.diagnostic_logs_dir);
                        (self.on_action)(SettingsUiAction::OpenDiagnosticLogs);
                    }
                });
            });

            ui.add_space(12.0);

            card_frame().show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(full_inner_w);
                    ui.spacing_mut().item_spacing.y = 6.0;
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
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Polling check interval (ms):");
                        let edit = egui::TextEdit::singleline(&mut self.polling_interval_text)
                            .desired_width(96.0);
                        let resp = ui.add_sized(Vec2::new(96.0, 30.0), edit);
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

                    ui.add_space(6.0);
                    if ui.button("Open config.ini").clicked() {
                        let _ = open_in_notepad(&self.config_ini_path);
                        (self.on_action)(SettingsUiAction::OpenConfigIni);
                    }
                });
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
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("game_modal_backdrop"))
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
            .id(egui::Id::unique("game_edit_modal"))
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
                    razer_checkbox(ui, palette, &mut modal.turbo_mode, "Turbo Mode for this game");
                    ui.label(
                        RichText::new(
                            "Pulsar X2 CrazyLight only. Automatically turns off when this game no longer matches. Uses this game's detection mode.",
                        )
                        .size(11.0)
                        .color(palette.text_muted),
                    );
                }

                ui.add_space(8.0);
                razer_checkbox(ui, palette, &mut modal.hidden, "Hide and ignore this game");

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

fn pill_badge(
    ui: &mut egui::Ui,
    label: &str,
    text_col: Color32,
    fill: Color32,
    border: Option<Color32>,
) {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), egui::FontId::proportional(9.5), text_col);
    let size = Vec2::new(galley.size().x + 12.0, 18.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, 9.0, fill);
    if let Some(bcol) = border {
        ui.painter().rect_stroke(
            rect,
            9.0,
            Stroke::new(1.0_f32, bcol),
            egui::StrokeKind::Inside,
        );
    }
    let pos = egui::pos2(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(pos, galley, text_col);
}

fn razer_checkbox(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    checked: &mut bool,
    label: &str,
) -> egui::Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 9.0;
        let (box_rect, mut resp) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::click());
        let text_resp = ui.add(
            egui::Label::new(RichText::new(label).size(13.0).color(palette.text_primary))
                .sense(egui::Sense::click()),
        );
        if resp.hovered() || text_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() || text_resp.clicked() {
            *checked = !*checked;
            resp.mark_changed();
        }
        let hovered = resp.hovered() || text_resp.hovered();
        let (fill, stroke) = if *checked {
            (palette.accent, Stroke::NONE)
        } else {
            (
                palette.bg_input,
                Stroke::new(
                    1.2_f32,
                    if hovered {
                        palette.accent
                    } else {
                        palette.border_strong
                    },
                ),
            )
        };
        ui.painter().rect_filled(box_rect, 4.0, fill);
        if stroke != Stroke::NONE {
            ui.painter()
                .rect_stroke(box_rect, 4.0, stroke, egui::StrokeKind::Inside);
        }
        if *checked {
            let p1 = egui::pos2(box_rect.left() + 4.0, box_rect.center().y + 0.5);
            let p2 = egui::pos2(box_rect.left() + 7.5, box_rect.bottom() - 4.5);
            let p3 = egui::pos2(box_rect.right() - 3.8, box_rect.top() + 4.5);
            let check_stroke = Stroke::new(2.0_f32, Color32::from_rgb(0x06, 0x12, 0x06));
            ui.painter().line_segment([p1, p2], check_stroke);
            ui.painter().line_segment([p2, p3], check_stroke);
        }
        resp
    })
    .inner
}

fn draw_nav_icon(painter: &egui::Painter, rect: egui::Rect, page: SettingsPage, color: Color32) {
    let stroke = Stroke::new(1.5_f32, color);
    match page {
        SettingsPage::General => {
            // Two crisp horizontal slider bars with knobs
            let y1 = rect.top() + rect.height() * 0.30;
            let y2 = rect.top() + rect.height() * 0.70;
            painter.line_segment(
                [
                    egui::pos2(rect.left() + 1.0, y1),
                    egui::pos2(rect.right() - 1.0, y1),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::pos2(rect.left() + 1.0, y2),
                    egui::pos2(rect.right() - 1.0, y2),
                ],
                stroke,
            );
            painter.circle_filled(
                egui::pos2(rect.left() + rect.width() * 0.34, y1),
                2.5,
                color,
            );
            painter.circle_filled(
                egui::pos2(rect.left() + rect.width() * 0.68, y2),
                2.5,
                color,
            );
        }
        SettingsPage::Games => {
            // 2x2 rounded grid tiles
            let gap = 2.5;
            let cell = (rect.width() - gap) * 0.5;
            for r in 0..2 {
                for c in 0..2 {
                    let min = egui::pos2(
                        rect.left() + c as f32 * (cell + gap),
                        rect.top() + r as f32 * (cell + gap),
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_size(min, Vec2::splat(cell)),
                        1.8,
                        color,
                    );
                }
            }
        }
        SettingsPage::Libraries => {
            // Clean folder outline
            let body = egui::Rect::from_min_max(
                egui::pos2(rect.left() + 1.0, rect.top() + 3.5),
                egui::pos2(rect.right() - 1.0, rect.bottom() - 1.5),
            );
            painter.rect_stroke(body, 2.0, stroke, egui::StrokeKind::Inside);
            let tab = egui::Rect::from_min_max(
                egui::pos2(rect.left() + 1.0, rect.top() + 1.5),
                egui::pos2(rect.left() + rect.width() * 0.48, rect.top() + 4.5),
            );
            painter.rect_filled(tab, 1.0, color);
        }
        SettingsPage::Diagnostics => {
            // Activity / pulse waveform
            let cy = rect.center().y;
            let pts = [
                egui::pos2(rect.left() + 0.5, cy),
                egui::pos2(rect.left() + rect.width() * 0.28, cy),
                egui::pos2(rect.left() + rect.width() * 0.44, rect.top() + 2.0),
                egui::pos2(rect.left() + rect.width() * 0.62, rect.bottom() - 2.0),
                egui::pos2(rect.left() + rect.width() * 0.76, cy),
                egui::pos2(rect.right() - 0.5, cy),
            ];
            for seg in pts.windows(2) {
                painter.line_segment([seg[0], seg[1]], stroke);
            }
        }
    }
}

impl EguiWindowContent for SettingsWindowContent {
    fn ui(&mut self, root: &mut egui::Ui, palette: &AppPalette, hwnd: isize) -> WindowControl {
        let context = root.ctx().clone();
        let ctx = &context;
        self.drain_backend_updates();

        egui::Panel::left("settings_sidebar")
            .resizable(false)
            .exact_size(218.0)
            .frame(
                Frame::new()
                    .fill(palette.bg_sidebar)
                    .stroke(Stroke::new(1.0_f32, palette.border))
                    .inner_margin(Margin::same(14)),
            )
            .show(root, |ui| {
                self.render_sidebar(ui, palette);
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg_window)
                    .inner_margin(Margin::symmetric(24, 18)),
            )
            .show(root, |ui| {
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
        // Cancels a running scan.
        self.scan_view = None;
        (self.on_action)(SettingsUiAction::WindowClosed);
    }
}
