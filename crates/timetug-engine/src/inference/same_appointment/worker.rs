//! Typed same-appointment judging for the existing resolution worker (staged, test-only).
//!
//! This is a `DuplicateAdjudicator`, so it runs inside `CalendarStore::resolve_pending` on the engine's one bounded
//! resolution task: the store picks the batch (at most 20 pairs per pass), the engine caps the passes, and the store
//! discards results of a stale generation. Nothing here spawns a task or keeps a queue.
//!
//! Host lifetime (B4) is covered here and in `Engine::run_resolution`: stop, timeout, an engine drop and switching
//! inference off end the wait and tell the host, and late answers are discarded. Still not production wiring: generation
//! and cache isolation across configurations (B5) must exist before a provider can be registered outside tests.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use calendar_core::time::add_seconds;
use inference_connectors::{
    BoxFuture, DecisionOutcome, DecisionProvider, DecisionRequest, ProviderDescriptor,
    RequestControl, RequestError, RequestPolicy, SendRegistry,
};
use timetug_core::dedup::adjudication::{
    AdjudicationRequest, AdjudicationVerdict, AdjudicatorAvailability, DuplicateAdjudicator,
    EngineInfo, VerdictAnswer,
};

use super::{BuildRequest, DECISION, eligible};
use crate::accounts::cancellation::{CancelToken, current_token};
use crate::clock::{EngineClock, MonotonicAnchor};

/// A provider handed to the engine under test.
pub(crate) struct Registration {
    pub(crate) provider: Arc<dyn DecisionProvider + Send + Sync>,
}

impl Registration {
    pub(crate) fn descriptor(&self) -> ProviderDescriptor {
        self.provider.descriptor()
    }

    pub(crate) fn adjudicator(
        self,
        build: BuildRequest,
        clock: Arc<dyn EngineClock>,
    ) -> Option<Arc<dyn DuplicateAdjudicator>> {
        let provider_id = self.provider.descriptor().identity.provider_id;
        let mut registry = SendRegistry::default();
        registry
            .register(Box::new(Shared(self.provider.clone())))
            .ok()?;
        Some(Arc::new(TypedAdjudicator {
            dispatch: Box::new(registry),
            provider: self.provider,
            provider_id,
            build,
            anchor: MonotonicAnchor::capture(clock.as_ref()),
            clock,
        }))
    }
}

struct Shared(Arc<dyn DecisionProvider + Send + Sync>);

impl DecisionProvider for Shared {
    fn descriptor(&self) -> ProviderDescriptor {
        self.0.descriptor()
    }

    fn decide<'a>(
        &'a self,
        request: &'a inference_connectors::DecisionRequest,
    ) -> BoxFuture<'a, DecisionOutcome> {
        self.0.decide(request)
    }
}

/// What a host is told for one request, and the one place it can observe it.
///
/// Two separate things happen when a request must not count. *Signalling* is this type: `cancelled()` completes (and
/// stays complete) when the request ended for any reason (answered, timed out, dropped with the engine) or when the
/// resolution task it runs in was cancelled (`stop`, or inference switched off), so a host that kept the control can
/// stop its own work. *Invalidating* is `judge`: whatever a request returns after its task was cancelled is thrown
/// away before the store sees it. The deadline is slept on the engine clock, the only place the engine reads time.
struct Control {
    clock: Arc<dyn EngineClock>,
    anchor: MonotonicAnchor,
    /// Cancelled when this request ends, however it ends.
    request: CancelToken,
    /// The resolution task's token (`stop`, a settings change), when judging runs inside one.
    task: Option<CancelToken>,
}

impl RequestControl for Control {
    fn cancelled(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            match &self.task {
                Some(task) => tokio::select! {
                    () = self.request.cancelled() => {}
                    () = task.cancelled() => {}
                },
                None => self.request.cancelled().await,
            }
        })
    }

    fn sleep_until(&self, deadline: Instant) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let at = self.anchor.timestamp_at(deadline);
            if self.clock.sleep_until(at).await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    }
}

/// Tells the host its request is over when the judging future ends or is dropped (an aborted task, an engine drop).
struct EndRequest(CancelToken);

