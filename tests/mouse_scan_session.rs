//! The issue link, and running a scan while the worker is paused, against the fake device.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::scan_fixtures::{target, wire_target};
use common::scripted_hid::ScriptedHid;
use razerautopollingrate::app::controller::WorkerCommand;
use razerautopollingrate::app::scan_session::{PostWorker, ScanRunner};
use razerautopollingrate::hardware::scan::issue::{issue_link, MAX_ISSUE_URL};
use razerautopollingrate::hardware::scan::report::ScanReport;
use razerautopollingrate::hardware::scan::{
    ProbeOutcome, ProbeResult, Protocol, ScanEvent, ScanRequest, ScanTarget,
};
use razerautopollingrate::platform::dialogs::is_allowed_external_url;

fn request(target: ScanTarget, model: &str) -> ScanRequest {
    ScanRequest {
        target,
        model_name: model.to_string(),
        app_version: "1.2.3".to_string(),
        windows_build: "26100".to_string(),
        already_supported: false,
        current_app_error: None,
    }
}

// ---------------------------------------------------------------------------------------------
// Issue link
// ---------------------------------------------------------------------------------------------

fn small_report(model: &str) -> ScanReport {
    let request = request(target(0x1038, 0x1234, "S1234567", Vec::new()), model);
    ScanReport::with_private_names(&request, &[], &[])
}

/// The link's fields, decoded.
fn fields(url: &str) -> Vec<(String, String)> {
    let decode = |text: &str| {
        let (mut bytes, mut rest) = (Vec::new(), text.as_bytes());
        while let Some((&byte, after)) = rest.split_first() {
            if byte == b'%' {
                let digits = std::str::from_utf8(&after[..2]).unwrap();
                bytes.push(u8::from_str_radix(digits, 16).unwrap());
                rest = &after[2..];
            } else {
                assert!(byte.is_ascii_alphanumeric() || b"-._~:,/+".contains(&byte));
                bytes.push(if byte == b'+' { b' ' } else { byte });
                rest = after;
            }
        }
        String::from_utf8(bytes).unwrap()
    };
    let query = url.split_once('?').unwrap().1;
    let pairs = query.split('&').map(|pair| pair.split_once('=').unwrap());
    pairs.map(|(k, v)| (k.to_string(), decode(v))).collect()
}

#[test]
fn issue_link_prefills_the_form_and_survives_special_characters() {
    let model = "A&B #1 +50% 🖱";
    let report = small_report(model);
    let link = issue_link(&report);
    assert!(is_allowed_external_url(&link.url));
    assert!(link.url.len() <= MAX_ISSUE_URL);
    assert!(link.report_included);
    let expected = vec![
        ("template".to_string(), "device-support.yml".to_string()),
        (
            "title".to_string(),
            format!("Device support: {model} (1038:1234)"),
        ),
        ("model".to_string(), model.to_string()),
        ("summary".to_string(), report.summary()),
        ("report".to_string(), report.to_json()),
    ];
    assert_eq!(fields(&link.url), expected);
}

/// As long as the report of a real wireless Pulsar: ten interfaces and three replies.
#[test]
fn an_ordinary_report_fits_in_the_link() {
    let mut t = wire_target(0x3710, 0x5406);
    t.collections = vec![t.collections[1].clone(); 10];
    let replies = vec![vec![0x5A; 17], vec![0xA5; 17], vec![0x06; 8]];
    let probe = ProbeResult {
        protocol: Protocol::PulsarNordic,
        interface: Some(1),
        collection: Some(5),
        outcome: ProbeOutcome::Rate { hz: 500 },
        replies,
        tested_on_hardware: true,
        app_has_code: true,
        hidpp: None,
    };
    let request = request(t, "Pulsar X2 CrazyLight");
    let probes = [probe.clone(), probe];
    let link = issue_link(&ScanReport::with_private_names(&request, &probes, &[]));
    println!("{} characters", link.url.len());
    assert!(link.report_included);
}

