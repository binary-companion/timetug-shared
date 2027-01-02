//! What the engine records, when it writes and sends, and the telemetry part of its public API. Without
//! `EngineHost::telemetry` all of it does nothing.

use std::path::PathBuf;

use calendar_core::Timestamp;
use calendar_core::time::{add_seconds, seconds_between};
use telemetry_core::{Consent, ExportError, Key, Persisted, Preview};
use timetug_core::{CalendarSnapshot, SourceFailureKind};
use timetug_telemetry_catalogue as catalogue;
use timetug_telemetry_catalogue::{FailureKind, Provider};

use super::{Engine, EngineInner, TaskSlot, sleep_until_cancellable};
use crate::accounts::cancellation::{current_token, is_task_cancelled};

/// When the outstanding takeover was due, and when the engine asked the host to show it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TakeoverTiming {
    pub(super) due: Timestamp,
    pub(super) asked: Timestamp,
}

const LATE_SECONDS: f64 = 10.0;

fn failure_kind(kind: SourceFailureKind) -> FailureKind {
    match kind {
        SourceFailureKind::Auth => FailureKind::Auth,
        SourceFailureKind::Permission => FailureKind::Permission,
        SourceFailureKind::Network => FailureKind::Network,
        SourceFailureKind::RateLimited => FailureKind::RateLimited,
        SourceFailureKind::Server => FailureKind::Server,
        SourceFailureKind::InvalidResponse => FailureKind::InvalidResponse,
        SourceFailureKind::Other => FailureKind::Other,
    }
}

fn provider_of(inner: &EngineInner, source_id: &str) -> Provider {
    let account = inner
        .account_status
        .accounts
        .iter()
        .find(|account| account.source_id() == source_id);
    // A source without an account is the system calendar, whose source ID is its kind.
    Provider::from_kind_id(account.map_or(source_id, |account| &account.kind_id))
}

impl Engine {
    /// The first check waits, so that it never slows down a launch.
    const FIRST_TELEMETRY_CHECK: f64 = 600.0;
    const TELEMETRY_CHECK: f64 = 900.0;

    // MARK: - Recording

    fn record(&self, key: Key) {
        if let Some(telemetry) = &self.telemetry {
            telemetry.count(key, self.host.clock.now());
        }
    }

    /// Records the user's answer to the outstanding takeover. The test takeover does not count.
    pub(super) fn record_answer(&self, inner: &EngineInner, key: Key) {
        if inner.outstanding_takeover.is_some() && !inner.outstanding_is_test {
            self.record(key);
        }
    }

    /// Call it before the takeover is marked visible: a host may report it twice.
    pub(super) fn record_shown(&self, inner: &EngineInner) {
        if inner.takeover_visible || inner.outstanding_is_test {
            return;
        }
        self.record(catalogue::TAKEOVER_SHOWN);
        let Some(timing) = inner.takeover_timing else {
            return;
        };
        if seconds_between(timing.due, timing.asked) > LATE_SECONDS {
            self.record(catalogue::TAKEOVER_LATE_TIMER);
        } else if seconds_between(timing.due, self.host.clock.now()) > LATE_SECONDS {
            self.record(catalogue::TAKEOVER_LATE_SCREEN);
        }
    }

    /// Counts the sources that worked until now. One that keeps failing is not counted again.
    pub(super) fn record_failures(&self, inner: &EngineInner, new: &CalendarSnapshot) {
        if self.telemetry.is_none() {
            return;
        }
        for (source_id, kind) in &new.failure_kinds {
            if !inner.snapshot.failure_kinds.contains_key(source_id) {
                let provider = provider_of(inner, source_id);
                self.record(catalogue::refresh_failure(provider, failure_kind(*kind)));
            }
        }
    }

    /// Records the accounts and features in use, once the accounts are loaded.
    fn record_setup(&self) {
        let Some(telemetry) = &self.telemetry else {
            return;
        };
        let inner = self.lock();
        if inner.telemetry_task.is_none() {
            return;
        }
        let number = |provider| {
            let accounts = inner.account_status.accounts.iter();
            accounts
                .filter(|account| Provider::from_kind_id(&account.kind_id) == provider)
                .count() as u32
        };
        let levels = Provider::ALL
            .into_iter()
            .filter(|provider| *provider != Provider::System)
            .map(|provider| (catalogue::accounts(provider), number(provider)))
            .collect();
        let has_system_calendar =
            inner.settings.system_calendar_enabled && self.host.build_system_source.is_some();
        let features: Vec<Key> = [
            (
                inner.settings.inference_enabled,
                catalogue::FEATURE_INFERENCE,
            ),
            (has_system_calendar, catalogue::FEATURE_SYSTEM_CALENDAR),
        ]
        .into_iter()
        .filter_map(|(is_on, key)| is_on.then_some(key))
        .collect();
        telemetry.setup(levels, &features, self.host.clock.now());
    }

