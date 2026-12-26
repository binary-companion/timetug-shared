//! The typed same-appointment adjudicator over the runtime provider registry (`provider_registry.rs`).
//!
//! It differs from `worker::TypedAdjudicator` (one immutable provider) in exactly what the lifecycle adds: eligibility
//! is read live from the registry (selected, registered, model available, on device, supported), the engine id carries
//! the provider revision, a request is dispatched through a one-entry library `SendRegistry` over an immutable snapshot
//! of the selected provider, and a pass is invalidated by the registry's epoch as well as by identity. The epoch catches
//! what an identity comparison cannot: a model that went unavailable and came back, or a provider replaced by an equal
//! one, between two awaits. The request's `Control` also completes when the registry cancels, so a cooperative host is
//! told to stop. Nothing here spawns a task or keeps a queue; the engine's one bounded resolution task drives it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use inference_connectors::{
    DecisionOutcome, DecisionProvider, FailureReason, ProviderIdentity, RequestPolicy, SendRegistry,
};
use timetug_core::dedup::adjudication::{
    AdjudicationEvent, AdjudicationRequest, AdjudicationVerdict, AdjudicatorAvailability,
    DuplicateAdjudicator, EngineInfo,
};

use super::worker::{Control, EndRequest, engine_id_at, vote};
use super::{BuildRequest, current_fingerprint, request};
use crate::accounts::cancellation::{CancelToken, current_token};
use crate::clock::DecisionTimer;
use crate::inference::local_decision::{LocalDecisionRegistration, LocalProvider};
use crate::inference::provider_registry::{
    Backend, Current, ProviderRegistry, RuntimeProviderError,
};
use crate::inference::remote_provider::{RemoteBackend, RemoteTestOutcome};

/// The cache identity of a verdict under the runtime registry. A provider revision above zero is folded into the
/// provider part with a control character, which no valid identifier contains, so a replacement with a new revision
/// never reads the old one's verdicts and revision zero is exactly the 3.2.0 identity.
pub(crate) fn runtime_engine_id(
    identity: &ProviderIdentity,
    revision: u32,
    instance: Option<&str>,
) -> String {
    let mut keyed = identity.clone();
    match instance {
        Some(instance) => {
            keyed.provider_id = format!("{}\u{1f}{revision}\u{1e}{instance}", identity.provider_id);
        }
        None if revision > 0 => {
            keyed.provider_id = format!("{}\u{1f}{revision}", identity.provider_id);
        }
        None => {}
    }
    engine_id_at(&keyed, super::worker::REVISION, current_fingerprint())
}

pub(crate) struct RuntimeAdjudicator {
    registry: Arc<ProviderRegistry>,
    build: BuildRequest,
    timer: DecisionTimer,
    /// The engine's live inference switch (consent), as for `TypedAdjudicator`.
    enabled: Arc<AtomicBool>,
}

impl RuntimeAdjudicator {
    pub(crate) fn new(
        registry: Arc<ProviderRegistry>,
        build: BuildRequest,
        timer: DecisionTimer,
        enabled: Arc<AtomicBool>,
    ) -> RuntimeAdjudicator {
        RuntimeAdjudicator {
            registry,
            build,
            timer,
            enabled,
        }
    }

    fn engine_of(current: &Current) -> EngineInfo {
        EngineInfo::new(
            runtime_engine_id(
                &current.identity,
                current.revision,
                current.instance.as_deref(),
            ),
            current.identity.model_id.clone(),
            matches!(current.backend, Backend::Host(_)),
        )
    }

    /// Whether `now` is still exactly the selection the pass started with, however many changes happened in between.
    fn same_pass(started: &Current, now: &Option<Current>) -> bool {
        now.as_ref()
            .is_some_and(|now| now.epoch == started.epoch && now.identity == started.identity)
    }

    /// One owned request over a snapshot of the selected provider, through the library registry: its preflight,
    /// cancellation and deadline race and answer validation apply.
    async fn dispatch(
        &self,
        current: &Current,
        request: &inference_connectors::DecisionRequest,
    ) -> Option<inference_connectors::DecisionOutcome> {
        let provider: Box<dyn DecisionProvider + Send + Sync> = match &current.backend {
            Backend::Host(callback) => {
                let snapshot = LocalDecisionRegistration {
                    provider_id: current.identity.provider_id.clone(),
                    model_id: current.identity.model_id.clone(),
                    available: true,
                    on_device: true,
                    supported: current.supported.clone(),
                };
                Box::new(LocalProvider::new(
                    &snapshot,
                    callback.clone(),
                    self.timer.clone(),
                )?)
            }
            Backend::Remote(backend) => Box::new(backend.provider()),
        };
        decide(provider, &current.identity, request).await
    }
}

