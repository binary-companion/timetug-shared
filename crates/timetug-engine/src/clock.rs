//! Port of `EngineClock.swift`: the only place the engine reads time.

use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use calendar_core::Timestamp;
use calendar_core::failure::Outcome;
#[cfg(test)]
use calendar_core::time::add_seconds;
use calendar_core::time::seconds_between;
#[cfg(test)]
use std::sync::Arc;

/// The only place the engine reads time. Hosts normally do not supply one; tests supply a manual clock.
#[async_trait]
pub trait EngineClock: Send + Sync {
    /// The current time.
    fn now(&self) -> Timestamp;
    /// Returns when `now()` reaches `deadline`; returns at once for a past deadline; `Err(Failure::Cancelled)` if
    /// cancelled.
    ///
    /// A Rust future that is dropped (a task that is aborted) just stops; an implementation that keeps state for a
    /// sleeper removes it in a `Drop` guard (conventions section 10, item 11).
    async fn sleep_until(&self, deadline: Timestamp) -> Outcome<()>;
}

/// The time of a crash, for the crash hook, which runs without an engine. It never panics: a clock set before 1970 gives 0.
pub(crate) fn crash_time() -> telemetry_core::UnixMillis {
    let since_1970 = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    telemetry_core::UnixMillis(i64::try_from(since_1970.as_millis()).unwrap_or(0))
}

/// The longest single sleep: a chunk is at most a day, so a clock change or a long suspend is noticed at the latest one
/// chunk later.
const MAX_CHUNK_SECONDS: f64 = 86_400.0;

/// The wall clock. Sleeps in chunks of at most 86,400 s, re-reading `now()` each chunk. It is the only code of the
/// workspace that calls `tokio::time` (`scripts/ci/check-no-clock.py`).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

#[async_trait]
impl EngineClock for SystemClock {
    #[allow(clippy::expect_used)] // The old wall clock also requires a representable system time.
    fn now(&self) -> Timestamp {
        Timestamp::from_system_time(SystemTime::now()).expect("system time is valid")
    }

    async fn sleep_until(&self, deadline: Timestamp) -> Outcome<()> {
        sleep_in_chunks(|| self.now(), deadline).await
    }
}

/// `SystemClock.sleep(until:)` over any wall clock `now`. Swift's comment: sleep in bounded chunks, because converting a
/// huge interval to nanoseconds would trap; here `Duration::from_secs_f64` would panic for the same reason.
pub(crate) async fn sleep_in_chunks(
    now: impl Fn() -> Timestamp + Send,
    deadline: Timestamp,
) -> Outcome<()> {
    loop {
        let seconds = seconds_between(now(), deadline);
        if seconds <= 0.0 {
            return Ok(());
        }
        let chunk = seconds.min(MAX_CHUNK_SECONDS);
        tokio::time::sleep(Duration::from_secs_f64(chunk)).await;
    }
}

/// The monotonic budget of one typed decision pass. Production is `System`: one `Instant` epoch for the start, the
/// remaining time, the sleep and the expiry, read from `tokio::time` (so a paused runtime controls it in a test), and
/// never from the calendar `Timestamp` or the host wall clock. The injected manual variant exists only in test builds,
/// for `Engine::with_test_provider`; the production constructor never selects it.
#[derive(Clone)]
pub(crate) enum DecisionTimer {
    System,
    #[cfg(test)]
    Manual {
        clock: Arc<dyn EngineClock>,
        anchor: MonotonicAnchor,
    },
}

impl DecisionTimer {
    /// Sleeps on the monotonic timer until `deadline`, returning `false` if `token` is cancelled first. The sleep is
    /// polled first, so a deadline that already passed wins over a later cancel.
    pub(crate) async fn sleep_until_cancellable(
        &self,
        deadline: Instant,
        token: &crate::accounts::cancellation::CancelToken,
    ) -> bool {
        tokio::select! {
            biased;
            () = self.sleep_until(deadline) => true,
            () = token.cancelled() => false,
        }
    }

    /// A timer that follows `clock` (a manual engine clock), anchored to it now. For tests only.
    #[cfg(test)]
    pub(crate) fn manual(clock: Arc<dyn EngineClock>) -> DecisionTimer {
        DecisionTimer::Manual {
            anchor: MonotonicAnchor::capture(clock.as_ref()),
            clock,
        }
    }

    /// The current monotonic instant.
    pub(crate) fn now(&self) -> Instant {
        match self {
            DecisionTimer::System => tokio::time::Instant::now().into_std(),
            #[cfg(test)]
            DecisionTimer::Manual { clock, anchor } => anchor.instant_at(clock.now()),
        }
    }

    /// Returns when `now()` reaches `deadline`; at once for a past one. A dropped future just stops.
    pub(crate) async fn sleep_until(&self, deadline: Instant) {
        match self {
            DecisionTimer::System => tokio::time::sleep_until(deadline.into()).await,
            #[cfg(test)]
            DecisionTimer::Manual { clock, anchor } => {
                if clock
                    .sleep_until(anchor.timestamp_at(deadline))
                    .await
                    .is_err()
                {
                    std::future::pending::<()>().await;
                }
            }
        }
    }
}

/// Ties one monotonic `Instant` to one engine time, so a deadline kept on the engine clock can be handed to an API that
/// wants an `Instant` (`RequestPolicy`) and read back. Every later value is the anchor plus an engine-clock offset: the
/// wall clock is never read again, so a paused or manual engine clock stays authoritative.
///
/// Test-only: it backs `DecisionTimer`'s manual variant. Production uses `DecisionTimer::System`.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct MonotonicAnchor {
    instant: Instant,
    at: Timestamp,
}

#[cfg(test)]
impl MonotonicAnchor {
    /// Longest offset converted to an `Instant`, so no date arithmetic overflows (about 31 years).
    const MAX_OFFSET_SECONDS: f64 = 1.0e9;

    pub(crate) fn capture(clock: &dyn EngineClock) -> MonotonicAnchor {
        MonotonicAnchor {
            instant: Instant::now(),
            at: clock.now(),
        }
    }

    /// The `Instant` that stands for engine time `at`.
    pub(crate) fn instant_at(&self, at: Timestamp) -> Instant {
        let offset = seconds_between(self.at, at);
        let span = Duration::from_secs_f64(offset.abs().min(Self::MAX_OFFSET_SECONDS));
        let moved = if offset >= 0.0 {
            self.instant.checked_add(span)
        } else {
            self.instant.checked_sub(span)
        };
        moved.unwrap_or(self.instant)
    }

    /// The engine time `instant` stands for.
    pub(crate) fn timestamp_at(&self, instant: Instant) -> Timestamp {
        let offset = if instant >= self.instant {
            instant.duration_since(self.instant).as_secs_f64()
        } else {
            -self.instant.duration_since(instant).as_secs_f64()
        };
        add_seconds(self.at, offset)
    }
}

#[cfg(test)]
mod production_budget_tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn production_budget_wakes_once_at_the_limit() {
        let timer = DecisionTimer::System;
        let end = timer.now() + Duration::from_secs(30);
        let sleeper = tokio::spawn({
            let timer = timer.clone();
            async move { timer.sleep_until(end).await }
        });
        tokio::task::yield_now().await;
        assert!(!sleeper.is_finished(), "pending before any time passes");
        tokio::time::advance(Duration::from_secs(29)).await;
        tokio::task::yield_now().await;
        assert!(timer.now() < end);
        assert!(!sleeper.is_finished(), "still pending one second early");
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(timer.now() >= end);
        assert!(sleeper.await.is_ok());
        // A past deadline returns at once.
        timer.sleep_until(end).await;
    }
}