    // MARK: - Schedule

    pub(super) fn open_telemetry(&self) {
        if let Some(telemetry) = &self.telemetry {
            telemetry.open(self.host.clock.now());
        }
    }

    /// Writes to the disk and sends what is due, until the engine stops.
    pub(super) fn arm_telemetry(&self, inner: &mut EngineInner) {
        let Some(telemetry) = self.telemetry.clone() else {
            return;
        };
        if inner.stopped {
            return;
        }
        let clock = self.host.clock.clone();
        let activity = self.activity.clone();
        let weak = self.weak.clone();
        let mut deadline = add_seconds(clock.now(), Engine::FIRST_TELEMETRY_CHECK);
        inner.telemetry_task = Some(TaskSlot::spawn(async move {
            let mut is_first = true;
            while !is_task_cancelled() {
                let woke = tokio::select! {
                    slept = sleep_until_cancellable(&clock, deadline) => {
                        if slept.is_err() {
                            return;
                        }
                        true
                    }
                    () = telemetry.network_is_back(), if !is_first => false,
                };
                is_first = false;
                if let Some(engine) = weak.upgrade() {
                    engine.record_setup();
                }
                // The engine is not held here: dropping it must not wait for a request.
                telemetry
                    .check(clock.now(), current_token().unwrap_or_default())
                    .await;
                deadline = add_seconds(clock.now(), Engine::TELEMETRY_CHECK);
                if woke {
                    activity.wake_handled();
                }
            }
        }));
    }

    /// Ends the schedule, dropping a request in flight, and writes for the last time.
    pub(super) async fn stop_telemetry(&self) {
        let Some(telemetry) = &self.telemetry else {
            return;
        };
        self.record_setup();
        let running = {
            let task = &self.lock().telemetry_task;
            task.as_ref().map(|task| {
                task.cancel();
                task.finished()
            })
        };
        if let Some(running) = running {
            running.wait().await;
        }
        telemetry.close(self.host.clock.now()).await;
    }

    // MARK: - Public API

    /// Notes something the user did in the app. Only a name on TimeTug's list is accepted; any other text is
    /// discarded and `false` is returned.
    pub fn record_ui_action(&self, name: &str) -> bool {
        let key = catalogue::ui_action(name);
        if let (Some(key), Some(telemetry)) = (key, &self.telemetry) {
            telemetry.flag(key, self.host.clock.now());
        }
        key.is_some()
    }

    /// Waits until the engine has been started and the telemetry folder is open, or cannot be used. Returns at once
    /// without telemetry.
    pub async fn telemetry_opened(&self) {
        if let Some(telemetry) = &self.telemetry {
            telemetry.opened().await;
        }
    }

    /// Applies the user's answers. Waiting reports that they no longer allow are deleted, and a request in flight is
    /// dropped. The app keeps the answers and passes them in at the next launch.
    pub async fn set_telemetry_consent(
        &self,
        summaries: Consent,
        crash_reports: Consent,
    ) -> Persisted {
        match &self.telemetry {
            Some(telemetry) => telemetry.set_consent(summaries, crash_reports).await,
            None => Persisted::Unavailable,
        }
    }

    /// What would be sent; `None` before the engine starts, and when telemetry is off or its folder cannot be used.
    pub async fn telemetry_preview(&self) -> Option<Preview> {
        let telemetry = self.telemetry.clone()?;
        telemetry.with_store(|_| ()).await?; // open, so that the setup is recorded
        self.record_setup();
        let now = crate::telemetry::unix_millis(self.host.clock.now());
        telemetry.with_store(move |store| store.preview(now)).await
    }

    /// Writes the exact facts on this device, as JSON, to a file the user chose.
    pub async fn export_telemetry(&self, path: PathBuf) -> Result<(), ExportError> {
        let telemetry = self.telemetry.clone().ok_or(ExportError::Unavailable)?;
        telemetry
            .with_store(move |store| store.export(&path))
            .await
            .unwrap_or(Err(ExportError::Unavailable))
    }

    /// Deletes everything that was recorded.
    pub async fn delete_telemetry(&self) -> Persisted {
        let Some(telemetry) = self.telemetry.clone() else {
            return Persisted::Unavailable;
        };
        telemetry
            .with_store(|store| store.delete_all())
            .await
            .unwrap_or(Persisted::Unavailable)
    }

    /// The device is online again: reports that reached no server are sent now, or at the first check.
    pub fn network_available(&self) {
        if let Some(telemetry) = &self.telemetry {
            telemetry.network_returned();
        }
    }

    /// The app is quitting as intended. Stopping the engine does this too. It writes to the disk before it returns.
    pub fn note_clean_exit(&self) {
        if let Some(telemetry) = &self.telemetry {
            self.record_setup();
            telemetry.note_clean_exit(self.host.clock.now());
        }
    }
}
