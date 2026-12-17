use crate::process::matching::SelectionSource;
use crate::updater::version::{
    is_game_active, is_newer_rolling_version, should_check_for_updates, ReleaseInfo,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    NotDue,
    Current,
    Available(ReleaseInfo),
}

pub struct UpdateCoordinator {
    current_version: String,
    pending_release: Option<ReleaseInfo>,
    notified_version: Option<String>,
    last_checked_at_ms: i64,
}

impl UpdateCoordinator {
    pub fn new(
        current_version: impl Into<String>,
        initial_pending_release: Option<ReleaseInfo>,
        last_checked_at_ms: i64,
    ) -> Self {
        let current = current_version.into();
        let pending_release = initial_pending_release
            .filter(|rel| is_newer_rolling_version(&rel.tag_name, &current))
            .map(|rel| rel.compact());

        Self {
            current_version: current,
            pending_release,
            notified_version: None,
            last_checked_at_ms,
        }
    }

    pub fn current_version(&self) -> &str {
        &self.current_version
    }

    pub fn pending_release(&self) -> Option<&ReleaseInfo> {
        self.pending_release.as_ref()
    }

    pub fn last_checked_at_ms(&self) -> i64 {
        self.last_checked_at_ms
    }

    #[allow(clippy::too_many_arguments)]
    pub fn check<FFetch, FPersistLast, FPersistPending, FNotify>(
        &mut self,
        now_ms: i64,
        manual: bool,
        notify: bool,
        runtime_source: SelectionSource,
        fetch_latest: FFetch,
        mut persist_last_checked: FPersistLast,
        mut persist_pending: FPersistPending,
        mut on_notify: FNotify,
    ) -> Result<UpdateCheckOutcome, String>
    where
        FFetch: FnOnce() -> Result<ReleaseInfo, String>,
        FPersistLast: FnMut(i64),
        FPersistPending: FnMut(Option<&ReleaseInfo>),
        FNotify: FnMut(&ReleaseInfo) -> bool,
    {
        if !manual && !should_check_for_updates(Some(self.last_checked_at_ms), now_ms) {
            return Ok(UpdateCheckOutcome::NotDue);
        }

        // Stamp last_checked_at BEFORE fetching so a failed automatic check waits 24 hours.
        self.last_checked_at_ms = now_ms;
        persist_last_checked(now_ms);

        let latest = fetch_latest()?;
        if is_newer_rolling_version(&latest.tag_name, &self.current_version) {
            let compact = latest.compact();
            self.pending_release = Some(compact.clone());
            persist_pending(Some(&compact));
            if notify && !is_game_active(runtime_source) {
                self.try_notify_inner(runtime_source, false, &mut on_notify);
            }
            Ok(UpdateCheckOutcome::Available(compact))
        } else {
            self.pending_release = None;
            persist_pending(None);
            Ok(UpdateCheckOutcome::Current)
        }
    }

    pub fn notify_pending<FNotify>(
        &mut self,
        runtime_source: SelectionSource,
        force: bool,
        mut on_notify: FNotify,
    ) -> bool
    where
        FNotify: FnMut(&ReleaseInfo) -> bool,
    {
        self.try_notify_inner(runtime_source, force, &mut on_notify)
    }

    /// Called whenever runtime game activity changes so deferred notifications pop up
    /// as soon as the user exits a game.
    pub fn runtime_changed<FNotify>(
        &mut self,
        runtime_source: SelectionSource,
        mut on_notify: FNotify,
    ) -> bool
    where
        FNotify: FnMut(&ReleaseInfo) -> bool,
    {
        self.try_notify_inner(runtime_source, false, &mut on_notify)
    }

    fn try_notify_inner<FNotify>(
        &mut self,
        runtime_source: SelectionSource,
        force: bool,
        on_notify: &mut FNotify,
    ) -> bool
    where
        FNotify: FnMut(&ReleaseInfo) -> bool,
    {
        let Some(release) = self.pending_release.clone() else {
            return false;
        };
        if !force && is_game_active(runtime_source) {
            return false;
        }
        if !force && self.notified_version.as_deref() == Some(release.tag_name.as_str()) {
            return false;
        }
        let handled = on_notify(&release);
        if handled {
            self.notified_version = Some(release.tag_name);
        }
        handled
    }
}
