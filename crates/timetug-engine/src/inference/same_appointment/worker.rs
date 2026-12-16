//! Typed same-appointment judging for the existing resolution worker (staged, test-only).
//!
//! This is a `DuplicateAdjudicator`, so it runs inside `CalendarStore::resolve_pending` on the engine's one bounded
//! resolution task: the store picks the batch (at most 20 pairs per pass), the engine caps the passes, and the store
//! discards results of a stale generation. Nothing here spawns a task or keeps a queue.
//!
//! Not production wiring: host lifetime (B4) and generation/cache isolation (B5) must exist before a provider can be
//! registered outside tests.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use calendar_core::time::add_seconds;
use inference_connectors::{
    BoxFuture, DecisionOutcome, DecisionProvider, ProviderDescriptor, RequestControl,
    RequestPolicy, SendRegistry,
};
use timetug_core::dedup::adjudication::{
    AdjudicationRequest, AdjudicationVerdict, AdjudicatorAvailability, DuplicateAdjudicator,
    EngineInfo, VerdictAnswer,
};

use super::{BuildRequest, DECISION, eligible};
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
            registry,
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

/// Cancellation is by dropping the judging future (the engine aborts its resolution task); the deadline is slept on
/// the engine clock, the only place the engine reads time.
struct Control {
    clock: Arc<dyn EngineClock>,
    anchor: MonotonicAnchor,
}

impl RequestControl for Control {
    fn cancelled(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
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

struct TypedAdjudicator {
    registry: SendRegistry,
    provider: Arc<dyn DecisionProvider + Send + Sync>,
    provider_id: String,
    build: BuildRequest,
    clock: Arc<dyn EngineClock>,
    anchor: MonotonicAnchor,
}

impl TypedAdjudicator {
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
        let control = Arc::new(Control {
            clock: self.clock.clone(),
            anchor: self.anchor,
        });
        let mut verdicts = Vec::new();
        for pair in requests.iter().take(Self::MAX_REQUESTS) {
            if self.clock.now() >= budget_end {
                break;
            }
            let policy = RequestPolicy::new(deadline, control.clone());
            let Ok(request) = (self.build)(pair, policy) else {
                continue;
            };
            let Ok(outcome) = self.registry.decide(&self.provider_id, &request).await else {
                continue;
            };
            if let Some(answer) = vote(&outcome) {
                verdicts.push(AdjudicationVerdict::new(pair.id.clone(), answer));
            }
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
