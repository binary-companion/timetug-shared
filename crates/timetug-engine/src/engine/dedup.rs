//! `Engine.swift` lines 589-624 (Dedup actions), plus the guarded persistence/recovery path for issue #185.
//!
//! Every `await store.…` of the Swift file is a synchronous call in Rust (`CalendarStore` is a `Mutex`, and Swift awaited
//! it only because actors are isolated), so these handlers hold the engine lock for their whole body: no other command
//! can run between the store call and `apply`. Swift could interleave there; the effect is only that a handler is now
//! atomic.

use std::time::Duration;

use timetug_core::DedupState;
use timetug_core::TimeTugCalendarEvent;
use timetug_core::model::merge_types::MergedMember;

use super::{Engine, EngineInner, TaskSlot};
use crate::accounts::cancellation::current_token;
use crate::clock::DecisionTimer;
use crate::diagnostic::Level;
use crate::persistence::dedup_state_store::DedupRead;

impl Engine {
    // MARK: - Dedup actions

    pub(super) fn merge(&self, a: &TimeTugCalendarEvent, b: &TimeTugCalendarEvent) {
        let mut inner = self.lock();
        // await point (Engine.swift:592): `store.merge` is synchronous in Rust.
        let snapshot = self.store.merge(a, b, self.host.clock.now());
        // Counts only: titles are never logged.
        self.diagnose(
            &mut inner,
            Level::Info,
            "dedup",
            &format!(
                "manual merge of {} copies; {} events now shown",
                a.participants().len() + b.participants().len(),
                snapshot.events.len()
            ),
        );
        self.apply(&mut inner, snapshot);
        // await point (Engine.swift:597): `persistDedup` is synchronous in Rust.
        self.persist_dedup(&mut inner);
    }

    pub(super) fn unmerge(&self, event: &TimeTugCalendarEvent) {
        let mut inner = self.lock();
        // await point (Engine.swift:601): `store.unmerge` is synchronous in Rust.
        let snapshot = self.store.unmerge(event, self.host.clock.now());
        self.apply(&mut inner, snapshot);
        // await point (Engine.swift:602)
        self.persist_dedup(&mut inner);
    }

    pub(super) fn separate(&self, event: &TimeTugCalendarEvent, members: &[MergedMember]) {
        let mut inner = self.lock();
        // await point (Engine.swift:606): `store.separate` is synchronous in Rust.
        let snapshot = self.store.separate(members, event, self.host.clock.now());
        self.apply(&mut inner, snapshot);
        // await point (Engine.swift:607)
        self.persist_dedup(&mut inner);
    }

    /// Clears lessons and cached verdicts, then asks the model again.
    pub(super) async fn forget_corrections(&self) {
        {
            let mut inner = self.lock();
            // await point (Engine.swift:612): `store.forgetLessons` is synchronous in Rust.
            let snapshot = self.store.forget_lessons(self.host.clock.now());
            inner.dedup_clear_pending = true;
            self.apply(&mut inner, snapshot);
            // await point (Engine.swift:613)
            self.persist_dedup(&mut inner);
        }
        // await point (Engine.swift:614)
        self.resolve_now().await;
    }

    /// The single guarded writer. Returns whether the disk holds the live state (a successful write or verified
    /// match), or false when the state is unknown, a write failed, the engine has not started, or it has stopped.
    /// Failed attempts arm the one retry task on a running engine.
    pub(super) fn persist_dedup(&self, inner: &mut EngineInner) -> bool {
        let result = self.persist_dedup_inner(inner);
        if !result && inner.started && !inner.stopped && !inner.stopping {
            self.arm_dedup_retry(inner);
        }
        result
    }

    fn persist_dedup_inner(&self, inner: &mut EngineInner) -> bool {
        if inner.stopped || !inner.started {
            return false;
        }
        let mut verified_disk: Option<DedupState> = None;
        let mut must_write = false;
        if inner.dedup_baseline_unknown {
            let Some((disk, repair)) = self.attempt_recovery(inner) else {
                return false;
            };
            verified_disk = Some(disk);
            must_write = repair;
        } else if inner.dedup_needs_verification {
            // After a failed/uncertain write, read the disk back for comparison only. Never merge it again.
            match self.dedup_store.read_detailed() {
                DedupRead::Loaded(disk) => {
                    inner.dedup_read_warning = None;
                    inner.dedup_needs_verification = false;
                    verified_disk = Some(disk);
                }
                DedupRead::Missing => {
                    inner.dedup_read_warning = None;
                    inner.dedup_needs_verification = false;
                }
                DedupRead::Corrupt { kind } => {
                    self.report_read_problem(inner, kind);
                    inner.dedup_needs_verification = false;
                }
                DedupRead::Unavailable { kind } => {
                    self.report_read_problem(inner, kind);
                    return false;
                }
            }
        }
        // await point (Engine.swift:620): `store.state` is synchronous in Rust.
        let current = self.store.state();
        if !must_write {
            if let Some(disk) = &verified_disk {
                if disk == &current {
                    return self.mark_dedup_caught_up(inner, current);
                }
            } else if inner.last_saved_dedup_state.as_ref() == Some(&current) {
                return self.mark_dedup_caught_up(inner, current);
            }
        }
        match self.dedup_store.save_quiet(&current) {
            Ok(()) => {
                self.mark_dedup_caught_up(inner, current);
                true
            }
            Err(kind) => {
                self.report_write_problem(inner, kind);
                inner.last_saved_dedup_state = None;
                inner.dedup_needs_verification = true;
                false
            }
        }
    }

