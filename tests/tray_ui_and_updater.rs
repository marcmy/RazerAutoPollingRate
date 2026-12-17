use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;

use tempfile::TempDir;

use razerautopollingrate::platform::autostart::{
    format_run_command, run_value_name_for_exe, startup_approved_bytes,
    STARTUP_APPROVED_DISABLED_BYTES, STARTUP_APPROVED_ENABLED_BYTES,
};
use razerautopollingrate::platform::dialogs::is_allowed_external_url;
use razerautopollingrate::process::matching::SelectionSource;
use razerautopollingrate::tray::icons::{
    detect_pixel_format, get_polling_rate_from_icon_path, polling_rate_color_hex,
    render_polling_battery_bitmap, template_for_rate, tint_bitmap, PixelFormat,
};
use razerautopollingrate::tray::shell_tray::{
    compose_tray_tooltip, encode_tray_tooltip_utf16, TRAY_MAX_TOOLTIP_UTF16,
};
use razerautopollingrate::ui::rasterizer::SoftwareRenderer;
use razerautopollingrate::updater::client::{download_file, fetch_json, verify_file_digest};
use razerautopollingrate::updater::coordinator::{UpdateCheckOutcome, UpdateCoordinator};
use razerautopollingrate::updater::installer::{
    apply_staged_swap, detect_install_kind_with_exists, rollback_swap, stage_update_package,
    validate_staged_app_package, InstallKind,
};
use razerautopollingrate::updater::release_notes::{
    build_rolling_release_notes, extract_unreleased_items, CommitInfo, RollingReleaseNotesInput,
};
use razerautopollingrate::updater::version::{
    build_recent_changelog_entries, get_display_version, is_game_active, is_newer_rolling_version,
    release_notes_to_plain_text, select_full_package_asset, select_setup_asset,
    should_check_for_updates, should_show_installed_changelog, to_internal_version,
    PendingChangelog, ReleaseAsset, ReleaseInfo,
};

// ============================================================================
// trayIcons.test.js (9 tests) + Tray tooltip UTF-16 safety
// ============================================================================

#[test]
fn tray_polling_battery_bitmap_boundaries_fill_and_stripes() {
    for rate in [125, 250, 500, 1000, 2000, 4000, 8000] {
        for pct in [0, 9, 20, 95, 100] {
            for scale in [1, 2] {
                let bm =
                    render_polling_battery_bitmap(rate, Some(pct), false, scale, PixelFormat::Rgba)
                        .unwrap();
                let side = (16 * scale) as usize;
                assert_eq!(bm.pixels.len(), side * side * 4);

                let row_has_alpha = |y: usize| -> bool {
                    bm.pixels[y * side * 4..(y + 1) * side * 4]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|px| px[3] > 0)
                };
                // Rate glyph rows 0..9*scale have pixels
                assert!((0..9 * scale as usize).any(row_has_alpha));
                // Spacer rows 9*scale..11*scale are strictly transparent
                assert!((9 * scale as usize..11 * scale as usize).all(|y| !row_has_alpha(y)));
                // Battery rows 11*scale..end have pixels
                assert!((11 * scale as usize..side).any(row_has_alpha));
            }
        }
    }

    assert!(render_polling_battery_bitmap(1000, Some(101), false, 1, PixelFormat::Rgba).is_err());
    assert!(render_polling_battery_bitmap(1000, None, false, 1, PixelFormat::Rgba).is_err());

    let green_pixels = |pct: Option<u8>, charging: bool| -> usize {
        let bm = render_polling_battery_bitmap(1000, pct, charging, 1, PixelFormat::Rgba).unwrap();
        bm.pixels[11 * 16 * 4..]
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] == 0 && px[1] == 255 && px[2] == 0 && px[3] == 255)
            .count()
    };
    assert_eq!(green_pixels(Some(0), true), 0);
    assert!(green_pixels(Some(20), true) < green_pixels(Some(75), false));
    assert!(green_pixels(Some(75), false) < green_pixels(Some(100), false));
    let stripes = green_pixels(None, true);
    assert!(stripes > 0 && stripes < green_pixels(Some(100), true));
}

