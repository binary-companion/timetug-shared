//! Phase B task 3 of Shared #135: the typed same-appointment route feeds the existing bounded resolution worker.
//! The provider is a scripted fake; "suspended" work waits on a gate, never on a sleep.

use std::collections::BTreeMap;
use std::sync::Arc;

use calendar_core::model::CalendarEvent;
use inference_connectors::{
    Availability, BoxFuture, ChoiceId, DecisionId, DecisionOutcome, DecisionProvider,
    DecisionRequest, ExecutionLocation, FailureReason, ProviderDescriptor, ProviderIdentity,
};
use timetug_core::InferenceStatus;

use super::support::account_fakes::Gate;
use super::support::engine_harness::{EngineHarness, FakeEngineGenerator, HarnessOptions, sample};
use super::support::{LockedBox, ManualClock};
use crate::command::EngineCommand;
use crate::inference::same_appointment::worker::Registration;
use crate::inference::text_generator::TextGenerator;

fn identity() -> ProviderIdentity {
    ProviderIdentity {
        provider_id: "fixture".into(),
        model_id: "synthetic".into(),
    }
}

fn descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        identity: identity(),
        availability: Availability::Available,
        execution: ExecutionLocation::OnDevice,
        capabilities: Default::default(),
        supported: vec![DecisionId::parse("timetug.same_appointment.v1").unwrap()],
    }
}

struct Fake {
    descriptor: ProviderDescriptor,
    outcome: LockedBox<DecisionOutcome>,
    gate: Option<Arc<Gate>>,
    requests: LockedBox<usize>,
    evidence: LockedBox<Vec<String>>,
    /// The engine clock a request advances (by the seconds) while it is being answered, once.
    advance_once: LockedBox<Option<(Arc<ManualClock>, f64)>>,
}

impl Fake {
    fn new(descriptor: ProviderDescriptor, outcome: DecisionOutcome) -> Arc<Fake> {
        Arc::new(Fake {
            descriptor,
            outcome: LockedBox::new(outcome),
            gate: None,
            requests: LockedBox::new(0),
            evidence: LockedBox::new(Vec::new()),
            advance_once: LockedBox::new(None),
        })
    }

    fn gated(outcome: DecisionOutcome, gate: &Arc<Gate>) -> Arc<Fake> {
        Arc::new(Fake {
            descriptor: descriptor(),
            outcome: LockedBox::new(outcome),
            gate: Some(gate.clone()),
            requests: LockedBox::new(0),
            evidence: LockedBox::new(Vec::new()),
            advance_once: LockedBox::new(None),
        })
    }

    fn registration(self: &Arc<Self>) -> Registration {
        Registration {
            provider: self.clone(),
        }
    }
}

impl DecisionProvider for Fake {
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone()
    }

    fn decide<'a>(&'a self, request: &'a DecisionRequest) -> BoxFuture<'a, DecisionOutcome> {
        self.requests.mutate(|n| *n += 1);
        let texts: Vec<String> = request.evidence.iter().map(|e| e.0.clone()).collect();
        self.evidence.mutate(|all| all.extend(texts));
        let advance = self.advance_once.mutate(Option::take);
        Box::pin(async move {
            if let Some((clock, seconds)) = advance {
                clock.advance_now(seconds);
            }
            if let Some(gate) = &self.gate {
                gate.wait().await;
            }
            self.outcome.get()
        })
    }
}

fn chose(id: &str) -> DecisionOutcome {
    DecisionOutcome::Chosen {
        choice: ChoiceId(id.into()),
        provider: identity(),
    }
}

fn look_alikes(count: usize) -> BTreeMap<String, Vec<CalendarEvent>> {
    (1..=count)
        .map(|n| (format!("c{n}"), vec![sample(&format!("a{n}"), 3600.0)]))
        .collect()
}