#[test]
fn issue_link_leaves_out_what_does_not_fit() {
    let mut big = wire_target(0x1038, 0x1234);
    big.collections = vec![big.collections[1].clone(); 200];
    for model in ["Mouse".to_string(), "🖱".repeat(500)] {
        let request = request(big.clone(), &model);
        let link = issue_link(&ScanReport::with_private_names(&request, &[], &[]));
        assert!(!link.report_included);
        assert!(link.url.len() <= MAX_ISSUE_URL, "{}", link.url.len());
        assert!(fields(&link.url).iter().any(|(key, _)| key == "title"));
    }
}

#[test]
fn issue_form_declares_the_fields_the_link_uses() {
    let form = include_str!("../.github/ISSUE_TEMPLATE/device-support.yml");
    for id in ["model", "summary", "report"] {
        // By line, because a Windows checkout can end lines with CRLF.
        let line = format!("    id: {id}");
        assert!(form.lines().any(|l| l == line), "{id}");
    }
    assert!(form.contains(r#"labels: ["device-support"]"#));
}

// ---------------------------------------------------------------------------------------------
// Pausing the worker
// ---------------------------------------------------------------------------------------------

/// A stand-in worker that counts the ends of scans, and confirms their start if `confirms`.
fn worker(confirms: bool) -> (PostWorker, Arc<AtomicUsize>) {
    let ended = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&ended);
    // Keeps unconfirmed senders alive, like a worker that is busy.
    let waiting = std::sync::Mutex::new(Vec::new());
    let post = move |command| match command {
        WorkerCommand::ScanStarted { ready, .. } if confirms => ready.send(()).unwrap(),
        WorkerCommand::ScanStarted { ready, .. } => waiting.lock().unwrap().push(ready),
        WorkerCommand::ScanEnded => {
            count.fetch_add(1, Ordering::SeqCst);
        }
        other => panic!("unexpected {other:?}"),
    };
    (Arc::new(post), ended)
}

fn leak(hid: ScriptedHid) -> &'static ScriptedHid {
    Box::leak(Box::new(hid))
}

fn last_event(runner: &mut ScanRunner) -> ScanEvent {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(last) = runner
            .poll()
            .into_iter()
            .find(|e| matches!(e, ScanEvent::Finished(_) | ScanEvent::Failed(_)))
        {
            return last;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the scan did not end");
}

#[test]
fn the_pause_ends_once_however_the_scan_ends() {
    let t = wire_target(0x1038, 0x1234);
    for unplugged in [false, true] {
        let hid = leak(ScriptedHid::new(vec![t.clone()]));
        if unplugged {
            hid.fail_with(1167);
        }
        let (post, ended) = worker(true);
        let mut runner = ScanRunner::start(hid, request(t.clone(), "Mouse"), post);
        let last = last_event(&mut runner);
        assert_eq!(matches!(last, ScanEvent::Failed(_)), unplugged, "{last:?}");
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn nothing_is_touched_if_the_worker_never_confirms() {
    let t = wire_target(0x1532, 0x00C1);
    let hid = leak(ScriptedHid::new(vec![t.clone()]));
    let (post, ended) = worker(false);
    let timeout = Duration::from_millis(100);
    let mut runner = ScanRunner::start_with_timeout(hid, request(t, "Mouse"), post, timeout);
    let ScanEvent::Failed(message) = last_event(&mut runner) else {
        panic!("expected Failed");
    };
    assert!(message.contains("still busy"));
    assert_eq!(ended.load(Ordering::SeqCst), 1);
    assert!(hid.opened().is_empty() && hid.sent().is_empty());
}

#[test]
fn cancelling_and_dropping_stop_a_scan_quickly() {
    // A Pulsar that never answers would keep the scan busy for seconds.
    let t = wire_target(0x3710, 0x9999);
    let start = |post| {
        let hid = leak(ScriptedHid::new(vec![t.clone()]));
        ScanRunner::start(hid, request(t.clone(), "Mouse"), post)
    };
    let (post, ended) = worker(true);
    let mut runner = start(post);
    let started = Instant::now();
    runner.cancel();
    assert!(matches!(last_event(&mut runner), ScanEvent::Failed(_)));
    assert_eq!(ended.load(Ordering::SeqCst), 1);

    let (post, ended) = worker(true);
    drop(start(post));
    while ended.load(Ordering::SeqCst) == 0 {
        assert!(started.elapsed() < Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(5));
    }
}