#[test]
fn tray_colors_templates_tint_and_utf16_tooltip_truncation() {
    assert_eq!(polling_rate_color_hex(125), Some("#8B00FF"));
    assert_eq!(polling_rate_color_hex(250), Some("#4600FF"));
    assert_eq!(polling_rate_color_hex(500), Some("#0000FF"));
    assert_eq!(polling_rate_color_hex(1000), Some("#00FF00"));
    assert_eq!(polling_rate_color_hex(2000), Some("#FFFF00"));
    assert_eq!(polling_rate_color_hex(4000), Some("#FF7F00"));
    assert_eq!(polling_rate_color_hex(8000), Some("#FF0000"));

    assert_eq!(template_for_rate(8000).as_deref(), Some("8000a.png"));
    assert_eq!(template_for_rate(250).as_deref(), Some("250.png"));

    assert_eq!(get_polling_rate_from_icon_path("125.png"), Some(125));
    assert_eq!(get_polling_rate_from_icon_path("125a.png"), Some(125));
    assert_eq!(get_polling_rate_from_icon_path("8000a.png"), Some(8000));
    assert_eq!(get_polling_rate_from_icon_path("loading.png"), None);

    assert_eq!(
        detect_pixel_format(&[255, 0, 0, 255]),
        Some(PixelFormat::Rgba)
    );
    assert_eq!(
        detect_pixel_format(&[0, 0, 255, 255]),
        Some(PixelFormat::Bgra)
    );

    // Premultiplied RGBA tint
    assert_eq!(
        tint_bitmap(
            &[255, 0, 0, 255, 64, 0, 0, 128, 0, 0, 0, 0],
            (255, 127, 0),
            PixelFormat::Rgba
        ),
        vec![255, 127, 0, 255, 128, 64, 0, 128, 0, 0, 0, 0]
    );
    // Premultiplied BGRA tint
    assert_eq!(
        tint_bitmap(
            &[0, 0, 255, 255, 0, 0, 64, 128],
            (139, 0, 255),
            PixelFormat::Bgra
        ),
        vec![255, 0, 139, 255, 128, 0, 70, 128]
    );

    // Tray tooltip composition & safe UTF-16 truncation (with emoji surrogate pairs)
    let tip = compose_tray_tooltip("Line 1", Some("Wireless · 80% battery"), true);
    assert_eq!(tip.lines().count(), 3);
    let long = "⚡".repeat(200);
    let utf16 = encode_tray_tooltip_utf16(&long);
    assert!(utf16.len() <= TRAY_MAX_TOOLTIP_UTF16 + 1);
    assert_eq!(*utf16.last().unwrap(), 0);
    // Must decode back to valid UTF-8 with no broken surrogates!
    assert!(String::from_utf16(&utf16[..utf16.len() - 1]).is_ok());
}

// ============================================================================
// Native UI Software Rasterizer & Platform tests
// ============================================================================

#[test]
fn software_rasterizer_renders_clipped_egui_ui_into_bgra_framebuffer() {
    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(200.0, 100.0),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |root| {
        egui::CentralPanel::default().show(root, |ui| {
            let rect = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(40.0, 20.0));
            ui.painter()
                .rect_filled(rect, 0.0, egui::Color32::from_rgb(0x44, 0xD6, 0x2C));
            ui.add_space(35.0);
            ui.colored_label(egui::Color32::RED, "Hello Native Rust");
        });
    });

    let mut renderer = SoftwareRenderer::new();
    renderer.apply_textures_delta(&mut output.textures_delta);
    let prims = ctx.tessellate(output.shapes, 1.0);
    let mut fb = vec![0u8; 200 * 100 * 4];
    renderer.paint(200, 100, 1.0, [10, 10, 10, 255], &prims, &mut fb);
    renderer.free_textures(&mut output.textures_delta);

    // Check pixel (20, 20) inside green rect: BGRA = [0x2C, 0xD6, 0x44, 0xFF]
    let off = (20 * 200 + 20) * 4;
    assert_eq!(&fb[off..off + 4], &[0x2C, 0xD6, 0x44, 0xFF]);
    assert!(
        fb.as_chunks::<4>().0.iter().any(|p| p[2] > 150
            && p[2] > p[1].saturating_add(80)
            && p[2] > p[0].saturating_add(80)),
        "glyph texture did not render"
    );
    assert!(output.textures_delta.is_empty());
}