impl Drop for EndRequest {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Where one request goes. Production is the registry (which races the provider against cancellation and the
/// deadline, and drops the provider's future); the seam lets a test deliver an answer the registry would not.
#[async_trait]
pub(crate) trait Dispatch: Send + Sync {
    async fn decide(
        &self,
        provider_id: &str,
        request: &DecisionRequest,
    ) -> Result<DecisionOutcome, RequestError>;
}

#[async_trait]
impl Dispatch for SendRegistry {
    async fn decide(
        &self,
        provider_id: &str,
        request: &DecisionRequest,
    ) -> Result<DecisionOutcome, RequestError> {
        SendRegistry::decide(self, provider_id, request).await
    }
}

pub(crate) struct TypedAdjudicator {
    dispatch: Box<dyn Dispatch>,
    provider: Arc<dyn DecisionProvider + Send + Sync>,
    provider_id: String,
    build: BuildRequest,
    clock: Arc<dyn EngineClock>,
    anchor: MonotonicAnchor,
}

impl TypedAdjudicator {
    #[cfg(test)]
    pub(crate) fn with_dispatch(
        dispatch: Box<dyn Dispatch>,
        provider: Arc<dyn DecisionProvider + Send + Sync>,
        build: BuildRequest,
        clock: Arc<dyn EngineClock>,
    ) -> TypedAdjudicator {
        TypedAdjudicator {
            dispatch,
            provider_id: provider.descriptor().identity.provider_id,
            provider,
            build,
            anchor: MonotonicAnchor::capture(clock.as_ref()),
            clock,
        }
    }

    /// Seconds one `judge` call may take in total, as for the legacy adjudicator.
    const DEADLINE: u64 = 30;
    /// Most requests one `judge` call sends, as for the legacy adjudicator.
    const MAX_REQUESTS: usize = 20;
}

/// Only an exact `same`, `different` or `unsure` is a vote. Anything else (failure, abstention, timeout,
/// cancellation, an invalid or unknown choice) is a non-vote, so no verdict is cached and the pair stays pending.
fn vote(outcome: &DecisionOutcome) -> Option<VerdictAnswer> {
    let DecisionOutcome::Chosen { choice, .. } = outcome else {
        return None;
    };
    match choice.0.as_str() {
        "same" => Some(VerdictAnswer::Same),
        "different" => Some(VerdictAnswer::Different),
        "unsure" => Some(VerdictAnswer::Unsure),
        _ => None,
    }
}

#[async_trait]
impl DuplicateAdjudicator for TypedAdjudicator {
    /// Read from the provider each time, and keyed apart from every legacy engine id so a typed verdict never shares a
    /// cache entry with a text-generator verdict.
    fn availability(&self) -> AdjudicatorAvailability {
        let descriptor = self.provider.descriptor();
        if !eligible(&descriptor) {
            return AdjudicatorAvailability::Unavailable {
                reason: "the provider is not eligible".into(),
            };
        }
        AdjudicatorAvailability::Available(EngineInfo::new(
            format!(
                "typed:{DECISION}:{}:{}",
                descriptor.identity.provider_id, descriptor.identity.model_id
            ),
            descriptor.identity.model_id,
            true,
        ))
    }

    async fn judge(&self, requests: &[AdjudicationRequest]) -> Vec<AdjudicationVerdict> {
        if !matches!(self.availability(), AdjudicatorAvailability::Available(_)) {
            return Vec::new();
        }
        // The budget is kept on the engine clock, like the legacy adjudicator's.
        let budget_end = add_seconds(self.clock.now(), Self::DEADLINE as f64);
        let deadline = self.anchor.instant_at(budget_end);
        let task = current_token();
        let invalidated = || task.as_ref().is_some_and(CancelToken::is_cancelled);
        let mut verdicts = Vec::new();
        for pair in requests.iter().take(Self::MAX_REQUESTS) {
            if invalidated() || self.clock.now() >= budget_end {
                break;
            }
            let request_token = CancelToken::new();
            let _end = EndRequest(request_token.clone());
            let control = Arc::new(Control {
                clock: self.clock.clone(),
                anchor: self.anchor,
                request: request_token,
                task: task.clone(),
            });
            let policy = RequestPolicy::new(deadline, control);
            let Ok(request) = (self.build)(pair, policy) else {
                continue;
            };
            let Ok(outcome) = self.dispatch.decide(&self.provider_id, &request).await else {
                continue;
            };
            if let Some(answer) = vote(&outcome) {
                verdicts.push(AdjudicationVerdict::new(pair.id.clone(), answer));
            }
        }
        // Checked once more after the last answer, so no verdict of a pass whose task was cancelled (stopped, switched
        // off) escapes, however late it landed. The check before each request keeps a cancelled pass from sending more.
        if invalidated() {
            // Stopped or switched off while the host worked: nothing it answered counts.
            return Vec::new();
        }
        verdicts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inference_connectors::{ChoiceId, FailureReason, ProviderIdentity};

    fn identity() -> ProviderIdentity {
        ProviderIdentity {
            provider_id: "fixture".into(),
            model_id: "synthetic".into(),
        }
    }

    fn chose(id: &str) -> DecisionOutcome {
        DecisionOutcome::Chosen {
            choice: ChoiceId(id.into()),
            provider: identity(),
        }
    }

    #[test]
    fn each_exact_choice_maps_to_its_own_answer() {
        assert_eq!(vote(&chose("same")), Some(VerdictAnswer::Same));
        assert_eq!(vote(&chose("different")), Some(VerdictAnswer::Different));
        assert_eq!(vote(&chose("unsure")), Some(VerdictAnswer::Unsure));
    }

    #[test]
    fn anything_else_is_not_a_vote() {
        for id in ["", "SAME", "same ", "Unsure", "merge", "different\n"] {
            assert_eq!(vote(&chose(id)), None, "{id:?}");
        }
        let non_choices = [
            DecisionOutcome::Abstained {
                provider: identity(),
            },
            DecisionOutcome::Failed {
                reason: FailureReason::TimedOut,
                provider: Some(identity()),
            },
        ];
        for outcome in non_choices {
            assert_eq!(vote(&outcome), None, "{outcome:?}");
        }
    }
}
