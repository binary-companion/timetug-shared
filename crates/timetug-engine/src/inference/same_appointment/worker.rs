//! Typed same-appointment judging for the existing resolution worker (production code; `Engine::new_with_local_decision_provider` registers it).
//!
//! This is a `DuplicateAdjudicator`, so it runs inside `CalendarStore::resolve_pending` on the engine's one bounded
//! resolution task: the store picks the batch (at most 20 pairs per pass), the engine caps the passes, and the store
//! discards results of a stale generation. Nothing here spawns a task or keeps a queue.
//!
//! Host lifetime (B4) is covered here and in `Engine::run_resolution`: stop, timeout, an engine drop and switching
//! inference off end the wait and tell the host, and late answers are discarded.
//!
//! Generation and cache isolation (B5): a verdict is cached under the store's request id, which hashes the engine id
//! (`engine_id`: decision name and version, the revision of what it answers, exact provider and model). So a typed
//! verdict never answers a legacy engine, another model, another provider or another revision, and the persisted
//! format is unchanged. Each request re-reads the provider: one that is no longer the eligible provider the pass
//! started with (another model, gone remote, unavailable, even if it changed back) ends the pass with no verdicts, and
//! an answer given under another identity is no vote. In production `Engine::new_with_local_decision_provider` registers the host's one immutable local provider, timed
//! by `DecisionTimer::System`, even while inference is off: whether anything is sent is decided live by the store before
//! the cache and before each dispatch, and again by this adjudicator, from the engine's live inference flag, before it
//! builds any evidence and after every answer (the store cancels a switched-off pass's task only after it flips its own
//! switch). `LocalProvider::decide` (`local_decision.rs`) is the one place a request crosses to the host.
//!
//! Budget: one 30 s monotonic budget (`DecisionTimer`) covers a whole pass of at most 20 pairs, never one per pair and
//! never derived from the calendar `Timestamp`. An answer that lands at or after the deadline is not a vote.
//!
//! Open B5 follow-up (to be resolved before a production registration path exists):
//! - Typed verdicts share the existing `VerdictCache` 1000-entry cap and 7-day retention with legacy entries. The cap
//!   is a per-class quota (`VerdictCache::prune`): legacy keeps 750 slots, typed 250, and only a class over its share
//!   loses entries, so neither can starve the other. Typed ids are recognised by core's `is_typed_engine_id`, tied to
//!   `engine_id_at` by `engine_id_format_link` in the tests. Left to decide: whether 250 typed slots suffice once
//!   typed is the main route, and whether a rejected typed store should back off.
//!
//! The revision fingerprint (`definition_fingerprint`, `current_fingerprint`) is production code, so the question,
//! choices and evidence field names miss the cache by themselves; `REVISION` is bumped by hand only for a change
//! those bytes cannot see.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use inference_connectors::{
    BoxFuture, DecisionOutcome, DecisionProvider, DecisionRequest, ProviderDescriptor,
    ProviderIdentity, RequestControl, RequestError, RequestPolicy, SendRegistry,
};
use timetug_core::dedup::adjudication::{
    AdjudicationRequest, AdjudicationVerdict, AdjudicatorAvailability, DuplicateAdjudicator,
    EngineInfo, VerdictAnswer,
};

use super::{BuildRequest, DECISION, current_fingerprint, eligible};
use crate::accounts::cancellation::{CancelToken, current_token};
use crate::clock::DecisionTimer;
#[cfg(test)]
use crate::clock::EngineClock;

/// Revision for a change a fingerprint cannot see (what an evidence value means, how a choice is read). The question,
/// the choices and the evidence field names are covered without it: their fingerprint is part of every typed cache
/// identity, so editing any of those misses the cache by itself. Bump this by hand only for the former kind of change.
pub(crate) const REVISION: u32 = 1;

/// A provider handed to the engine under test.
pub(crate) struct Registration {
    pub(crate) provider: Arc<dyn DecisionProvider + Send + Sync>,
    /// A stand-in for the registry, for tests that need an answer or a delay the registry would not produce.
    #[cfg(test)]
    pub(crate) dispatch: Option<Box<dyn Dispatch>>,
}