#[test]
fn autostart_registry_helpers_and_url_allowlist() {
    assert_eq!(
        run_value_name_for_exe(Path::new(r"C:\Apps\razerautopollingrate.exe")),
        "razerautopollingrate"
    );
    assert_eq!(
        format_run_command(Path::new(r"C:\Apps\razerautopollingrate.exe")),
        "\"C:\\Apps\\razerautopollingrate.exe\""
    );
    assert_eq!(startup_approved_bytes(true), STARTUP_APPROVED_ENABLED_BYTES);
    assert_eq!(
        startup_approved_bytes(false),
        STARTUP_APPROVED_DISABLED_BYTES
    );

    assert!(is_allowed_external_url(
        "https://github.com/marcmy/RazerAutoPollingRate/blob/main/CHANGELOG.md"
    ));
    assert!(!is_allowed_external_url("https://evil.example.com/phish"));
}

// ============================================================================
// appUpdates.test.js (9 tests) + rollingBuildVersion.test.js (2 tests)
// ============================================================================

#[test]
fn updater_version_comparison_cadence_assets_and_notes_sanitization() {
    assert_eq!(
        get_display_version(Some("20260914.0818"), "1.3.6"),
        "20260914.0818"
    );
    assert_eq!(get_display_version(None, "1.3.6"), "1.3.6");

    assert!(is_newer_rolling_version("20260914.0818", "1.3.6"));
    assert!(is_newer_rolling_version("20260914.0819", "20260914.0818"));
    assert!(!is_newer_rolling_version("20260914.0818", "20260914.0818"));
    assert!(!is_newer_rolling_version("20260913.2359", "20260914.0001"));

    assert_eq!(
        to_internal_version("20260914.0818").unwrap(),
        "2026.914.818"
    );
    assert_eq!(
        to_internal_version("20261231.2359").unwrap(),
        "2026.1231.2359"
    );
    assert!(to_internal_version("1.3.6").is_err());
    assert!(to_internal_version("20260914.2460").is_err());

    let now = 1_789_387_200_000i64;
    assert!(should_check_for_updates(None, now));
    assert!(!should_check_for_updates(Some(now - 23 * 3600 * 1000), now));
    assert!(should_check_for_updates(Some(now - 24 * 3600 * 1000), now));

    assert!(!is_game_active(SelectionSource::Inactive));
    assert!(!is_game_active(SelectionSource::Disabled));
    assert!(is_game_active(SelectionSource::Library));
    assert!(is_game_active(SelectionSource::Configured));

    let rel = ReleaseInfo {
        tag_name: "20260916.0017".into(),
        html_url: None,
        body: None,
        assets: vec![
            ReleaseAsset {
                name: "RazerAutoPollingRate-20260916.0017.Setup.exe".into(),
                browser_download_url: "setup".into(),
                digest: None,
                size: None,
            },
            ReleaseAsset {
                name: "RazerAutoPollingRate-20260916.0017-win64-portable.zip".into(),
                browser_download_url: "portable".into(),
                digest: None,
                size: None,
            },
        ],
    };
    assert_eq!(
        select_setup_asset(&rel).unwrap().browser_download_url,
        "setup"
    );
    assert_eq!(
        select_full_package_asset(&rel)
            .unwrap()
            .browser_download_url,
        "portable"
    );

    // Legacy nupkg fallback still works
    let legacy_rel = ReleaseInfo {
        tag_name: "20260916.0017".into(),
        html_url: None,
        body: None,
        assets: vec![ReleaseAsset {
            name: "razerautopollingrate-2026.916.17-full.nupkg".into(),
            browser_download_url: "nupkg".into(),
            digest: None,
            size: None,
        }],
    };
    assert_eq!(
        select_full_package_asset(&legacy_rel)
            .unwrap()
            .browser_download_url,
        "nupkg"
    );

    // Release notes strip Scoop sections and Full Changelog
    let notes = release_notes_to_plain_text(
        "## Highlights\n- **Faster** device detection\n\n## Scoop\n- Manifest refreshed\n- scoop update example\n\n## Fixes\n- Fixed `startup` handling\n\n**Full Changelog**: https://github.com/marcmy/RazerAutoPollingRate/compare/old...new",
    );
    assert!(!notes.to_ascii_lowercase().contains("scoop"));
    assert!(!notes.contains("Manifest refreshed"));
    assert!(!notes.contains("Full Changelog"));
    assert!(notes.contains("Highlights"));
    assert!(notes.contains("Faster device detection"));
    assert!(notes.contains("Fixed startup handling"));

    // Post-update changelog matching & 5-entry cap
    let pending = PendingChangelog {
        tag_name: "20260916.0259".into(),
        body: "## Fixed\n\n- Fixed the updater.".into(),
    };
    assert!(should_show_installed_changelog(
        Some(&pending),
        "20260916.0259"
    ));
    assert!(!should_show_installed_changelog(
        Some(&pending),
        "20260916.0258"
    ));
    assert!(!should_show_installed_changelog(None, "20260916.0259"));

    let recent: Vec<ReleaseInfo> = [
        ("20260916.0259", "stale"),
        ("20260916.0220", "Second"),
        ("20260916.0054", "Third"),
        ("20260916.0045", "Fourth"),
        ("20260916.0017", "Fifth"),
        ("20260916.0006", "Sixth"),
    ]
    .into_iter()
    .map(|(t, b)| ReleaseInfo {
        tag_name: t.into(),
        html_url: None,
        body: Some(b.into()),
        assets: vec![],
    })
    .collect();
    let entries = build_recent_changelog_entries(&recent, Some(&pending), 5);
    assert_eq!(entries.len(), 5);
    assert_eq!(entries[0].version, "20260916.0259");
    assert_eq!(entries[0].notes, "Fixed\n\n- Fixed the updater.");
    assert_eq!(entries[4].version, "20260916.0017");
}