    /// First successful read after an unknown baseline: prepare the earlier state, install it once through Core,
    /// retire the filters and return `(unfiltered disk value, repair_write)`. `None` keeps the baseline unknown.
    fn attempt_recovery(&self, inner: &mut EngineInner) -> Option<(DedupState, bool)> {
        match self.dedup_store.read_detailed() {
            DedupRead::Loaded(disk) => {
                inner.dedup_read_warning = None;
                let unfiltered = disk.clone();
                let earlier = if inner.dedup_clear_pending {
                    DedupState::default()
                } else {
                    let mut earlier = disk;
                    for provider_id in &inner.dedup_purge_providers {
                        earlier.verdicts.forget_typed_provider(provider_id);
                    }
                    earlier
                };
                self.install_recovered(inner, earlier)?;
                Some((unfiltered, false))
            }
            DedupRead::Missing => {
                inner.dedup_read_warning = None;
                self.install_recovered(inner, DedupState::default())?;
                Some((DedupState::default(), false))
            }
            DedupRead::Corrupt { kind } => {
                self.report_read_problem(inner, kind);
                self.install_recovered(inner, DedupState::default())?;
                Some((DedupState::default(), true))
            }
            DedupRead::Unavailable { kind } => {
                self.report_read_problem(inner, kind);
                None
            }
        }
    }

    fn install_recovered(&self, inner: &mut EngineInner, earlier: DedupState) -> Option<()> {
        let now = self.host.clock.now();
        let snapshot = match self.store.recover_dedup_state(Some(earlier), now) {
            Ok(snapshot) => snapshot,
            Err(earlier) => {
                // Tracking is normally active from startup; if it was lost, restart it rather than retrying the
                // rejected merge forever. Live values still win in Core's merge.
                let _ = self.store.recover_dedup_state(None, now);
                match self.store.recover_dedup_state(Some(earlier), now) {
                    Ok(snapshot) => snapshot,
                    Err(_) => return None,
                }
            }
        };
        inner.dedup_baseline_unknown = false;
        inner.last_saved_dedup_state = None;
        inner.dedup_needs_verification = false;
        inner.dedup_purge_providers.clear();
        inner.dedup_clear_pending = false;
        if !inner.dedup_starting && !inner.stopping && !inner.stopped {
            if let Some(snapshot) = snapshot {
                self.apply(inner, snapshot);
            }
            // An identical restore is silent, yet wakes any work the admission budget deferred.
            if inner.settings.inference_enabled {
                self.start_inference_resolution(inner);
            }
        }
        Some(())
    }

    fn mark_dedup_caught_up(&self, inner: &mut EngineInner, saved: DedupState) -> bool {
        inner.last_saved_dedup_state = Some(saved);
        inner.dedup_baseline_unknown = false;
        inner.dedup_needs_verification = false;
        inner.dedup_purge_providers.clear();
        inner.dedup_clear_pending = false;
        inner.dedup_read_warning = None;
        inner.dedup_write_warning = None;
        self.retire_dedup_retry(inner);
        true
    }

    fn report_read_problem(&self, inner: &mut EngineInner, kind: &'static str) {
        if inner.dedup_read_warning != Some(kind) {
            self.dedup_store.report_read_error(kind);
            inner.dedup_read_warning = Some(kind);
        }
    }

    fn report_write_problem(&self, inner: &mut EngineInner, kind: &'static str) {
        if inner.dedup_write_warning != Some(kind) {
            self.dedup_store.report_write_error(kind);
            inner.dedup_write_warning = Some(kind);
        }
    }

    fn retire_dedup_retry(&self, inner: &mut EngineInner) {
        if inner.dedup_retry_task.is_some() {
            inner.dedup_retry_generation = inner.dedup_retry_generation.wrapping_add(1);
            if let Some(task) = inner.dedup_retry_task.take() {
                task.cancel();
            }
        }
    }

    /// One cancellable retry task per affected running engine. Its monotonic deadlines are 1, 2, 4, 8, 16, 32, then
    /// 60 seconds; activity never postpones a deadline and explicit flushes never create a second loop.
    fn arm_dedup_retry(&self, inner: &mut EngineInner) {
        if !inner.started || inner.stopped || inner.stopping || inner.dedup_retry_task.is_some() {
            return;
        }
        inner.dedup_retry_generation = inner.dedup_retry_generation.wrapping_add(1);
        let generation = inner.dedup_retry_generation;
        let weak = self.weak.clone();
        let timer = DecisionTimer::System;
        inner.dedup_retry_task = Some(TaskSlot::spawn(async move {
            let Some(token) = current_token() else {
                return;
            };
            let mut attempt: u32 = 0;
            loop {
                let seconds = match attempt {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    3 => 8,
                    4 => 16,
                    5 => 32,
                    _ => 60,
                };
                let deadline = timer.now() + Duration::from_secs(seconds);
                if !timer.sleep_until_cancellable(deadline, &token).await {
                    return;
                }
                let Some(engine) = weak.upgrade() else {
                    return;
                };
                let mut inner = engine.lock();
                if inner.stopped
                    || inner.stopping
                    || inner.dedup_retry_generation != generation
                    || inner.dedup_retry_task.is_none()
                {
                    return;
                }
                if engine.persist_dedup_inner(&mut inner) {
                    return;
                }
                drop(inner);
                drop(engine);
                attempt = attempt.saturating_add(1);
            }
        }));
    }
}