impl Registration {
    /// Test seam only: production reads the descriptor from the host's immutable registration snapshot.
    #[cfg(test)]
    pub(crate) fn descriptor(&self) -> ProviderDescriptor {
        self.provider.descriptor()
    }

    /// A test adjudicator whose inference switch is always on (tests of the pass itself, not of the switch).
    #[cfg(test)]
    pub(crate) fn adjudicator(
        self,
        build: BuildRequest,
        timer: DecisionTimer,
    ) -> Option<Arc<dyn DuplicateAdjudicator>> {
        self.gated_adjudicator(build, timer, Arc::new(AtomicBool::new(true)))
    }

    /// `enabled` is the engine's live inference switch (see `TypedAdjudicator::still_enabled`).
    pub(crate) fn gated_adjudicator(
        self,
        build: BuildRequest,
        timer: DecisionTimer,
        enabled: Arc<AtomicBool>,
    ) -> Option<Arc<dyn DuplicateAdjudicator>> {
        let provider_id = self.provider.descriptor().identity.provider_id;
        let mut registry = SendRegistry::default();
        registry
            .register(Box::new(Shared(self.provider.clone())))
            .ok()?;
        let dispatch: Box<dyn Dispatch> = Box::new(registry);
        #[cfg(test)]
        let dispatch = self.dispatch.unwrap_or(dispatch);
        Some(Arc::new(TypedAdjudicator {
            dispatch,
            provider: self.provider,
            provider_id,
            build,
            timer,
            enabled,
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
/// away before the store sees it. The deadline is slept on the pass's `DecisionTimer`, the one monotonic budget.
pub(super) struct Control {
    pub(super) timer: DecisionTimer,
    /// Cancelled when this request ends, however it ends.
    pub(super) request: CancelToken,
    /// The resolution task's token (`stop`, a settings change), when judging runs inside one.
    pub(super) task: Option<CancelToken>,
    /// Cancelled when the runtime provider lifecycle changes what this request was sent under (removal, replacement,
    /// deselection, availability loss). `None` for the single immutable provider.
    pub(super) lifecycle: Option<CancelToken>,
}

impl RequestControl for Control {
    fn cancelled(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let task = async {
                match &self.task {
                    Some(task) => task.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            let lifecycle = async {
                match &self.lifecycle {
                    Some(lifecycle) => lifecycle.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = self.request.cancelled() => {}
                () = task => {}
                () = lifecycle => {}
            }
        })
    }

    fn sleep_until(&self, deadline: Instant) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.timer.sleep_until(deadline).await;
        })
    }
}

/// Tells the host its request is over when the judging future ends or is dropped (an aborted task, an engine drop).
pub(super) struct EndRequest(pub(super) CancelToken);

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
    timer: DecisionTimer,
    /// The engine's live inference switch, set before the store's own is. Read before any evidence is built and again
    /// after every host answer: the store discards what a switched-off pass returns, but it cancels the pass's task
    /// only after it flips its own switch, and nothing may be sent to the host in that gap.
    enabled: Arc<AtomicBool>,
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
            timer: DecisionTimer::manual(clock),
            enabled: Arc::new(AtomicBool::new(true)),
        }
    }

    /// The same, with a switch the test flips itself.
    #[cfg(test)]
    pub(crate) fn with_enabled(mut self, enabled: Arc<AtomicBool>) -> TypedAdjudicator {
        self.enabled = enabled;
        self
    }

    fn still_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Seconds one `judge` call may take in total, as for the legacy adjudicator.
    pub(crate) const DEADLINE: u64 = 30;
    /// Most requests one `judge` call sends, as for the legacy adjudicator.
    pub(super) const MAX_REQUESTS: usize = 20;
}