/// One request through a one-entry library registry, which applies its preflight, deadline and cancellation race
/// and answer validation.
async fn decide(
    provider: Box<dyn DecisionProvider + Send + Sync>,
    identity: &ProviderIdentity,
    request: &inference_connectors::DecisionRequest,
) -> Option<DecisionOutcome> {
    let mut registry = SendRegistry::default();
    registry.register(provider).ok()?;
    registry.decide(&identity.provider_id, request).await.ok()
}

/// The connection test: the real decision over two made-up events, so no calendar data leaves.
pub(crate) async fn test_connection(
    backend: &RemoteBackend,
    identity: &ProviderIdentity,
    consent: CancelToken,
) -> Result<RemoteTestOutcome, RuntimeProviderError> {
    let event = AdjudicationEvent {
        title: "Connection test".into(),
        start: calendar_core::Timestamp::UNIX_EPOCH,
        end: calendar_core::Timestamp::UNIX_EPOCH,
        location: None,
        notes: None,
        attendee_names: Vec::new(),
        calendar_title: None,
    };
    let pair = AdjudicationRequest::new("connection-test", event.clone(), event, Vec::new());
    let timer = DecisionTimer::System;
    let deadline = timer.now() + Duration::from_secs(super::worker::TypedAdjudicator::DEADLINE);
    let control = Arc::new(Control {
        timer,
        request: CancelToken::new(),
        task: current_token(),
        lifecycle: Some(consent.clone()),
    });
    let built = request(&pair, RequestPolicy::new(deadline, control))
        .map_err(|_| RuntimeProviderError::Invalid)?;
    let outcome = decide(Box::new(backend.provider()), identity, &built).await;
    // Withdrawn, removed or replaced while it ran: whatever came back is not reported.
    if consent.is_cancelled() {
        return Err(RuntimeProviderError::RemoteNotSupported);
    }
    Ok(match outcome {
        Some(DecisionOutcome::Chosen { .. }) => RemoteTestOutcome::Succeeded,
        Some(DecisionOutcome::Failed { reason, .. }) => match reason {
            FailureReason::Unavailable => RemoteTestOutcome::Unreachable,
            FailureReason::Refused | FailureReason::InvalidOutput => RemoteTestOutcome::BadReply,
            _ => RemoteTestOutcome::ProviderError,
        },
        _ => RemoteTestOutcome::TimedOut,
    })
}

#[async_trait]
impl DuplicateAdjudicator for RuntimeAdjudicator {
    /// Read live: nothing is cached here. With no eligible selection the store has no active engine, so it neither
    /// sends nor reads its verdict cache.
    fn availability(&self) -> AdjudicatorAvailability {
        match self.registry.current() {
            Some(current) => AdjudicatorAvailability::Available(Self::engine_of(&current)),
            None => AdjudicatorAvailability::Unavailable {
                reason: "no runtime provider model is selected and available".into(),
            },
        }
    }

    fn lifecycle_epoch(&self) -> u64 {
        self.registry.epoch()
    }

    /// An on-device engine, or exactly the selection the registry holds eligible, which for a remote provider means
    /// it has consent.
    fn permits(&self, engine: &EngineInfo) -> bool {
        engine.is_on_device
            || self
                .registry
                .current()
                .is_some_and(|current| Self::engine_of(&current) == *engine)
    }

    async fn judge(&self, requests: &[AdjudicationRequest]) -> Vec<AdjudicationVerdict> {
        match self.registry.current() {
            Some(current) => {
                let keyed = Self::engine_of(&current);
                self.judge_as(&keyed, requests).await
            }
            None => Vec::new(),
        }
    }

