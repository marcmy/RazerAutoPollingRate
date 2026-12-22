//! The "Scan my mouse" screen, without a window and against the fake device.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::scan_fixtures::{mouse_path, wire_target};
use common::scripted_hid::ScriptedHid;
use razerautopollingrate::app::controller::WorkerCommand;
use razerautopollingrate::app::state::RuntimeStatus;
use razerautopollingrate::hardware::scan::ScanTarget;
use razerautopollingrate::ui::scan_view::{ScanServices, ScanView};
use razerautopollingrate::ui::theme::AppPalette;

const A: (u16, u16) = (0x1038, 0x1234);
const B: (u16, u16) = (0x1532, 0x00C1);

struct Setup {
    view: ScanView,
    last_moved: Arc<Mutex<Option<String>>>,
    hid: &'static ScriptedHid,
}

/// The screen with two mice connected and listed.
fn open(targets: Vec<ScanTarget>) -> Setup {
    let hid: &'static ScriptedHid = Box::leak(Box::new(ScriptedHid::new(targets)));
    let last_moved = Arc::new(Mutex::new(None));
    let mut view = ScanView::new(ScanServices {
        hid,
        post_worker: Arc::new(|command| {
            if let WorkerCommand::ScanStarted { ready, .. } = command {
                ready.send(()).unwrap();
            }
        }),
        last_moved: Arc::clone(&last_moved),
        app_version: "1.2.3".to_string(),
        windows_build: "26100".to_string(),
    });
    update_until(&mut view, |v| v.targets().is_some());
    Setup {
        view,
        last_moved,
        hid,
    }
}

fn two_mice() -> Setup {
    open(vec![wire_target(A.0, A.1), wire_target(B.0, B.1)])
}

fn update_until(view: &mut ScanView, done: impl Fn(&ScanView) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(view) {
        assert!(Instant::now() < deadline, "took too long");
        std::thread::sleep(Duration::from_millis(5));
        view.update();
    }
}

fn selected(view: &ScanView) -> Option<(u16, u16)> {
    view.selected().map(|t| (t.vendor_id, t.product_id))
}

fn draw(view: &mut ScanView, runtime: &RuntimeStatus) {
    let ctx = egui::Context::default();
    for _ in 0..2 {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            view.ui(ui, &AppPalette::for_mode(true), runtime);
        });
        output.textures_delta.clear();
    }
}

#[test]
fn a_mouse_and_a_model_name_are_needed() {
    let mut view = two_mice().view;
    assert!(!view.can_start());
    view.set_model_name("Example");
    assert!(!view.can_start());
    view.select(A.0, A.1);
    assert!(view.can_start());
    view.set_model_name("  ");
    assert!(!view.can_start());
}

#[test]
fn the_moving_mouse_is_selected_until_the_user_picks_one() {
    let mut setup = two_mice();
    // Raw Input spells the path differently.
    let moved = |ids: (u16, u16)| Some(mouse_path(ids.0, ids.1, 0, "7&1").to_uppercase());
    for ids in [A, B] {
        *setup.last_moved.lock().unwrap() = moved(ids);
        setup.view.update();
        assert_eq!(selected(&setup.view), Some(ids));
    }
    setup.view.select(A.0, A.1);
    setup.view.update();
    assert_eq!(selected(&setup.view), Some(A));
}

#[test]
fn a_duplicate_mouse_cannot_be_scanned() {
    let mut second = wire_target(A.0, A.1);
    for col in &mut second.collections {
        col.path = col.path.replace("7&1", "8&2");
    }
    let mut setup = open(vec![wire_target(A.0, A.1), second]);
    setup.view.set_model_name("Example");
    setup.view.select(A.0, A.1);
    assert!(setup.view.selected().unwrap().duplicate);
    assert!(!setup.view.can_start());
    setup.view.start(&RuntimeStatus::default());
    draw(&mut setup.view, &RuntimeStatus::default());
    assert!(setup.hid.sent().is_empty());
}

#[test]
fn every_step_draws_and_the_current_error_is_only_for_the_scanned_mouse() {
    let runtime = RuntimeStatus {
        detected_vendor_id: Some(A.0),
        detected_product_id: Some(A.1),
        error: Some("planted error".to_string()),
        ..Default::default()
    };
    for (ids, has_error) in [(A, true), (B, false)] {
        let mut view = two_mice().view;
        draw(&mut view, &runtime);
        view.set_model_name("Example");
        view.select(ids.0, ids.1);
        view.start(&runtime);
        draw(&mut view, &runtime);
        update_until(&mut view, |v| v.report().is_some());
        draw(&mut view, &runtime);
        let json = view.report().unwrap().to_json();
        assert_eq!(json.contains("planted error"), has_error);
        assert_eq!(json.contains("\"alreadySupported\": true"), ids == B);
    }
}

#[test]
fn an_unplugged_mouse_leads_back_to_the_list_with_a_message() {
    let mut setup = two_mice();
    setup.view.set_model_name("Example");
    setup.view.select(A.0, A.1);
    setup.hid.fail_with(1167);
    setup.view.start(&RuntimeStatus::default());
    update_until(&mut setup.view, |v| v.problem().is_some());
    assert!(setup.view.problem().unwrap().contains("try again"));
    draw(&mut setup.view, &RuntimeStatus::default());
}