/// Only an exact `same`, `different` or `unsure`, answered under the identity the pass started with, is a vote.
/// Anything else (failure, abstention, timeout, cancellation, an invalid or unknown choice, an answer from another
/// provider or model) is a non-vote, so no verdict is cached and the pair stays pending.
pub(super) fn vote(
    outcome: &DecisionOutcome,
    expected: &ProviderIdentity,
) -> Option<VerdictAnswer> {
    let DecisionOutcome::Chosen { choice, provider } = outcome else {
        return None;
    };
    if provider != expected {
        return None;
    }
    match choice.0.as_str() {
        "same" => Some(VerdictAnswer::Same),
        "different" => Some(VerdictAnswer::Different),
        "unsure" => Some(VerdictAnswer::Unsure),
        _ => None,
    }
}

/// The cache identity of a typed verdict: the decision (name and version), the revision of what it answers, and the
/// exact provider and model, each length-prefixed so no two different tuples read the same. Legacy engine ids are
/// whatever a host names its model; this one starts with `typed:` and the cache key hashes it whole, so a typed
/// verdict is never a legacy hit (and the reverse) unless a legacy host named its engine with this exact string.
pub(crate) fn engine_id(identity: &ProviderIdentity) -> String {
    engine_id_at(identity, REVISION, current_fingerprint())
}

pub(crate) fn engine_id_at(identity: &ProviderIdentity, revision: u32, fingerprint: u64) -> String {
    let part = |text: &str| format!("{}:{text}", text.len());
    format!(
        "typed:{}:r{revision}:f{fingerprint:016x}:{}:{}",
        part(DECISION),
        part(&identity.provider_id),
        part(&identity.model_id)
    )
}

impl TypedAdjudicator {
    /// One read of the provider: its engine and identity, or why it is unavailable.
    fn live(&self) -> Result<(EngineInfo, ProviderIdentity), AdjudicatorAvailability> {
        let descriptor = self.provider.descriptor();
        if !eligible(&descriptor) {
            return Err(AdjudicatorAvailability::Unavailable {
                reason: "the provider is not eligible".into(),
            });
        }
        let engine = EngineInfo::new(
            engine_id(&descriptor.identity),
            descriptor.identity.model_id.clone(),
            true,
        );
        Ok((engine, descriptor.identity))
    }
}

#[async_trait]
impl DuplicateAdjudicator for TypedAdjudicator {
    /// Read from the provider each time, and keyed apart from every legacy engine id so a typed verdict never shares a
    /// cache entry with a text-generator verdict.
    fn availability(&self) -> AdjudicatorAvailability {
        match self.live() {
            Ok((engine, _)) => AdjudicatorAvailability::Available(engine),
            Err(unavailable) => unavailable,
        }
    }

    async fn judge(&self, requests: &[AdjudicationRequest]) -> Vec<AdjudicationVerdict> {
        match self.live() {
            Ok((started, _)) => self.judge_as(&started, requests).await,
            Err(_) => Vec::new(),
        }
    }