    async fn judge_as(
        &self,
        keyed: &EngineInfo,
        requests: &[AdjudicationRequest],
    ) -> Vec<AdjudicationVerdict> {
        if !self.enabled.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let Some(started) = self.registry.current() else {
            return Vec::new();
        };
        if Self::engine_of(&started) != *keyed {
            return Vec::new();
        }
        let deadline =
            self.timer.now() + Duration::from_secs(super::worker::TypedAdjudicator::DEADLINE);
        let task = current_token();
        let invalidated = || task.as_ref().is_some_and(CancelToken::is_cancelled);
        let mut verdicts = Vec::new();
        for pair in requests
            .iter()
            .take(super::worker::TypedAdjudicator::MAX_REQUESTS)
        {
            if invalidated() || self.timer.now() >= deadline {
                break;
            }
            // Read live before any evidence is built: consent, then the exact selection the pass started with.
            if !self.enabled.load(Ordering::SeqCst)
                || !Self::same_pass(&started, &self.registry.current())
            {
                return Vec::new();
            }
            let request_token = CancelToken::new();
            let _end = EndRequest(request_token.clone());
            let control = Arc::new(Control {
                timer: self.timer.clone(),
                request: request_token,
                task: task.clone(),
                lifecycle: Some(started.cancel.clone()),
            });
            let policy = RequestPolicy::new(deadline, control);
            let Ok(request) = (self.build)(pair, policy) else {
                continue;
            };
            let Some(outcome) = self.dispatch(&started, &request).await else {
                continue;
            };
            // After the await, as before it: a changed selection, an epoch bump (even one that changed back), a
            // switched-off engine or a cancelled task invalidates the whole pass; a spent budget only ends it.
            if invalidated()
                || !self.enabled.load(Ordering::SeqCst)
                || !Self::same_pass(&started, &self.registry.current())
            {
                return Vec::new();
            }
            if self.timer.now() >= deadline {
                break;
            }
            if let Some(answer) = vote(&outcome, &started.identity) {
                verdicts.push(AdjudicationVerdict::new(pair.id.clone(), answer));
            }
        }
        if invalidated()
            || !self.enabled.load(Ordering::SeqCst)
            || !Self::same_pass(&started, &self.registry.current())
        {
            return Vec::new();
        }
        verdicts
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::inference::same_appointment::worker::engine_id;

    fn id(provider: &str, model: &str) -> ProviderIdentity {
        ProviderIdentity {
            provider_id: provider.into(),
            model_id: model.into(),
        }
    }

    #[test]
    fn revision_zero_is_the_published_identity_and_every_part_separates() {
        assert_eq!(
            runtime_engine_id(&id("p", "m"), 0, None),
            engine_id(&id("p", "m"))
        );
        let base = runtime_engine_id(&id("p", "m"), 1, None);
        assert_ne!(base, runtime_engine_id(&id("p", "m"), 0, None));
        assert_ne!(base, runtime_engine_id(&id("p", "m"), 2, None));
        assert_ne!(base, runtime_engine_id(&id("q", "m"), 1, None));
        assert_ne!(base, runtime_engine_id(&id("p", "n"), 1, None));
        // A provider id cannot imitate "p at revision 1": the separator is a control character no valid id has.
        assert_ne!(base, runtime_engine_id(&id("p1", "m"), 0, None));
        assert_ne!(base, runtime_engine_id(&id("p 1", "m"), 0, None));
        assert!(base.starts_with("typed:"), "stays in the typed cache class");
    }

    #[test]
    fn a_later_instance_never_shares_an_identity_with_another_instance_or_the_published_one() {
        let base = runtime_engine_id(&id("p", "m"), 0, None);
        let one = runtime_engine_id(&id("p", "m"), 0, Some("aa.1"));
        assert_ne!(base, one);
        assert_ne!(one, runtime_engine_id(&id("p", "m"), 0, Some("aa.2")));
        assert_ne!(one, runtime_engine_id(&id("p", "m"), 0, Some("bb.1")));
        assert_ne!(one, runtime_engine_id(&id("p", "m"), 1, Some("aa.1")));
        assert_ne!(one, runtime_engine_id(&id("p", "m"), 1, None));
    }

    #[test]
    fn forgetting_a_provider_drops_every_model_revision_and_instance_of_it_and_nothing_else() {
        use calendar_core::Timestamp;
        use timetug_core::dedup::adjudication::{
            AdjudicationVerdict, EngineInfo, VerdictAnswer, VerdictCache,
        };
        let now = Timestamp::from_second(1_792_065_600).unwrap();
        let mut cache = VerdictCache::default();
        let mut put = |key: &str, engine: String| {
            let key: String = key.into();
            cache.store(
                &AdjudicationVerdict::new(key, VerdictAnswer::Same),
                &EngineInfo::new(engine, "m", true),
                now,
                now,
            );
        };
        put("p-m1-r0", runtime_engine_id(&id("p", "m1"), 0, None));
        put("p-m2-r0", runtime_engine_id(&id("p", "m2"), 0, None));
        put("p-m1-r3", runtime_engine_id(&id("p", "m1"), 3, None));
        put(
            "p-m1-tag",
            runtime_engine_id(&id("p", "m1"), 2, Some("aa.1")),
        );
        put("p1", runtime_engine_id(&id("p1", "m1"), 0, None));
        put("p1-r1", runtime_engine_id(&id("p1", "m1"), 1, None));
        put("q", runtime_engine_id(&id("q", "p"), 0, None));
        put("legacy", "typed:p".into());
        put("legacy-named-p", "p".into());
        assert!(cache.forget_typed_provider("p"));
        let left: Vec<&str> = cache.entries().keys().map(String::as_str).collect();
        assert_eq!(left, ["legacy", "legacy-named-p", "p1", "p1-r1", "q"]);
        assert!(!cache.forget_typed_provider("p"), "nothing left to drop");
    }
}