// ============================================================================
// githubReleaseClient.test.js (2 tests with live loopback HTTP server)
// ============================================================================

#[test]
fn github_release_client_reads_json_follows_redirects_and_verifies_sha256() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server_thread = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            if req.starts_with("GET /release ") {
                let body = r#"{"tag_name":"20260914.0900","assets":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            } else if req.starts_with("GET /asset ") {
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr}/download\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let payload = b"installer-bytes";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(payload);
            }
        }
    });

    let base = format!("http://{addr}");
    let rel: ReleaseInfo = fetch_json(&format!("{base}/release")).unwrap();
    assert_eq!(rel.tag_name, "20260914.0900");

    let dir = TempDir::new().unwrap();
    let dest = dir.path().join("setup.exe");
    let mut progress = Vec::new();
    download_file(&format!("{base}/asset"), &dest, Some(15), |p| {
        progress.push(p)
    })
    .unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"installer-bytes");
    assert_eq!(progress.first().unwrap().downloaded_bytes, 0);
    assert_eq!(progress.last().unwrap().downloaded_bytes, 15);
    assert_eq!(progress.last().unwrap().fraction, Some(1.0));

    assert!(verify_file_digest(
        &dest,
        "sha256:204676736cea68d6411da9d3aa3fab0a5e70b023ba30cd560cfa9c8e7250f4df"
    ));
    assert!(!verify_file_digest(
        &dest,
        &format!("sha256:{}", "0".repeat(64))
    ));

    let _ = server_thread.join();
}

// ============================================================================
// updateCoordinator.test.js (6 tests)
// ============================================================================