async fn run(
    fake: &Arc<Fake>,
    accounts: usize,
    generator: Option<Arc<dyn TextGenerator>>,
    inference_enabled: bool,
) -> EngineHarness {
    let h = EngineHarness::with(HarnessOptions {
        accounts: look_alikes(accounts),
        typed: Some(fake.registration()),
        text_generator: generator,
        inference_enabled,
        ..HarnessOptions::default()
    })
    .await;
    h.engine.send(EngineCommand::Start).await;
    h.wait_for_state(|s| s.statuses.len() == accounts).await;
    h
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_eligible_on_device_provider_is_dispatched_and_an_exact_same_merges_through_the_guards()
{
    let fake = Fake::new(descriptor(), chose("same"));
    let h = run(&fake, 2, None, true).await;
    let state = h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(fake.requests.get(), 1);
    assert!(matches!(
        state.inference_status,
        InferenceStatus::Active(ref info) if info.is_on_device
    ));
    // Only the allowlisted fields crossed the boundary, as one JSON item.
    let evidence = fake.evidence.get();
    assert_eq!(evidence.len(), 1);
    let data: serde_json::Value = serde_json::from_str(&evidence[0]).unwrap();
    let mut keys: Vec<_> = data.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "endOffsetMinutes",
            "overlapMinutes",
            "startOffsetMinutes",
            "titleA",
            "titleB"
        ]
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn different_and_unsure_are_valid_votes_that_never_merge_and_are_recorded() {
    for answer in ["different", "unsure"] {
        let fake = Fake::new(descriptor(), chose(answer));
        let h = run(&fake, 2, None, true).await;
        h.wait_until("the request", || fake.requests.get() == 1)
            .await;
        h.settle().await;
        assert_eq!(h.engine.current_state().events.len(), 2, "{answer}");
        // A vote is a recorded verdict: it reaches the persisted dedup state. A non-vote never does (see below).
        assert!(h.dedup_file().exists(), "{answer} was recorded");
        let saved = std::fs::read_to_string(h.dedup_file()).unwrap();
        assert!(
            saved.contains(&format!("\"{answer}\"")),
            "{answer} is in the saved verdicts"
        );
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn failures_abstention_and_invalid_choices_are_non_votes_that_never_merge() {
    let outcomes = [
        DecisionOutcome::Failed {
            reason: FailureReason::ProviderError,
            provider: Some(identity()),
        },
        DecisionOutcome::Failed {
            reason: FailureReason::TimedOut,
            provider: Some(identity()),
        },
        DecisionOutcome::Failed {
            reason: FailureReason::Cancelled,
            provider: Some(identity()),
        },
        DecisionOutcome::Abstained {
            provider: identity(),
        },
        chose("SAME"),
        chose("same "),
        chose("merge"),
        chose(""),
        DecisionOutcome::Chosen {
            choice: ChoiceId("same".into()),
            provider: ProviderIdentity {
                provider_id: "other".into(),
                model_id: "synthetic".into(),
            },
        },
    ];
    for outcome in outcomes {
        let fake = Fake::new(descriptor(), outcome.clone());
        let h = run(&fake, 2, None, true).await;
        h.wait_until("the request", || fake.requests.get() == 1)
            .await;
        h.settle().await;
        assert_eq!(h.engine.current_state().events.len(), 2, "{outcome:?}");
        // No verdict was recorded, so the pair stays pending (retried only after backoff and a refresh).
        assert!(!h.dedup_file().exists(), "{outcome:?}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn ineligible_typed_modes_send_no_request_and_never_fall_back_to_legacy() {
    let mut remote = descriptor();
    remote.execution = ExecutionLocation::Remote {
        provider_hostname: "remote.invalid".into(),
    };
    let mut unavailable = descriptor();
    unavailable.availability = Availability::Unavailable {
        reason: "fixture".into(),
    };
    let mut unsupported = descriptor();
    unsupported.supported = vec![DecisionId::parse("timetug.unrelated.v1").unwrap()];
    let cases = [
        (remote, true),
        (unavailable, true),
        (unsupported, true),
        (descriptor(), false), // inference switched off
    ];
    for (descriptor, enabled) in cases {
        let fake = Fake::new(descriptor, chose("same"));
        let legacy = FakeEngineGenerator::new(Some("same"));
        let h = run(
            &fake,
            2,
            Some(legacy.clone() as Arc<dyn TextGenerator>),
            enabled,
        )
        .await;
        h.engine.send(EngineCommand::Refresh).await;
        h.settle().await;
        assert_eq!(fake.requests.get(), 0);
        assert!(fake.evidence.get().is_empty());
        assert_eq!(legacy.calls.get(), 0, "no legacy fallback");
        assert_eq!(h.engine.current_state().events.len(), 2);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn legacy_mode_is_unchanged_by_the_typed_route() {
    let legacy = FakeEngineGenerator::new(Some("same"));
    let h = EngineHarness::with(HarnessOptions {
        accounts: look_alikes(2),
        text_generator: Some(legacy.clone() as Arc<dyn TextGenerator>),
        inference_enabled: true,
        ..HarnessOptions::default()
    })
    .await;
    h.engine.send(EngineCommand::Start).await;
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(legacy.calls.get(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn refresh_and_clock_ticks_do_not_wait_for_a_suspended_provider() {
    let gate = Arc::new(Gate::new());
    let fake = Fake::gated(chose("same"), &gate);
    let h = run(&fake, 2, None, true).await;
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    assert_eq!(fake.requests.get(), 1);
    // The provider is suspended; a refresh and a clock tick still complete and publish.
    let before = h.engine.current_state().revision;
    h.engine.send(EngineCommand::Refresh).await;
    h.clock.advance(10.0).await;
    let during = h.engine.current_state();
    assert!(during.revision > before);
    assert_eq!(during.events.len(), 2);
    assert_eq!(
        fake.requests.get(),
        1,
        "the one resolution is joined, not duplicated"
    );
    // Releasing the provider lets the verdict through the same worker.
    gate.open().await;
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(fake.requests.get(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_manual_unmerge_still_wins_over_a_cached_same_verdict() {
    let fake = Fake::new(descriptor(), chose("same"));
    let h = run(&fake, 2, None, true).await;
    let merged = h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    h.engine
        .send(EngineCommand::Unmerge(merged.events[0].clone()))
        .await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    h.engine.send(EngineCommand::Refresh).await;
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert_eq!(fake.requests.get(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_existing_pass_bounds_limit_requests_per_round() {
    // 25 look-alikes make 300 pairs; ten passes of twenty judge at most 200 in one round.
    let fake = Fake::new(descriptor(), chose("different"));
    let h = run(&fake, 25, None, true).await;
    h.wait_until("a full round", || fake.requests.get() >= 200)
        .await;
    h.settle().await;
    let calls = fake.requests.get();
    assert!((200..=220).contains(&calls), "{calls}");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_suspended_provider_times_out_on_the_engine_clock_as_a_non_vote() {
    let gate = Arc::new(Gate::new());
    let fake = Fake::gated(chose("same"), &gate);
    let h = run(&fake, 2, None, true).await;
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    h.clock.advance(31.0).await;
    // The clock sleep the provider's deadline waits on is not an engine wake, so `settle` would not balance.
    h.wait_until("the resolution ends", || h.engine.activity().is_idle())
        .await;
    // The late answer finds no request waiting for it; nothing merges.
    gate.open().await;
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert!(!h.dedup_file().exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_thirty_second_budget_follows_the_engine_clock_across_requests() {
    // Three look-alikes make three pairs in one pass. The first answer takes 31 engine seconds, so the pass's budget
    // is spent: the other two pairs must not be sent under it (no wall time passes in this test at all).
    let fake = Fake::new(descriptor(), chose("different"));
    let h = run(&fake, 3, None, true).await;
    fake.advance_once.set(Some((h.clock.clone(), 31.0)));
    h.engine.send(EngineCommand::Refresh).await;
    h.wait_until("the first request", || fake.requests.get() >= 1)
        .await;
    h.wait_until("the resolution ends", || h.engine.activity().is_idle())
        .await;
    assert_eq!(fake.requests.get(), 1, "the expired budget stops the pass");
    assert!(!h.dedup_file().exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn paused_runtime_time_alone_does_not_spend_the_budget() {
    // Regression guard: only the engine clock moves the budget, not the tokio clock the tests pause.
    let gate = Arc::new(Gate::new());
    let fake = Fake::gated(chose("same"), &gate);
    let h = run(&fake, 2, None, true).await;
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    tokio::time::advance(std::time::Duration::from_secs(120)).await;
    assert!(!h.engine.activity().is_idle(), "still waiting on the host");
    gate.open().await;
    h.wait_for_state(|s| s.events.len() == 1).await;
}