    /// The pass is the engine the store keyed the requests with, not whatever the provider names now: if the live
    /// identity is not exactly `keyed` (even if it changed back since), nothing is sent and nothing is returned.
    async fn judge_as(
        &self,
        keyed: &EngineInfo,
        requests: &[AdjudicationRequest],
    ) -> Vec<AdjudicationVerdict> {
        // What this pass is: the keyed provider and model, eligible. One read gives both the engine and the identity
        // the answers are checked against, so they cannot disagree.
        if !self.still_enabled() {
            return Vec::new();
        }
        let Ok((started, expected)) = self.live() else {
            return Vec::new();
        };
        if started != *keyed {
            return Vec::new();
        }
        // One monotonic budget for the whole pass (at most `MAX_REQUESTS` pairs), started here and never reset.
        let deadline = self.timer.now() + Duration::from_secs(Self::DEADLINE);
        let task = current_token();
        let invalidated = || task.as_ref().is_some_and(CancelToken::is_cancelled);
        let mut verdicts = Vec::new();
        for pair in requests.iter().take(Self::MAX_REQUESTS) {
            if invalidated() || self.timer.now() >= deadline {
                break;
            }
            // Read live, before any evidence is built or generation starts: inference switched off (even if the
            // pass's task is not cancelled yet) or a provider that is no longer the eligible one sends nothing.
            if !self.still_enabled() {
                return Vec::new();
            }
            // Evidence goes only to the provider this pass started with, still eligible. If it changed (another
            // model, gone remote, unavailable, even if it changed back since), the pass is stale: no more evidence is
            // sent and none of its answers count.
            if self.availability() != AdjudicatorAvailability::Available(started.clone()) {
                return Vec::new();
            }
            let request_token = CancelToken::new();
            let _end = EndRequest(request_token.clone());
            let control = Arc::new(Control {
                timer: self.timer.clone(),
                request: request_token,
                task: task.clone(),
                lifecycle: None,
            });
            let policy = RequestPolicy::new(deadline, control);
            let Ok(request) = (self.build)(pair, policy) else {
                continue;
            };
            let Ok(outcome) = self.dispatch.decide(&self.provider_id, &request).await else {
                continue;
            };
            // After the await, as before it: a pass that was cancelled, whose provider changed, or whose budget is spent
            // (an answer at the deadline itself loses) takes nothing from this answer. Cancellation and a changed
            // provider invalidate the whole pass; a spent budget only drops this answer and ends the pass, so votes
            // that arrived in time stay.
            if invalidated() || !self.still_enabled() {
                return Vec::new();
            }
            if self.availability() != AdjudicatorAvailability::Available(started.clone()) {
                return Vec::new();
            }
            if self.timer.now() >= deadline {
                break;
            }
            if let Some(answer) = vote(&outcome, &expected) {
                verdicts.push(AdjudicationVerdict::new(pair.id.clone(), answer));
            }
        }
        // Checked once more after the last answer, so no verdict of a pass whose task was cancelled (stopped, switched
        // off) escapes, however late it landed. The check before each request keeps a cancelled pass from sending more.
        if invalidated() || !self.still_enabled() {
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

    fn identity_of(provider: &str, model: &str) -> ProviderIdentity {
        ProviderIdentity {
            provider_id: provider.into(),
            model_id: model.into(),
        }
    }

    fn vote_of(outcome: &DecisionOutcome) -> Option<VerdictAnswer> {
        vote(outcome, &identity())
    }

    fn chose(id: &str) -> DecisionOutcome {
        DecisionOutcome::Chosen {
            choice: ChoiceId(id.into()),
            provider: identity(),
        }
    }

    #[test]
    fn the_revision_and_every_part_of_the_identity_change_the_cache_identity() {
        let at = |provider: &str, model: &str, revision| {
            engine_id_at(
                &ProviderIdentity {
                    provider_id: provider.into(),
                    model_id: model.into(),
                },
                revision,
                7,
            )
        };
        let base = at("p", "m", 1);
        assert_ne!(base, at("p", "m", 2));
        assert_ne!(base, at("q", "m", 1));
        assert_ne!(base, at("p", "n", 1));
        assert_ne!(at("a:b", "c", 1), at("a", "b:c", 1));
        assert!(
            base.contains(DECISION),
            "the decision name and version are in it"
        );
        assert_eq!(
            engine_id(&identity()),
            engine_id_at(&identity(), REVISION, current_fingerprint())
        );
        assert_ne!(base, engine_id_at(&identity_of("p", "m"), 1, 8));
    }

    #[test]
    fn each_exact_choice_maps_to_its_own_answer() {
        assert_eq!(vote_of(&chose("same")), Some(VerdictAnswer::Same));
        assert_eq!(vote_of(&chose("different")), Some(VerdictAnswer::Different));
        assert_eq!(vote_of(&chose("unsure")), Some(VerdictAnswer::Unsure));
    }

    #[test]
    fn anything_else_is_not_a_vote() {
        for id in ["", "SAME", "same ", "Unsure", "merge", "different\n"] {
            assert_eq!(vote_of(&chose(id)), None, "{id:?}");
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
            assert_eq!(vote_of(&outcome), None, "{outcome:?}");
        }
    }
}
