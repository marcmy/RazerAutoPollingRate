//! Runs a mouse scan on its own thread, while the background worker leaves the mouse alone.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::app::controller::WorkerCommand;
use crate::hardware::scan::wire::CancelFlag;
use crate::hardware::scan::{run_scan, ScanEvent, ScanRequest};
use crate::hardware::win_hid::HidPlatform;

pub type PostWorker = Arc<dyn Fn(WorkerCommand) + Send + Sync>;

/// A check that is already running gets this long to finish.
const PAUSE_TIMEOUT: Duration = Duration::from_secs(10);
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Normal switching stays paused while this exists.
pub struct ScanPause {
    post: PostWorker,
}

impl ScanPause {
    /// Returns once the worker confirms that it has stopped using the mouse. The error is a
    /// message for the user.
    pub fn begin(post: PostWorker, cancel: &CancelFlag, timeout: Duration) -> Result<Self, String> {
        let (ready, confirmed) = channel();
        post(WorkerCommand::ScanStarted {
            ready,
            cancel: cancel.clone(),
        });
        // From here on every way out tells the worker to resume.
        let pause = Self { post };
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.is_cancelled() {
                return Err("The scan was cancelled.".to_string());
            }
            match confirmed.recv_timeout(CANCEL_POLL) {
                Ok(()) => return Ok(pause),
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                Err(_) => {
                    return Err(
                        "The app is still busy with your mouse. Please try again in a moment."
                            .to_string(),
                    )
                }
            }
        }
    }
}

impl Drop for ScanPause {
    fn drop(&mut self) {
        (self.post)(WorkerCommand::ScanEnded);
    }
}

/// A running or finished scan. Dropping it cancels the scan without waiting for it.
pub struct ScanRunner {
    cancel: CancelFlag,
    events: Receiver<ScanEvent>,
}

impl ScanRunner {
    pub fn start(hid: &'static dyn HidPlatform, request: ScanRequest, post: PostWorker) -> Self {
        Self::start_with_timeout(hid, request, post, PAUSE_TIMEOUT)
    }

    #[doc(hidden)]
    pub fn start_with_timeout(
        hid: &'static dyn HidPlatform,
        request: ScanRequest,
        post: PostWorker,
        timeout: Duration,
    ) -> Self {
        let cancel = CancelFlag::default();
        let (sender, events) = channel();
        let thread_cancel = cancel.clone();
        std::thread::spawn(move || {
            // The last event goes out after the pause ends, so that a new scan can't overlap.
            let mut last = None;
            match ScanPause::begin(post, &thread_cancel, timeout) {
                Ok(_pause) => run_scan(hid, request, &thread_cancel, &mut |event| match event {
                    ScanEvent::Finished(_) | ScanEvent::Failed(_) => last = Some(event),
                    progress => {
                        let _ = sender.send(progress);
                    }
                }),
                Err(message) => last = Some(ScanEvent::Failed(message)),
            }
            if let Some(last) = last {
                let _ = sender.send(last);
            }
        });
        Self { cancel, events }
    }

    /// What has happened since the last call.
    pub fn poll(&mut self) -> Vec<ScanEvent> {
        self.events.try_iter().collect()
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for ScanRunner {
    fn drop(&mut self) {
        self.cancel();
    }
}