#[test]
fn update_coordinator_cadence_manual_bypass_game_deferral_and_failed_check_accounting() {
    let mut coord = UpdateCoordinator::new("20260914.0818", None, 0);
    let mut notifications = Vec::new();
    let mut persisted_last = 0i64;

    // 1. Discover during game -> defers notification until idle!
    let now = 1_789_376_460_000i64;
    let out = coord
        .check(
            now,
            false,
            true,
            SelectionSource::Library,
            || {
                Ok(ReleaseInfo {
                    tag_name: "20260914.0900".into(),
                    html_url: None,
                    body: None,
                    assets: vec![],
                })
            },
            |ts| persisted_last = ts,
            |_| {},
            |rel| {
                notifications.push(rel.tag_name.clone());
                true
            },
        )
        .unwrap();
    assert!(matches!(out, UpdateCheckOutcome::Available(_)));
    assert!(notifications.is_empty());
    assert_eq!(persisted_last, now);

    coord.runtime_changed(SelectionSource::Inactive, |rel| {
        notifications.push(rel.tag_name.clone());
        true
    });
    assert_eq!(notifications, vec!["20260914.0900"]);

    // 2. Respects 24h cadence unless manual
    let out2 = coord
        .check(
            now + 3600 * 1000,
            false,
            true,
            SelectionSource::Inactive,
            || panic!("must not fetch"),
            |_| {},
            |_| {},
            |_| true,
        )
        .unwrap();
    assert_eq!(out2, UpdateCheckOutcome::NotDue);

    // 3. Failed automatic check still counts as daily attempt
    let mut c2 = UpdateCoordinator::new("20260914.0818", None, 0);
    assert!(c2
        .check(
            now,
            false,
            true,
            SelectionSource::Inactive,
            || Err("offline".into()),
            |_| {},
            |_| {},
            |_| true,
        )
        .is_err());
    assert_eq!(
        c2.check(
            now + 1000,
            false,
            true,
            SelectionSource::Inactive,
            || panic!("must not retry immediately"),
            |_| {},
            |_| {},
            |_| true,
        )
        .unwrap(),
        UpdateCheckOutcome::NotDue
    );
}

// ============================================================================
// updateInstaller.test.js (install kind, pure-Rust ZIP staging, swap & rollback)
// ============================================================================

#[test]
fn install_kind_detection_zip_staging_validation_and_atomic_swap_rollback() {
    assert_eq!(
        detect_install_kind_with_exists(
            Path::new(
                r"C:\Users\u\AppData\Local\Programs\RazerAutoPollingRate\razerautopollingrate.exe"
            ),
            |p| p.ends_with("unins000.exe")
        ),
        InstallKind::InnoSetup
    );
    assert_eq!(
        detect_install_kind_with_exists(
            Path::new(
                r"C:\Users\u\AppData\Local\razerautopollingrate\app-2026.916.17\razerautopollingrate.exe"
            ),
            |p| p.ends_with("Update.exe")
        ),
        InstallKind::LegacySquirrel
    );
    assert_eq!(
        detect_install_kind_with_exists(
            Path::new(
                r"C:\Users\u\scoop\apps\razerautopollingrate\current\razerautopollingrate.exe"
            ),
            |_| false
        ),
        InstallKind::PortableOrScoop
    );

    // Create a real portable ZIP with spaces in path and verify pure-Rust staging + extraction log
    let dir = TempDir::new().unwrap();
    let pkg_dir = dir.path().join("update dir");
    fs::create_dir_all(&pkg_dir).unwrap();
    let zip_path = pkg_dir.join("update package.zip");
    {
        let file = File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("razerautopollingrate.exe", opts).unwrap();
        zw.write_all(b"MZ_NEW_BINARY").unwrap();
        zw.start_file("version.json", opts).unwrap();
        zw.write_all(br#"{"version":"2026.1216.1830","buildDisplayVersion":"20261216.1830"}"#)
            .unwrap();
        zw.finish().unwrap();
    }

    let staged = stage_update_package(
        &zip_path,
        &pkg_dir,
        "20261216.1830",
        "razerautopollingrate.exe",
        true,
    )
    .unwrap();
    assert!(validate_staged_app_package(
        &staged,
        "20261216.1830",
        "razerautopollingrate.exe",
        true
    )
    .is_ok());
    assert!(validate_staged_app_package(
        &staged,
        "20261216.1831",
        "razerautopollingrate.exe",
        true
    )
    .is_err());
    let log = fs::read_to_string(pkg_dir.join("updater-extraction.log")).unwrap();
    assert!(log.contains("Validated application payload"));

    // Atomic swap preserves unrelated files in install_dir, and rollback restores old binary!
    let install_dir = dir.path().join("install");
    fs::create_dir_all(&install_dir).unwrap();
    fs::write(
        install_dir.join("razerautopollingrate.exe"),
        b"MZ_OLD_BINARY",
    )
    .unwrap();
    fs::write(install_dir.join("scoop-manifest.json"), b"{}").unwrap();

    let mut swap_log = Vec::new();
    let backup = apply_staged_swap(9999, &staged, &install_dir, &mut swap_log).unwrap();
    assert_eq!(
        fs::read(install_dir.join("razerautopollingrate.exe")).unwrap(),
        b"MZ_NEW_BINARY"
    );
    assert!(install_dir.join("scoop-manifest.json").is_file()); // untouched!

    let staged_names: Vec<_> = fs::read_dir(&staged)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    rollback_swap(&staged_names, &install_dir, &backup);
    assert_eq!(
        fs::read(install_dir.join("razerautopollingrate.exe")).unwrap(),
        b"MZ_OLD_BINARY"
    );
    assert!(!backup.exists());
}

// ============================================================================
// rollingReleaseNotes.test.js (2 tests)
// ============================================================================

#[test]
fn rolling_release_notes_extracts_new_unreleased_and_falls_back_to_commits() {
    let previous =
        "# Changelog\n\n## Unreleased\n\n### Added\n\n- Existing released item.\n\n## v1.3.6\n";
    let current = "# Changelog\n\n## Unreleased\n\n### Added\n\n- Existing released item.\n- Added useful new feature.\n\n### Fixed\n\n- Fixed the updater handoff.\n\n## v1.3.6\n";

    assert_eq!(extract_unreleased_items(current).len(), 3);

    let notes = build_rolling_release_notes(&RollingReleaseNotesInput {
        current_version: "20260916.1200",
        current_sha: "abcdef1234567890",
        previous_tag: Some("20260916.1100"),
        repository: "marcmy/RazerAutoPollingRate",
        current_changelog: current,
        previous_changelog: previous,
        commits: &[],
    });
    assert!(notes.contains("Added useful new feature."));
    assert!(notes.contains("Fixed the updater handoff."));
    assert!(!notes.contains("Existing released item"));
    assert!(notes.contains("compare/20260916.1100...20260916.1200"));

    let fallback = build_rolling_release_notes(&RollingReleaseNotesInput {
        current_version: "20260916.1200",
        current_sha: "abcdef1234567890",
        previous_tag: Some("20260916.1100"),
        repository: "marcmy/RazerAutoPollingRate",
        current_changelog: "# Changelog\n\n## Unreleased\n",
        previous_changelog: "# Changelog\n\n## Unreleased\n",
        commits: &[
            CommitInfo {
                sha: "111".into(),
                subject: "feat: add useful new feature (#90)".into(),
            },
            CommitInfo {
                sha: "222".into(),
                subject: "ci: tweak release workflow".into(),
            },
            CommitInfo {
                sha: "333".into(),
                subject: "docs: update README".into(),
            },
        ],
    });
    assert!(fallback.contains("- Add useful new feature (#90)"));
    assert!(!fallback.contains("release workflow"));
    assert!(!fallback.contains("README"));
}

// ============================================================================
// settingsSaveRace.test.js (revision-numbered save race coordinator)
// ============================================================================

#[test]
fn settings_save_coordinator_ignores_stale_responses_and_gates_rescan() {
    use razerautopollingrate::app::state::{SaveCompleteAction, SettingsSaveCoordinator};
    use razerautopollingrate::platform::single_instance::{
        resolved_single_instance_mutex_name, SINGLE_INSTANCE_MUTEX_NAME,
    };

    // Uninitialized ignores edits
    let mut coord = SettingsSaveCoordinator::new(false);
    assert_eq!(coord.schedule_save(false), None);
    coord.mark_initialized();

    // First edit dispatches rev 1 immediately
    assert_eq!(coord.schedule_save(false), Some(1));
    assert!(coord.is_saving());

    // Mid-flight edits queue without dispatching concurrently
    assert_eq!(coord.schedule_save(false), None); // rev 2
    assert_eq!(coord.schedule_save(true), None); // rev 3 (wants rescan)
    assert_eq!(coord.revision(), 3);

    // Obsolete rev 1 completion (even failure!) is ignored and dispatches latest rev 3
    assert_eq!(
        coord.on_save_completed(1, false),
        SaveCompleteAction::DispatchNext(3)
    );
    assert!(coord.is_saving());

    // Rev 3 succeeds -> applies and triggers gated rescan
    assert_eq!(
        coord.on_save_completed(3, true),
        SaveCompleteAction::Applied {
            trigger_rescan: true
        }
    );
    assert!(!coord.is_saving());

    // Subsequent failure on latest rev cancels pending rescan
    assert_eq!(coord.schedule_save(true), Some(4));
    assert_eq!(
        coord.on_save_completed(4, false),
        SaveCompleteAction::Failed
    );
    assert!(!coord.is_saving());

    // Single-instance mutex stays exact for default production use, distinct for isolated override
    assert_eq!(
        resolved_single_instance_mutex_name(None),
        SINGLE_INSTANCE_MUTEX_NAME
    );
    assert_eq!(
        resolved_single_instance_mutex_name(Some("   ")),
        SINGLE_INSTANCE_MUTEX_NAME
    );
    let iso_a = resolved_single_instance_mutex_name(Some(r"C:\Temp\rapr-bench-a"));
    let iso_b = resolved_single_instance_mutex_name(Some(r"C:\Temp\rapr-bench-b"));
    assert_ne!(iso_a, SINGLE_INSTANCE_MUTEX_NAME);
    assert_ne!(iso_a, iso_b);
    assert_eq!(
        iso_a,
        resolved_single_instance_mutex_name(Some(r"c:\temp\RAPR-BENCH-A"))
    );
}

#[test]
fn scoop_install_kind_and_stable_startup_path() {
    use razerautopollingrate::platform::autostart::stable_autostart_path;
    let root = TempDir::new().unwrap();
    let version = root.path().join("20261216.1723");
    let current = root.path().join("current");
    fs::create_dir_all(&version).unwrap();
    fs::create_dir_all(&current).unwrap();
    let exe = version.join("razerautopollingrate.exe");
    let stable = current.join("razerautopollingrate.exe");
    fs::write(&exe, b"MZ").unwrap();
    fs::write(&stable, b"MZ").unwrap();
    for (install, manifest) in [
        ("install.json", "manifest.json"),
        ("scoop-install.json", "scoop-manifest.json"),
    ] {
        fs::write(version.join(install), "{}").unwrap();
        fs::write(version.join(manifest), "{}").unwrap();
        assert_eq!(
            detect_install_kind_with_exists(&exe, |p| p.exists()),
            InstallKind::Scoop
        );
        assert_eq!(stable_autostart_path(&exe, |p| p.exists()), stable);
        fs::remove_file(version.join(install)).unwrap();
        fs::remove_file(version.join(manifest)).unwrap();
    }
    assert_eq!(
        detect_install_kind_with_exists(&exe, |p| p.exists()),
        InstallKind::PortableOrScoop
    );
    assert_eq!(stable_autostart_path(&exe, |p| p.exists()), exe);
}
