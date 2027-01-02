//! Phase B task 3 of Shared #135: the typed same-appointment route feeds the existing bounded resolution worker.
//! The provider is a scripted fake; "suspended" work waits on a gate, never on a sleep.

use std::collections::BTreeMap;
use std::sync::Arc;

use calendar_core::model::CalendarEvent;
use inference_connectors::{
    Availability, BoxFuture, ChoiceId, DecisionId, DecisionOutcome, DecisionProvider,
    DecisionRequest, ExecutionLocation, FailureReason, ProviderDescriptor, ProviderIdentity,
    RequestControl,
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
    /// A cooperative host keeps the control for its own background work and stops that work when told; a
    /// non-cooperative one never looks. (The registry drops the provider future on cancellation, so a signal inside
    /// that future is never seen: only a kept control can observe it.)
    cooperative: LockedBox<bool>,
    saw_cancel: Arc<LockedBox<bool>>,
    in_flight: LockedBox<usize>,
    max_in_flight: LockedBox<usize>,
    /// The control of the latest request, which a host that kept it could still observe after the request ended.
    control: LockedBox<Option<Arc<dyn RequestControl>>>,
}

/// Counts a request as outstanding until its future is dropped or finished.
struct InFlight<'a>(&'a Fake);

impl<'a> InFlight<'a> {
    fn begin(fake: &'a Fake) -> Self {
        fake.in_flight.mutate(|n| *n += 1);
        let now = fake.in_flight.get();
        fake.max_in_flight.mutate(|max| *max = (*max).max(now));
        InFlight(fake)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.mutate(|n| *n -= 1);
    }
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
            cooperative: LockedBox::new(false),
            saw_cancel: Arc::new(LockedBox::new(false)),
            in_flight: LockedBox::new(0),
            max_in_flight: LockedBox::new(0),
            control: LockedBox::new(None),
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
            cooperative: LockedBox::new(false),
            saw_cancel: Arc::new(LockedBox::new(false)),
            in_flight: LockedBox::new(0),
            max_in_flight: LockedBox::new(0),
            control: LockedBox::new(None),
        })
    }

    fn registration(self: &Arc<Self>) -> Registration {
        Registration {
            provider: self.clone(),
            dispatch: None,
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
        let control = request.policy.control.clone();
        self.control.set(Some(control.clone()));
        if self.cooperative.get() {
            let seen = self.saw_cancel.clone();
            let kept = control.clone();
            tokio::spawn(async move {
                kept.cancelled().await;
                seen.set(true);
            });
        }
        let in_flight = InFlight::begin(self);
        Box::pin(async move {
            let _in_flight = in_flight;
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
async fn exact_lessons_override_typed_decisions_and_forgetting_clears_lesson_and_verdict() {
    use timetug_core::model::merge_types::MergeProvenance;

    let fake = Fake::new(descriptor(), chose("same"));
    let h = run(&fake, 2, None, false).await;
    h.wait_for_state(|s| s.events.len() == 2).await;
    let events = h.engine.current_state().events;
    h.engine
        .send(EngineCommand::Merge(events[0].clone(), events[1].clone()))
        .await;
    h.settle().await;
    let merged = h.engine.current_state();
    assert_eq!(merged.events.len(), 1);
    assert_eq!(
        merged.events[0].merge_provenance,
        Some(MergeProvenance::UserConfirmed)
    );
    assert_eq!(
        fake.requests.get(),
        0,
        "the exact Same lesson decided without a model request"
    );

    // Turning inference on keeps the exact correction and sends nothing.
    h.engine.send(set_inference(true)).await;
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 1);
    assert_eq!(fake.requests.get(), 0);

    // Forgetting clears the lesson and cached verdicts, so the provider is asked and decides again.
    h.engine.send(EngineCommand::ForgetCorrections).await;
    h.wait_until("the provider after forget", || fake.requests.get() == 1)
        .await;
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(fake.requests.get(), 1);

    // A Different correction from unmerge wins over that cached Same verdict and asks nothing new.
    let merged = h.engine.current_state().events[0].clone();
    h.engine.send(EngineCommand::Unmerge(merged)).await;
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    h.engine.send(EngineCommand::Refresh).await;
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert_eq!(
        fake.requests.get(),
        1,
        "the cached Same verdict neither merged nor was asked again"
    );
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

/// Drives a future once without waiting: whether it is already complete.
fn is_ready(future: BoxFuture<'_, ()>) -> bool {
    use std::task::{Context, Poll, Waker};
    let mut future = future;
    matches!(
        future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(())
    )
}

async fn suspended(cooperative: bool) -> (Arc<Fake>, Arc<Gate>, EngineHarness) {
    let gate = Arc::new(Gate::new());
    let fake = Fake::gated(chose("same"), &gate);
    fake.cooperative.set(cooperative);
    let h = run(&fake, 2, None, true).await;
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    (fake, gate, h)
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn stop_signals_a_cooperative_host_and_discards_its_late_answer() {
    let (fake, gate, h) = suspended(true).await;
    h.engine.send(EngineCommand::Stop).await;
    h.wait_until("the host to be told", || fake.saw_cancel.get())
        .await;
    h.wait_until("no request outstanding", || fake.in_flight.get() == 0)
        .await;
    let revision = h.engine.current_state().revision;
    gate.open().await;
    gate.open().await; // repeated completion is harmless
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    assert_eq!(h.engine.current_state().revision, revision);
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert!(!h.dedup_file().exists());
    assert_eq!(fake.requests.get(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn stop_does_not_wait_for_a_host_that_ignores_cancellation() {
    let (fake, gate, h) = suspended(false).await;
    h.engine.send(EngineCommand::Stop).await;
    // The gate is never opened: the wait ends because the engine stopped waiting, not because the host answered.
    h.wait_until("no request outstanding", || fake.in_flight.get() == 0)
        .await;
    assert!(gate.is_waiting_now());
    assert!(!h.dedup_file().exists());
    assert_eq!(h.engine.current_state().events.len(), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn dropping_the_engine_ends_the_wait_and_signals_the_host() {
    let (fake, gate, h) = suspended(false).await;
    let control = fake.control.get().unwrap();
    assert!(!is_ready(control.cancelled()));
    let directory = h.dedup_file();
    // Nothing else (the suspended resolution task above all) keeps the engine alive.
    assert_eq!(Arc::strong_count(&h.engine), 1);
    drop(h);
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fake.in_flight.get(), 0, "the request was dropped");
    assert!(
        is_ready(control.cancelled()),
        "the host that kept the control is told"
    );
    gate.open().await; // completion after the engine is gone
    gate.open().await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(!directory.exists());
    assert_eq!(fake.requests.get(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_timeout_signals_the_host_and_ignores_its_late_answer() {
    let (fake, gate, h) = suspended(true).await;
    h.clock.advance(31.0).await;
    h.wait_until("the host to be told", || fake.saw_cancel.get())
        .await;
    h.wait_until("no request outstanding", || fake.in_flight.get() == 0)
        .await;
    gate.open().await;
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert!(!h.dedup_file().exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn turning_inference_off_signals_the_host_and_discards_its_late_answer() {
    let (fake, gate, h) = suspended(true).await;
    let engine = h.engine.clone();
    let turn_off = tokio::spawn(async move {
        engine
            .send(EngineCommand::ApplySettings(Box::new(|s| {
                s.inference_enabled = false;
            })))
            .await;
    });
    h.wait_until("the host to be told", || fake.saw_cancel.get())
        .await;
    turn_off.await.unwrap();
    gate.open().await;
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert!(!h.dedup_file().exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_engines_own_live_switch_stops_a_pass_that_nothing_cancelled() {
    use std::sync::atomic::Ordering;
    let gate = Arc::new(Gate::new());
    let fake = Fake::gated(chose("same"), &gate);
    let h = run(&fake, 3, None, true).await; // three look-alikes: three pairs to judge
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    assert_eq!(fake.requests.get(), 1);
    // The switch the adjudicator reads, written directly: not `set_inference`, so the store neither cancels the task
    // nor learns of it. Only the recheck of that very Arc can stop what follows (a different Arc, or no recheck after
    // the answer, would merge the `same` answer and send the next pairs).
    assert!(h.engine.inference_flag().load(Ordering::SeqCst));
    h.engine.inference_flag().store(false, Ordering::SeqCst);
    gate.open().await;
    gate.open().await;
    gate.open().await;
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    h.settle().await;
    assert_eq!(fake.requests.get(), 1, "no request after the switch");
    assert_eq!(h.engine.current_state().events.len(), 3, "no vote merged");
    assert!(!h.dedup_file().exists(), "nothing persisted");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_commands_write_the_same_flag_the_adjudicator_reads() {
    use std::sync::atomic::Ordering;
    let fake = Fake::new(descriptor(), chose("different"));
    let h = run(&fake, 2, None, true).await;
    assert!(h.engine.inference_flag().load(Ordering::SeqCst));
    h.engine.send(set_inference(false)).await;
    assert!(!h.engine.inference_flag().load(Ordering::SeqCst));
    h.engine.send(set_inference(true)).await;
    assert!(h.engine.inference_flag().load(Ordering::SeqCst));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn at_most_one_host_request_is_outstanding() {
    let fake = Fake::new(descriptor(), chose("different"));
    let h = run(&fake, 25, None, true).await;
    h.wait_until("a full round", || fake.requests.get() >= 200)
        .await;
    h.settle().await;
    assert_eq!(fake.max_in_flight.get(), 1);
    assert_eq!(fake.in_flight.get(), 0);
}

fn set_inference(enabled: bool) -> EngineCommand {
    EngineCommand::ApplySettings(Box::new(move |s| s.inference_enabled = enabled))
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn initially_disabled_registration_survives_enable() {
    let fake = Fake::new(descriptor(), chose("same"));
    let h = run(&fake, 2, None, false).await;
    h.settle().await;
    assert_eq!(fake.requests.get(), 0);
    assert!(!h.dedup_file().exists());
    h.engine.send(set_inference(true)).await;
    h.wait_for_state(|s| s.events.len() == 1).await;
    assert_eq!(fake.requests.get(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn off_then_on_before_the_cancelled_round_ends_starts_a_fresh_typed_round() {
    let (fake, gate, h) = suspended(true).await;
    assert_eq!(fake.requests.get(), 1);
    // Both commands land before the cancelled round has run again (one thread, no await between them). They join the
    // fresh round, which waits at the gate, so the checks and the release run alongside.
    tokio::join!(
        h.engine.send(set_inference(false)),
        h.engine.send(set_inference(true)),
        async {
            h.wait_until("a fresh round asks the host again", || {
                fake.requests.get() == 2
            })
            .await;
            assert_eq!(fake.max_in_flight.get(), 1, "never two rounds at once");
            gate.open().await;
        }
    );
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    assert_eq!(fake.max_in_flight.get(), 1);
}

/// Answers `same`, but only once its gate opens, and never notices a cancellation: a registry whose cancel arrives
/// late, so the cancelled round is still inside its request when the fresh one starts.
struct LateToCancel {
    gate: Arc<Gate>,
    requests: LockedBox<usize>,
    in_flight: LockedBox<usize>,
    max_in_flight: LockedBox<usize>,
}

#[async_trait::async_trait]
impl crate::inference::same_appointment::worker::Dispatch for Arc<LateToCancel> {
    async fn decide(
        &self,
        _provider_id: &str,
        _request: &DecisionRequest,
    ) -> Result<DecisionOutcome, inference_connectors::RequestError> {
        self.requests.mutate(|n| *n += 1);
        self.in_flight.mutate(|n| *n += 1);
        let now = self.in_flight.get();
        self.max_in_flight.mutate(|max| *max = (*max).max(now));
        self.gate.wait().await;
        self.in_flight.mutate(|n| *n -= 1);
        Ok(chose("same"))
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn off_then_on_waits_for_a_typed_round_that_is_still_inside_its_request() {
    let gate = Arc::new(Gate::new());
    let late = Arc::new(LateToCancel {
        gate: gate.clone(),
        requests: LockedBox::new(0),
        in_flight: LockedBox::new(0),
        max_in_flight: LockedBox::new(0),
    });
    let fake = Fake::new(descriptor(), chose("same"));
    let mut registration = fake.registration();
    registration.dispatch = Some(Box::new(late.clone()));
    let h = EngineHarness::with(HarnessOptions {
        accounts: look_alikes(2),
        typed: Some(registration),
        inference_enabled: true,
        ..HarnessOptions::default()
    })
    .await;
    h.engine.send(EngineCommand::Start).await;
    h.wait_until("the suspended request", || late.requests.get() == 1)
        .await;
    // The commands join the round, which waits at the gate: release it alongside.
    tokio::join!(
        h.engine.send(set_inference(false)),
        h.engine.send(set_inference(true)),
        gate.open()
    );
    // The first answer belongs to a cancelled round and is discarded; the fresh round, which began only after that
    // one ended, asks again and merges.
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    assert_eq!(late.requests.get(), 2);
    assert_eq!(late.max_in_flight.get(), 1, "never two rounds at once");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn off_then_on_before_the_cancelled_round_ends_starts_a_fresh_legacy_round() {
    let gate = Arc::new(Gate::new());
    let legacy = FakeEngineGenerator::new(Some("same"));
    legacy.generate_gate.set(Some(gate.clone()));
    let h = EngineHarness::with(HarnessOptions {
        accounts: look_alikes(2),
        text_generator: Some(legacy.clone() as Arc<dyn TextGenerator>),
        inference_enabled: true,
        ..HarnessOptions::default()
    })
    .await;
    h.engine.send(EngineCommand::Start).await;
    h.wait_until("the suspended legacy call", || legacy.calls.get() == 1)
        .await;
    // The commands join the round, which waits at the gate: release it alongside.
    tokio::join!(
        h.engine.send(set_inference(false)),
        h.engine.send(set_inference(true)),
        gate.open()
    );
    // The first answer belongs to a discarded generation; the fresh round asks again and merges.
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    assert_eq!(legacy.calls.get(), 2);
}

// --- The adjudicator's own guards, through the dispatch seam -------------------------------------------------------
//
// The registry never hands back an answer that raced a cancellation, so the guards in `judge` cannot be reached
// through it. These tests dispatch through a stand-in that does (as a cancel from another thread landing just after
// the registry's last check would).

mod judge_guards {
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use inference_connectors::{DecisionOutcome, DecisionRequest, RequestError};
    use timetug_core::dedup::adjudication::{
        AdjudicationEvent, AdjudicationRequest, DuplicateAdjudicator, VerdictAnswer,
    };

    use super::{Fake, chose, descriptor};
    use crate::accounts::cancellation::{CancelToken, current_token, run_in_task};
    use crate::inference::same_appointment::request;
    use crate::inference::same_appointment::worker::{Dispatch, TypedAdjudicator};
    use crate::tests::support::engine_harness::EngineHarness;
    use crate::tests::support::{LockedBox, ManualClock};

    /// Answers `same` to every request; cancels the running task during its `cancel_on`th request (1-based).
    struct LateAnswer {
        cancel_on: usize,
        seen: LockedBox<usize>,
        deadlines: LockedBox<Vec<std::time::Instant>>,
        wall_pause: Duration,
    }

    impl LateAnswer {
        fn new(cancel_on: usize) -> Arc<LateAnswer> {
            Arc::new(LateAnswer {
                cancel_on,
                seen: LockedBox::new(0),
                deadlines: LockedBox::new(Vec::new()),
                wall_pause: Duration::ZERO,
            })
        }
    }

    #[async_trait]
    impl Dispatch for Arc<LateAnswer> {
        async fn decide(
            &self,
            _provider_id: &str,
            request: &DecisionRequest,
        ) -> Result<DecisionOutcome, RequestError> {
            let number = self.seen.mutate(|n| {
                *n += 1;
                *n
            });
            self.deadlines
                .mutate(|all| all.push(request.policy.deadline));
            std::thread::sleep(self.wall_pause);
            if number == self.cancel_on {
                current_token().expect("judged inside a task").cancel();
            }
            Ok(chose("same"))
        }
    }

    pub(super) fn pair(id: &str) -> AdjudicationRequest {
        let event = |title: &str| AdjudicationEvent {
            title: title.into(),
            start: EngineHarness::epoch(),
            end: EngineHarness::epoch(),
            location: None,
            notes: None,
            attendee_names: Vec::new(),
            calendar_title: None,
        };
        AdjudicationRequest::new(id, event("one"), event("two"), Vec::new())
    }

    fn pairs(count: usize) -> Vec<AdjudicationRequest> {
        (1..=count).map(|n| pair(&format!("p{n}"))).collect()
    }

    fn adjudicator(dispatch: &Arc<LateAnswer>, clock: &Arc<ManualClock>) -> TypedAdjudicator {
        let provider = Fake::new(descriptor(), chose("same"));
        TypedAdjudicator::with_dispatch(
            Box::new(dispatch.clone()),
            provider,
            request,
            clock.clone(),
        )
    }

    fn clock() -> Arc<ManualClock> {
        Arc::new(ManualClock::new(EngineHarness::epoch()))
    }

    /// Delivers its answer after the manual clock moved by `seconds` since the pass began.
    struct AtLimit(Arc<ManualClock>, f64, Arc<LockedBox<usize>>);

    #[async_trait]
    impl Dispatch for AtLimit {
        async fn decide(
            &self,
            _: &str,
            _: &DecisionRequest,
        ) -> Result<DecisionOutcome, RequestError> {
            self.2.mutate(|n| *n += 1);
            self.0.advance(self.1).await;
            Ok(chose("same"))
        }
    }

    fn at_limit(seconds: f64, c: &Arc<ManualClock>) -> TypedAdjudicator {
        TypedAdjudicator::with_dispatch(
            Box::new(AtLimit(c.clone(), seconds, Arc::new(LockedBox::new(0)))),
            Fake::new(descriptor(), chose("same")),
            request,
            c.clone(),
        )
    }

    #[tokio::test]
    async fn answer_at_deadline_is_not_a_vote() {
        let c = clock();
        assert!(at_limit(30.0, &c).judge(&pairs(1)).await.is_empty());
    }

    #[tokio::test]
    async fn an_answer_just_before_the_deadline_is_a_vote() {
        let c = clock();
        assert_eq!(at_limit(29.0, &c).judge(&pairs(1)).await.len(), 1);
    }

    #[tokio::test]
    async fn one_budget_covers_all_pairs_and_the_late_one_is_dropped_but_earlier_votes_stay() {
        // Each answer takes 10 s of the one shared budget: the third lands exactly at 30 s and does not count, and the
        // fourth is never sent.
        let c = clock();
        let verdicts = at_limit(10.0, &c).judge(&pairs(4)).await;
        assert_eq!(verdicts.len(), 2);
    }

    #[tokio::test]
    async fn an_expired_budget_sends_nothing_further() {
        // Expiry is observed before dispatch: after the first answer consumed the whole budget, no second request.
        let c = clock();
        let calls = Arc::new(LockedBox::new(0));
        let a = TypedAdjudicator::with_dispatch(
            Box::new(AtLimit(c.clone(), 31.0, calls.clone())),
            Fake::new(descriptor(), chose("same")),
            request,
            c.clone(),
        );
        assert!(a.judge(&pairs(3)).await.is_empty());
        assert_eq!(calls.get(), 1);
    }

    #[tokio::test]
    async fn without_a_cancellation_every_answer_is_a_verdict() {
        let late = LateAnswer::new(usize::MAX);
        let verdicts = run_in_task(
            CancelToken::new(),
            adjudicator(&late, &clock()).judge(&pairs(3)),
        )
        .await;
        assert_eq!(late.seen.get(), 3);
        assert_eq!(verdicts.len(), 3);
        assert!(verdicts.iter().all(|v| v.answer == VerdictAnswer::Same));
    }

    #[tokio::test]
    async fn an_answer_that_lands_after_the_task_was_cancelled_is_discarded() {
        let late = LateAnswer::new(1);
        let verdicts = run_in_task(
            CancelToken::new(),
            adjudicator(&late, &clock()).judge(&pairs(1)),
        )
        .await;
        assert_eq!(late.seen.get(), 1, "the answer did arrive");
        assert!(verdicts.is_empty(), "but it counts for nothing");
    }

    #[tokio::test]
    async fn after_a_cancellation_no_further_request_is_sent_and_earlier_verdicts_are_dropped() {
        let late = LateAnswer::new(2);
        let verdicts = run_in_task(
            CancelToken::new(),
            adjudicator(&late, &clock()).judge(&pairs(4)),
        )
        .await;
        assert_eq!(late.seen.get(), 2, "the third and fourth are never sent");
        assert!(verdicts.is_empty(), "the whole pass is invalidated");
    }

    /// Answers `same`; switches the engine's inference flag off (and does not cancel the task) during its
    /// `off_on`th request. This is the gap between the engine's switch and the store cancelling the pass's task.
    struct SwitchOff {
        off_on: usize,
        flag: Arc<std::sync::atomic::AtomicBool>,
        seen: LockedBox<usize>,
    }

    #[async_trait]
    impl Dispatch for Arc<SwitchOff> {
        async fn decide(
            &self,
            _: &str,
            _: &DecisionRequest,
        ) -> Result<DecisionOutcome, RequestError> {
            let number = self.seen.mutate(|n| {
                *n += 1;
                *n
            });
            if number == self.off_on {
                self.flag.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(chose("same"))
        }
    }

    fn switchable(
        off_on: usize,
        enabled: bool,
    ) -> (Arc<SwitchOff>, TypedAdjudicator, Arc<ManualClock>) {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(enabled));
        let dispatch = Arc::new(SwitchOff {
            off_on,
            flag: flag.clone(),
            seen: LockedBox::new(0),
        });
        let c = clock();
        let a = TypedAdjudicator::with_dispatch(
            Box::new(dispatch.clone()),
            Fake::new(descriptor(), chose("same")),
            request,
            c.clone(),
        )
        .with_enabled(flag);
        (dispatch, a, c)
    }

    #[tokio::test]
    async fn a_pass_that_starts_switched_off_reads_no_evidence_and_sends_nothing() {
        let (dispatch, a, _c) = switchable(usize::MAX, false);
        let verdicts = run_in_task(CancelToken::new(), a.judge(&pairs(2))).await;
        assert_eq!(dispatch.seen.get(), 0);
        assert!(verdicts.is_empty());
    }

    #[tokio::test]
    async fn switched_off_before_the_task_is_cancelled_sends_nothing_further_and_drops_every_answer()
     {
        // The task token is never cancelled: only the live flag knows. Request 1 is answered, then the flag goes off
        // while request 2 is in flight; request 3 and 4 are never built or sent, and no answer counts.
        let (dispatch, a, _c) = switchable(2, true);
        let verdicts = run_in_task(CancelToken::new(), a.judge(&pairs(4))).await;
        assert_eq!(dispatch.seen.get(), 2, "nothing is sent after the switch");
        assert!(verdicts.is_empty(), "the whole pass is invalidated");
    }

    #[tokio::test]
    async fn a_cancelled_task_sends_nothing() {
        let late = LateAnswer::new(usize::MAX);
        let token = CancelToken::new();
        token.cancel();
        let verdicts = run_in_task(token, adjudicator(&late, &clock()).judge(&pairs(2))).await;
        assert_eq!(late.seen.get(), 0);
        assert!(verdicts.is_empty());
    }

    /// Answers `same`, but under another model than the one the pass started with.
    struct OtherModel;

    #[async_trait]
    impl Dispatch for OtherModel {
        async fn decide(
            &self,
            _provider_id: &str,
            _request: &DecisionRequest,
        ) -> Result<DecisionOutcome, RequestError> {
            Ok(DecisionOutcome::Chosen {
                choice: inference_connectors::ChoiceId("same".into()),
                provider: inference_connectors::ProviderIdentity {
                    provider_id: "fixture".into(),
                    model_id: "another-model".into(),
                },
            })
        }
    }

    #[tokio::test]
    async fn an_answer_given_under_another_identity_than_the_pass_started_with_is_not_a_vote() {
        let provider = Fake::new(descriptor(), chose("same"));
        let adjudicator =
            TypedAdjudicator::with_dispatch(Box::new(OtherModel), provider, request, clock());
        assert!(adjudicator.judge(&pairs(2)).await.is_empty());
    }

    #[tokio::test]
    async fn real_time_passing_while_the_engine_clock_is_still_does_not_move_the_budget() {
        // Each request really takes 40 ms; the engine clock never moves. The budget is the engine clock's, so every
        // request is sent, all under one and the same deadline (fixed when the pass began, never re-read).
        let mut late = Arc::try_unwrap(LateAnswer::new(usize::MAX)).ok().unwrap();
        late.wall_pause = Duration::from_millis(40);
        let late = Arc::new(late);
        let verdicts = adjudicator(&late, &clock()).judge(&pairs(4)).await;
        assert_eq!(
            verdicts.len(),
            4,
            "no request was refused for real elapsed time"
        );
        let deadlines = late.deadlines.get();
        assert_eq!(deadlines.len(), 4);
        assert!(
            deadlines.windows(2).all(|w| w[0] == w[1]),
            "the deadline did not follow real time: {deadlines:?}"
        );
    }
}

// --- Legacy rounds: what protects the engine from an answer that arrives after stop or after switching off ----------
//
// The legacy generator is not told about cancellation, so its answer can arrive late. Nothing in `run_resolution`
// filters it by the task's token: the store drops it (switched off bumps its generation) or the engine does (`apply`
// and `persist_dedup` do nothing after `stop`).

async fn gated_legacy_round() -> (Arc<FakeEngineGenerator>, Arc<Gate>, EngineHarness) {
    let gate = Arc::new(Gate::new());
    let legacy = FakeEngineGenerator::new(Some("same"));
    legacy.generate_gate.set(Some(gate.clone()));
    let h = EngineHarness::with(HarnessOptions {
        accounts: look_alikes(2),
        text_generator: Some(legacy.clone() as Arc<dyn TextGenerator>),
        inference_enabled: true,
        ..HarnessOptions::default()
    })
    .await;
    h.engine.send(EngineCommand::Start).await;
    h.wait_until("the suspended legacy call", || legacy.calls.get() == 1)
        .await;
    (legacy, gate, h)
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_legacy_answer_that_arrives_after_stop_is_not_applied_or_saved() {
    let (legacy, gate, h) = gated_legacy_round().await;
    h.engine.send(EngineCommand::Stop).await;
    let revision = h.engine.current_state().revision;
    gate.open().await;
    // `stop` already marks the activity idle, so wait for the generator's answer and let the round run on.
    h.wait_until("the late answer", || legacy.answered.get() == 1)
        .await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(h.engine.current_state().revision, revision);
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert!(!h.dedup_file().exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_legacy_answer_that_arrives_after_inference_was_switched_off_is_discarded() {
    let (legacy, gate, h) = gated_legacy_round().await;
    // Off joins the round, which waits at the gate: release it alongside.
    tokio::join!(h.engine.send(set_inference(false)), gate.open());
    h.wait_until("idle", || h.engine.activity().is_idle()).await;
    assert_eq!(legacy.calls.get(), 1);
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert!(!h.dedup_file().exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn dropping_the_engine_in_the_middle_of_a_legacy_round_ends_it_and_saves_nothing() {
    // Documented change: a legacy round no longer keeps the engine alive until it finishes (see `resolve_pending`).
    let (legacy, gate, h) = gated_legacy_round().await;
    let file = h.dedup_file();
    assert_eq!(Arc::strong_count(&h.engine), 1);
    drop(h);
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    gate.open().await;
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert_eq!(legacy.calls.get(), 1);
    assert!(!file.exists());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_refresh_during_a_replacement_round_joins_it_instead_of_starting_another() {
    let (fake, gate, h) = suspended(true).await;
    // Round two replaces the cancelled round one and waits at the gate; the retiring round ends meanwhile and must
    // not clear round two's slot.
    let engine = h.engine.clone();
    let toggle = tokio::spawn(async move {
        engine.send(set_inference(false)).await;
    });
    let engine = h.engine.clone();
    let back_on = tokio::spawn(async move {
        engine.send(set_inference(true)).await;
    });
    h.wait_until("round two asks the host", || fake.requests.get() == 2)
        .await;
    h.engine.send(EngineCommand::Refresh).await;
    assert!(
        h.engine.activity().summary().contains("resolution=1"),
        "one resolution task: {}",
        h.engine.activity().summary()
    );
    gate.open().await;
    toggle.await.unwrap();
    back_on.await.unwrap();
}

// --- Phase B task 5: generation and cache isolation ----------------------------------------------------------------

mod isolation {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use inference_connectors::{
        Availability, BoxFuture, DecisionOutcome, DecisionProvider, DecisionRequest,
        ExecutionLocation, ProviderDescriptor, ProviderIdentity,
    };

    use super::{descriptor, look_alikes};
    use crate::command::EngineCommand;
    use crate::inference::same_appointment::worker::Registration;
    use crate::inference::text_generator::TextGenerator;
    use crate::tests::support::LockedBox;
    use crate::tests::support::engine_harness::{
        EngineHarness, FakeEngineGenerator, HarnessOptions,
    };

    type Hook = Arc<dyn Fn(&Switch, usize) + Send + Sync>;

    /// A provider whose configuration (identity, locality) a test changes while the engine runs. It answers `same`
    /// under whatever identity the registry dispatched to (read before the hook runs).
    pub(super) struct Switch {
        pub(super) descriptor: LockedBox<ProviderDescriptor>,
        pub(super) requests: LockedBox<usize>,
        pub(super) on_request: LockedBox<Option<Hook>>,
    }

    impl Switch {
        pub(super) fn new(provider: &str, model: &str) -> Arc<Switch> {
            Arc::new(Switch {
                descriptor: LockedBox::new(descriptor_for(provider, model)),
                requests: LockedBox::new(0),
                on_request: LockedBox::new(None),
            })
        }

        pub(super) fn registration(self: &Arc<Self>) -> Registration {
            Registration {
                provider: self.clone(),
                dispatch: None,
            }
        }

        pub(super) fn model(&self, model: &str) {
            self.descriptor
                .mutate(|d| d.identity.model_id = model.into());
        }
    }

    impl DecisionProvider for Switch {
        fn descriptor(&self) -> ProviderDescriptor {
            self.descriptor.get()
        }

        fn decide<'a>(&'a self, _request: &'a DecisionRequest) -> BoxFuture<'a, DecisionOutcome> {
            let number = self.requests.mutate(|n| {
                *n += 1;
                *n
            });
            let answering = self.descriptor.get().identity;
            if let Some(hook) = self.on_request.get() {
                hook(self, number);
            }
            Box::pin(std::future::ready(DecisionOutcome::Chosen {
                choice: inference_connectors::ChoiceId("same".into()),
                provider: answering,
            }))
        }
    }

    pub(super) fn descriptor_for(provider: &str, model: &str) -> ProviderDescriptor {
        let mut d = descriptor();
        d.identity = ProviderIdentity {
            provider_id: provider.into(),
            model_id: model.into(),
        };
        d
    }

    async fn start(
        directory: Option<PathBuf>,
        typed: Option<Registration>,
        legacy: Option<Arc<dyn TextGenerator>>,
        accounts: usize,
    ) -> EngineHarness {
        start_after_build(directory, typed, legacy, accounts, || {}).await
    }

    /// `after_build` runs once the engine exists and before it starts.
    async fn start_after_build(
        directory: Option<PathBuf>,
        typed: Option<Registration>,
        legacy: Option<Arc<dyn TextGenerator>>,
        accounts: usize,
        after_build: impl FnOnce(),
    ) -> EngineHarness {
        let h = EngineHarness::with(HarnessOptions {
            accounts: look_alikes(accounts),
            directory,
            typed,
            text_generator: legacy,
            inference_enabled: true,
            ..HarnessOptions::default()
        })
        .await;
        after_build();
        h.engine.send(EngineCommand::Start).await;
        h.wait_for_state(|s| s.statuses.len() == accounts).await;
        h
    }

    /// The persisted verdict entries by key.
    fn entries(h: &EngineHarness) -> BTreeMap<String, serde_json::Value> {
        let text = std::fs::read_to_string(h.dedup_file()).unwrap();
        let state: serde_json::Value = serde_json::from_str(&text).unwrap();
        state["verdicts"]["entries"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    async fn finish(h: &EngineHarness) {
        h.wait_until("idle", || h.engine.activity().is_idle()).await;
        h.engine.send(EngineCommand::Stop).await;
    }

    /// One legacy engine's persisted verdict; the harness (and so the data directory) stays alive.
    async fn legacy_run() -> (EngineHarness, BTreeMap<String, serde_json::Value>) {
        let generator = FakeEngineGenerator::new(Some("same"));
        let h = start(None, None, Some(generator.clone()), 2).await;
        h.wait_for_state(|s| s.events.len() == 1).await;
        h.settle().await;
        assert_eq!(generator.calls.get(), 1);
        finish(&h).await;
        let saved = entries(&h);
        assert_eq!(saved.len(), 1);
        (h, saved)
    }

    #[test]
    fn ids_of_different_provider_and_model_splits_never_collide() {
        // "a:b" + "c" and "a" + "b:c" would read the same if the parts were only joined with a colon.
        let id = |provider: &str, model: &str| {
            let fake = Switch::new(provider, model);
            let adjudicator = fake
                .registration()
                .adjudicator(
                    crate::inference::same_appointment::request,
                    crate::clock::DecisionTimer::manual(test_clock()),
                )
                .unwrap();
            match adjudicator.availability() {
                timetug_core::dedup::adjudication::AdjudicatorAvailability::Available(info) => {
                    info.id
                }
                other => panic!("{other:?}"),
            }
        };
        assert_ne!(id("a:b", "c"), id("a", "b:c"));
        assert_ne!(id("a", "m"), id("b", "m"));
        assert_ne!(id("a", "m"), id("a", "n"));
        assert_eq!(id("a", "m"), id("a", "m"));
    }

    fn test_clock() -> Arc<dyn crate::clock::EngineClock> {
        Arc::new(crate::tests::support::ManualClock::new(
            EngineHarness::epoch(),
        ))
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_typed_engine_neither_reads_nor_changes_a_legacy_entry() {
        let (first, legacy_entries) = legacy_run().await;
        let fake = Switch::new("fixture", "synthetic");
        let h = start(
            Some(first.directory.clone()),
            Some(fake.registration()),
            None,
            2,
        )
        .await;
        h.wait_until("the typed request", || fake.requests.get() == 1)
            .await;
        h.wait_for_state(|s| s.events.len() == 1).await;
        h.settle().await;
        assert_eq!(
            fake.requests.get(),
            1,
            "the legacy verdict was not consumed"
        );
        finish(&h).await;
        let after = entries(&h);
        assert_eq!(after.len(), 2, "one typed entry was added");
        for (key, value) in &legacy_entries {
            assert_eq!(after.get(key), Some(value), "the legacy entry is untouched");
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_legacy_engine_neither_reads_nor_changes_a_typed_entry() {
        let fake = Switch::new("fixture", "synthetic");
        let first = start(None, Some(fake.registration()), None, 2).await;
        first.wait_for_state(|s| s.events.len() == 1).await;
        first.settle().await;
        finish(&first).await;
        let typed_entries = entries(&first);
        assert_eq!(typed_entries.len(), 1);

        let generator = FakeEngineGenerator::new(Some("same"));
        let h = start(
            Some(first.directory.clone()),
            None,
            Some(generator.clone()),
            2,
        )
        .await;
        h.wait_for_state(|s| s.events.len() == 1).await;
        h.settle().await;
        assert_eq!(
            generator.calls.get(),
            1,
            "the typed verdict was not consumed"
        );
        finish(&h).await;
        let after = entries(&h);
        assert_eq!(after.len(), 2);
        for (key, value) in &typed_entries {
            assert_eq!(after.get(key), Some(value), "the typed entry is untouched");
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_changed_model_or_provider_misses_the_cache_and_a_return_reuses_its_own_entry_only() {
        let a = Switch::new("fixture", "model-a");
        let first = start(None, Some(a.registration()), None, 2).await;
        first.wait_for_state(|s| s.events.len() == 1).await;
        first.settle().await;
        finish(&first).await;
        let a_entries = entries(&first);

        // Another model, then another provider: both ask again, each adds its own entry.
        for (provider, model) in [("fixture", "model-b"), ("other", "model-a")] {
            let fake = Switch::new(provider, model);
            let h = start(
                Some(first.directory.clone()),
                Some(fake.registration()),
                None,
                2,
            )
            .await;
            h.wait_for_state(|s| s.events.len() == 1).await;
            h.settle().await;
            assert_eq!(
                fake.requests.get(),
                1,
                "{provider}/{model} missed the cache"
            );
            finish(&h).await;
        }
        let all = entries(&first);
        assert_eq!(all.len(), 3);
        for (key, value) in &a_entries {
            assert_eq!(
                all.get(key),
                Some(value),
                "A's entry survived B and the other provider"
            );
        }

        // Back to A: its own, unexpired entry answers (identical inputs, identical configuration): no request.
        let again = Switch::new("fixture", "model-a");
        let h = start(
            Some(first.directory.clone()),
            Some(again.registration()),
            None,
            2,
        )
        .await;
        h.wait_for_state(|s| s.events.len() == 1).await;
        h.settle().await;
        assert_eq!(again.requests.get(), 0);
        finish(&h).await;
        assert_eq!(entries(&first).len(), 3, "nothing was rewritten or added");
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_changed_title_evidence_value_misses_the_cache_and_unchanged_input_reuses_it() {
        let original = look_alikes(2);
        let first_fake = Switch::new("fixture", "synthetic");
        let first = start(None, Some(first_fake.registration()), None, 2).await;
        first.wait_for_state(|s| s.events.len() == 1).await;
        first.settle().await;
        assert_eq!(first_fake.requests.get(), 1);
        finish(&first).await;
        let before = entries(&first);
        assert_eq!(before.len(), 1);

        let mut changed_accounts = original;
        changed_accounts.get_mut("c2").unwrap()[0].title = "Meeting a2 renamed".into();
        let changed = Switch::new("fixture", "synthetic");
        let second = EngineHarness::with(HarnessOptions {
            accounts: changed_accounts.clone(),
            directory: Some(first.directory.clone()),
            typed: Some(changed.registration()),
            inference_enabled: true,
            ..HarnessOptions::default()
        })
        .await;
        second.engine.send(EngineCommand::Start).await;
        second.wait_for_state(|s| s.statuses.len() == 2).await;
        second.wait_for_state(|s| s.events.len() == 1).await;
        second.settle().await;
        assert_eq!(
            changed.requests.get(),
            1,
            "changed title evidence misses the cache"
        );
        finish(&second).await;
        let after = entries(&second);
        assert_eq!(after.len(), 2);
        for (key, value) in &before {
            assert_eq!(after.get(key), Some(value), "the old entry is untouched");
        }

        let again_fake = Switch::new("fixture", "synthetic");
        let third = EngineHarness::with(HarnessOptions {
            accounts: changed_accounts,
            directory: Some(second.directory.clone()),
            typed: Some(again_fake.registration()),
            inference_enabled: true,
            ..HarnessOptions::default()
        })
        .await;
        third.engine.send(EngineCommand::Start).await;
        third.wait_for_state(|s| s.statuses.len() == 2).await;
        third.wait_for_state(|s| s.events.len() == 1).await;
        third.settle().await;
        assert_eq!(
            again_fake.requests.get(),
            0,
            "unchanged evidence reuses its entry"
        );
        finish(&third).await;
        assert_eq!(entries(&third).len(), 2);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_ineligible_provider_neither_reads_nor_writes_the_cache() {
        let fake = Switch::new("fixture", "synthetic");
        let first = start(None, Some(fake.registration()), None, 2).await;
        first.wait_for_state(|s| s.events.len() == 1).await;
        first.settle().await;
        finish(&first).await;
        let before = entries(&first);

        let remote = Switch::new("fixture", "synthetic");
        remote.descriptor.mutate(|d| {
            d.execution = ExecutionLocation::Remote {
                provider_hostname: "remote.invalid".into(),
            }
        });
        let h = start(
            Some(first.directory.clone()),
            Some(remote.registration()),
            None,
            2,
        )
        .await;
        h.settle().await;
        assert_eq!(remote.requests.get(), 0);
        assert_eq!(
            h.engine.current_state().events.len(),
            2,
            "the cached verdict was not read"
        );
        finish(&h).await;
        assert_eq!(entries(&first), before, "and nothing was written");

        let mut unavailable = descriptor_for("fixture", "synthetic");
        unavailable.availability = Availability::Unavailable {
            reason: "fixture".into(),
        };
        let down = Switch::new("fixture", "synthetic");
        down.descriptor.set(unavailable);
        let h = start(
            Some(first.directory.clone()),
            Some(down.registration()),
            None,
            2,
        )
        .await;
        h.settle().await;
        assert_eq!(h.engine.current_state().events.len(), 2);
        finish(&h).await;
        assert_eq!(entries(&first), before);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_provider_that_turned_remote_after_the_engine_was_built_does_not_have_its_cache_read()
    {
        let fake = Switch::new("fixture", "synthetic");
        let first = start(None, Some(fake.registration()), None, 2).await;
        first.wait_for_state(|s| s.events.len() == 1).await;
        first.settle().await;
        finish(&first).await;
        let before = entries(&first);

        let later = Switch::new("fixture", "synthetic");
        let flip = later.clone();
        let h = start_after_build(
            Some(first.directory.clone()),
            Some(later.registration()),
            None,
            2,
            move || {
                flip.descriptor.mutate(|d| {
                    d.execution = ExecutionLocation::Remote {
                        provider_hostname: "remote.invalid".into(),
                    }
                })
            },
        )
        .await;
        h.settle().await;
        assert_eq!(later.requests.get(), 0);
        assert_eq!(
            h.engine.current_state().events.len(),
            2,
            "its cached verdict was not applied"
        );
        finish(&h).await;
        assert_eq!(entries(&first), before);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_provider_that_turns_remote_mid_pass_gets_no_further_evidence_and_records_nothing() {
        let fake = Switch::new("fixture", "synthetic");
        fake.on_request.set(Some(Arc::new(|fake: &Switch, number| {
            if number == 1 {
                fake.descriptor.mutate(|d| {
                    d.execution = ExecutionLocation::Remote {
                        provider_hostname: "remote.invalid".into(),
                    }
                });
            }
        })));
        // Three look-alikes make three pairs in one pass.
        let h = start(None, Some(fake.registration()), None, 3).await;
        h.wait_until("the first request", || fake.requests.get() >= 1)
            .await;
        h.settle().await;
        assert_eq!(
            fake.requests.get(),
            1,
            "no evidence reached a provider that left the device"
        );
        assert!(
            !h.dedup_file().exists(),
            "no verdict of the stale pass was cached"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_model_switched_away_and_back_during_a_pass_does_not_get_the_other_models_answers_recorded()
     {
        let fake = Switch::new("fixture", "model-a");
        fake.on_request
            .set(Some(Arc::new(|fake: &Switch, number| match number {
                1 => fake.model("model-b"), // A answers request 1, then the model changes
                2 => fake.model("model-a"), // B answers request 2, then it is A again
                _ => {}
            })));
        let h = start(None, Some(fake.registration()), None, 3).await;
        h.wait_until("the first request", || fake.requests.get() >= 1)
            .await;
        h.settle().await;
        assert_eq!(
            fake.requests.get(),
            1,
            "the pass ended when the configuration changed"
        );
        assert!(!h.dedup_file().exists());
    }

    /// A provider that is `model-a` until its `flip_after`th descriptor read, then `model-b` for good. It answers
    /// `same` under the identity it has when asked, and records who answered.
    struct Flipper {
        reads: LockedBox<usize>,
        flip_after: usize,
        answered_by: LockedBox<Vec<String>>,
    }

    impl Flipper {
        fn model(&self) -> &'static str {
            if self.reads.get() > self.flip_after {
                "model-b"
            } else {
                "model-a"
            }
        }
    }

    impl DecisionProvider for Flipper {
        fn descriptor(&self) -> ProviderDescriptor {
            self.reads.mutate(|n| *n += 1);
            descriptor_for("fixture", self.model())
        }

        fn decide<'a>(&'a self, _request: &'a DecisionRequest) -> BoxFuture<'a, DecisionOutcome> {
            let model = self.model();
            self.answered_by.mutate(|all| all.push(model.into()));
            Box::pin(std::future::ready(DecisionOutcome::Chosen {
                choice: inference_connectors::ChoiceId("same".into()),
                provider: descriptor_for("fixture", model).identity,
            }))
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_model_that_changes_between_the_snapshot_and_the_pass_is_never_recorded_under_the_old_models_key()
     {
        for flip_after in 1..=20 {
            let flipper = Arc::new(Flipper {
                reads: LockedBox::new(0),
                flip_after,
                answered_by: LockedBox::new(Vec::new()),
            });
            let h = start(
                None,
                Some(Registration {
                    provider: flipper.clone(),
                    dispatch: None,
                }),
                None,
                2,
            )
            .await;
            h.settle().await;
            finish(&h).await;
            let answered = flipper.answered_by.get();

            // A later engine on model-a may reuse a verdict only if model-a itself gave it.
            let again = Switch::new("fixture", "model-a");
            let second = start(
                Some(h.directory.clone()),
                Some(again.registration()),
                None,
                2,
            )
            .await;
            second.wait_for_state(|s| s.events.len() == 1).await;
            second.settle().await;
            if again.requests.get() == 0 {
                assert!(
                    answered.iter().any(|m| m == "model-a"),
                    "flip after {flip_after} reads: model-a merged from an entry only {answered:?} produced"
                );
            }
            finish(&second).await;
        }
    }

    /// A provider that is `model-b` for a window of descriptor reads (those numbered `after + 1 ..= after + width`)
    /// and `model-a` otherwise, so the model flips away and back. It answers `same` under the identity it has when
    /// asked, and records who answered.
    struct WindowFlipper {
        reads: LockedBox<usize>,
        after: usize,
        width: usize,
        answered_by: LockedBox<Vec<String>>,
    }

    impl WindowFlipper {
        fn model(&self) -> &'static str {
            let reads = self.reads.get();
            if reads > self.after && reads <= self.after + self.width {
                "model-b"
            } else {
                "model-a"
            }
        }
    }

    impl DecisionProvider for WindowFlipper {
        fn descriptor(&self) -> ProviderDescriptor {
            self.reads.mutate(|n| *n += 1);
            descriptor_for("fixture", self.model())
        }

        fn decide<'a>(&'a self, _request: &'a DecisionRequest) -> BoxFuture<'a, DecisionOutcome> {
            let model = self.model();
            self.answered_by.mutate(|all| all.push(model.into()));
            Box::pin(std::future::ready(DecisionOutcome::Chosen {
                choice: inference_connectors::ChoiceId("same".into()),
                provider: descriptor_for("fixture", model).identity,
            }))
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_model_that_is_b_for_a_window_of_reads_and_a_again_never_gets_its_answers_recorded_under_as_key()
     {
        // The discriminating cell is width 3 after read 9. That depends on the exact number of descriptor reads the
        // pass makes, so changing that count can silently move the cell; the sweep keeps the window hitting every read
        // the pass makes however many it takes.
        for (after, width) in (0..=24).flat_map(|after| (1..=6).map(move |width| (after, width))) {
            let flipper = Arc::new(WindowFlipper {
                reads: LockedBox::new(0),
                after,
                width,
                answered_by: LockedBox::new(Vec::new()),
            });
            let h = start(
                None,
                Some(Registration {
                    provider: flipper.clone(),
                    dispatch: None,
                }),
                None,
                2,
            )
            .await;
            h.settle().await;
            finish(&h).await;
            let answered = flipper.answered_by.get();

            // A later engine on model-a may reuse a verdict only if model-a itself gave it.
            let again = Switch::new("fixture", "model-a");
            let second = start(
                Some(h.directory.clone()),
                Some(again.registration()),
                None,
                2,
            )
            .await;
            second.wait_for_state(|s| s.events.len() == 1).await;
            second.settle().await;
            if again.requests.get() == 0 {
                assert!(
                    answered.iter().any(|m| m == "model-a"),
                    "window of {width} after {after} reads: model-a merged from an entry only {answered:?} produced"
                );
            }
            finish(&second).await;
        }
    }

    #[test]
    fn the_cache_identity_is_derived_from_the_question_choices_and_evidence_fields_the_request_really_carries()
     {
        use crate::inference::same_appointment::{definition_fingerprint, request};
        let request = request(
            &pair_for_pin(),
            inference_connectors::RequestPolicy::new(
                std::time::Instant::now(),
                Arc::new(NeverCancelled),
            ),
        )
        .unwrap();
        let choices: Vec<(&str, &str)> = request
            .choices
            .items()
            .iter()
            .map(|c| (c.id.0.as_str(), c.description.as_str()))
            .collect();
        let evidence: serde_json::Value = serde_json::from_str(&request.evidence[0].0).unwrap();
        let fields: Vec<&str> = evidence
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let actual = definition_fingerprint(&request.question, &choices, &fields);
        assert_eq!(actual, 0xe6c6_f978_dfd9_60cd);
        assert_eq!(
            actual,
            crate::inference::same_appointment::current_fingerprint()
        );

        // What the adjudicator puts in every typed cache identity is that, with nothing to bump by hand.
        let id = crate::inference::same_appointment::worker::engine_id(
            &inference_connectors::ProviderIdentity {
                provider_id: "p".into(),
                model_id: "m".into(),
            },
        );
        assert!(id.contains(&format!("{actual:016x}")), "{id}");

        // Any semantic change misses the cache.
        let mut other_choices = choices.clone();
        other_choices[2].1 = "Not enough information.";
        let mut other_fields = fields.clone();
        other_fields.push("locationA");
        let changed = [
            definition_fingerprint("Another question?", &choices, &fields),
            definition_fingerprint(&request.question, &other_choices, &fields),
            definition_fingerprint(&request.question, &choices[..2], &fields),
            definition_fingerprint(&request.question, &choices, &other_fields),
            definition_fingerprint(&request.question, &choices, &fields[..4]),
        ];
        for other in changed {
            assert_ne!(other, actual);
        }
    }

    struct NeverCancelled;
    impl inference_connectors::RequestControl for NeverCancelled {
        fn cancelled(&self) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
        fn sleep_until(&self, _: std::time::Instant) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
    }

    fn pair_for_pin() -> timetug_core::dedup::adjudication::AdjudicationRequest {
        super::judge_guards::pair("pin")
    }
}

/// The cache's typed-versus-legacy quota (`VerdictCache::prune`) classifies engine ids with core's
/// `is_typed_engine_id`, which cannot depend on this crate. This is the only link between the two: if the producer's
/// format changes, typed ids would silently count as legacy again (and starve), so this must fail first.
mod engine_id_format_link {
    use inference_connectors::ProviderIdentity;
    use timetug_core::dedup::adjudication::is_typed_engine_id;

    use crate::inference::same_appointment::worker::{engine_id, engine_id_at};

    fn identity(provider: &str, model: &str) -> ProviderIdentity {
        ProviderIdentity {
            provider_id: provider.into(),
            model_id: model.into(),
        }
    }

    #[test]
    fn the_production_engine_id_is_classified_as_typed() {
        for (provider, model) in [
            ("p", "m"),
            ("fixture", "synthetic"),
            ("", ""),
            ("apple:foundation", "ünï-模型:1"),
            ("a:b:c", "r1:f0123456789abcdef"),
        ] {
            let id = engine_id(&identity(provider, model));
            assert!(is_typed_engine_id(&id), "{id:?}");
        }
    }

    #[test]
    fn engine_id_at_stays_typed_for_other_revisions_and_fingerprints() {
        for (revision, fingerprint) in [
            (0, 0),
            (1, 1),
            (7, u64::MAX),
            (u32::MAX, 0xfedc_ba98_7654_3210),
        ] {
            let id = engine_id_at(&identity("p", "m"), revision, fingerprint);
            assert!(is_typed_engine_id(&id), "{id:?}");
        }
    }

    #[test]
    fn a_legacy_looking_id_with_a_dropped_part_is_not_typed() {
        let id = engine_id(&identity("p", "m"));
        let truncated = id.rsplit_once(':').unwrap().0;
        assert!(!is_typed_engine_id(truncated), "{truncated:?}");
    }
}

/// The production timer (`DecisionTimer::System`) on a paused tokio clock: time is virtual, so an answer that takes N
/// seconds takes exactly N virtual seconds. The real registry already ends a request at the deadline, so the boundary
/// is exercised through the `Dispatch` seam (an answer the registry would not produce), which is what proves
/// `judge_as`'s own post-await expiry check under the production timer.
mod system_timer {
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use inference_connectors::{
        BoxFuture, DecisionOutcome, DecisionProvider, DecisionRequest, ProviderDescriptor,
        RequestError,
    };
    use timetug_core::dedup::adjudication::{DuplicateAdjudicator, VerdictAnswer};

    use super::judge_guards::pair;
    use super::{chose, descriptor};
    use crate::clock::DecisionTimer;
    use crate::inference::same_appointment::request;
    use crate::inference::same_appointment::worker::{Dispatch, Registration};

    /// Delivers `same` after `delay` of virtual time, whatever the budget says.
    struct Slow(Duration);

    #[async_trait]
    impl Dispatch for Slow {
        async fn decide(
            &self,
            _: &str,
            _: &DecisionRequest,
        ) -> Result<DecisionOutcome, RequestError> {
            tokio::time::sleep(self.0).await;
            Ok(chose("same"))
        }
    }

    fn adjudicator(delay: Duration) -> Arc<dyn DuplicateAdjudicator> {
        Registration {
            provider: super::Fake::new(descriptor(), chose("same")),
            dispatch: Some(Box::new(Slow(delay))),
        }
        .adjudicator(request, DecisionTimer::System)
        .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_pass_that_reaches_the_deadline_has_no_vote() {
        for seconds in [30, 31] {
            let verdicts = adjudicator(Duration::from_secs(seconds))
                .judge(&[pair("p1")])
                .await;
            assert!(verdicts.is_empty(), "{seconds} s");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_in_budget_pass_has_its_vote() {
        let verdicts = adjudicator(Duration::from_secs(29))
            .judge(&[pair("p1")])
            .await;
        assert_eq!(verdicts.len(), 1);
        assert_eq!(verdicts[0].answer, VerdictAnswer::Same);
    }

    #[tokio::test(start_paused = true)]
    async fn one_budget_is_shared_by_the_pairs_of_a_pass() {
        // 10 s each: the third answer lands exactly at 30 s and the pass ends with the first two votes.
        let verdicts = adjudicator(Duration::from_secs(10))
            .judge(&[pair("p1"), pair("p2"), pair("p3"), pair("p4")])
            .await;
        assert_eq!(verdicts.len(), 2);
    }

    /// Through the real registry: a provider that never answers ends at the budget with no vote, and a prompt one votes.
    #[tokio::test(start_paused = true)]
    async fn the_registry_path_ends_at_the_budget_and_votes_in_time() {
        struct Provider(Option<Duration>);
        impl DecisionProvider for Provider {
            fn descriptor(&self) -> ProviderDescriptor {
                descriptor()
            }
            fn decide<'a>(&'a self, _: &'a DecisionRequest) -> BoxFuture<'a, DecisionOutcome> {
                let delay = self.0;
                Box::pin(async move {
                    match delay {
                        Some(delay) => {
                            tokio::time::sleep(delay).await;
                            chose("same")
                        }
                        None => std::future::pending().await,
                    }
                })
            }
        }
        let build = |delay| {
            Registration {
                provider: Arc::new(Provider(delay)),
                dispatch: None,
            }
            .adjudicator(request, DecisionTimer::System)
            .unwrap()
        };
        assert!(build(None).judge(&[pair("p1")]).await.is_empty());
        assert_eq!(
            build(Some(Duration::from_secs(5)))
                .judge(&[pair("p1")])
                .await
                .len(),
            1
        );
    }
}

/// `Engine::new_with_local_decision_provider`: the public constructor's registration is dormant until enabled, exact,
/// immutable, never a legacy fallback, and (Task 7) really crosses to the host: one owned request out, one exact
/// choice id back.
mod local_registration {
    use std::sync::Arc;

    use async_trait::async_trait;
    use timetug_core::InferenceStatus;

    use super::super::support::LockedBox;
    use super::super::support::engine_harness::{
        EngineHarness, FakeEngineGenerator, HarnessOptions,
    };
    use super::{look_alikes, set_inference};
    use crate::command::EngineCommand;
    use crate::inference::local_decision::{
        LocalDecisionProvider, LocalDecisionRegistration, LocalDecisionRequest,
    };
    use crate::inference::text_generator::TextGenerator;

    /// Records every request and answers with `answer` (`None` is the host's failure or cancellation).
    struct Scripted {
        seen: LockedBox<Vec<LocalDecisionRequest>>,
        answer: Option<String>,
    }

    impl Scripted {
        fn new(answer: Option<&str>) -> Arc<Scripted> {
            Arc::new(Scripted {
                seen: LockedBox::new(Vec::new()),
                answer: answer.map(str::to_owned),
            })
        }
    }

    #[async_trait]
    impl LocalDecisionProvider for Scripted {
        async fn decide(&self, request: LocalDecisionRequest) -> Option<String> {
            self.seen.mutate(|all| all.push(request));
            self.answer.clone()
        }
    }

    fn registration() -> LocalDecisionRegistration {
        LocalDecisionRegistration {
            provider_id: "fixture".into(),
            model_id: "synthetic".into(),
            available: true,
            on_device: true,
            supported: Vec::new(),
        }
    }

    async fn run(
        registration: LocalDecisionRegistration,
        enabled: bool,
        answer: Option<&str>,
    ) -> (EngineHarness, Arc<Scripted>, Arc<FakeEngineGenerator>) {
        let callback = Scripted::new(answer);
        let legacy = FakeEngineGenerator::new(Some("same"));
        let h = EngineHarness::with(HarnessOptions {
            accounts: look_alikes(2),
            local: Some((registration, callback.clone())),
            text_generator: Some(legacy.clone() as Arc<dyn TextGenerator>),
            inference_enabled: enabled,
            ..HarnessOptions::default()
        })
        .await;
        h.engine.send(EngineCommand::Start).await;
        h.wait_for_state(|s| s.statuses.len() == 2).await;
        (h, callback, legacy)
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_registration_made_while_disabled_is_active_after_enable_and_never_legacy() {
        let (h, callback, legacy) = run(registration(), false, Some("same")).await;
        h.settle().await;
        assert!(matches!(
            h.engine.current_state().inference_status,
            InferenceStatus::Disabled
        ));
        assert_eq!(callback.seen.get().len(), 0, "nothing is sent while off");
        h.engine.send(set_inference(true)).await;
        h.settle().await;
        assert!(matches!(
            h.engine.current_state().inference_status,
            InferenceStatus::Active(ref info) if info.is_on_device
        ));
        assert_eq!(legacy.calls.get(), 0, "the legacy generator is never kept");
        assert_eq!(callback.seen.get().len(), 1, "the boundary is crossed once");
        assert_eq!(
            h.engine.current_state().events.len(),
            1,
            "an exact `same` merges"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn the_host_gets_only_the_allowlisted_owned_request() {
        let (h, callback, _) = run(registration(), true, Some("same")).await;
        h.settle().await;
        let seen = callback.seen.get();
        assert_eq!(seen.len(), 1);
        let request = &seen[0];
        assert_eq!(request.decision_id, "timetug.same_appointment.v1");
        let ids: Vec<_> = request.choices.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["same", "different", "unsure"], "in order");
        assert!(request.choices.iter().all(|c| !c.description.is_empty()));
        assert!(
            !request.question.contains("Meeting"),
            "the question carries no event text"
        );
        assert!(request.remaining_millis > 0 && request.remaining_millis <= 30_000);
        assert_eq!(request.evidence.len(), 1);
        let evidence: serde_json::Value = serde_json::from_str(&request.evidence[0]).unwrap();
        let mut keys: Vec<_> = evidence.as_object().unwrap().keys().cloned().collect();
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
    async fn only_an_exact_offered_choice_id_is_a_vote() {
        for answer in ["different", "unsure"] {
            let (h, callback, legacy) = run(registration(), true, Some(answer)).await;
            h.settle().await;
            assert_eq!(callback.seen.get().len(), 1, "{answer}");
            assert_eq!(
                h.engine.current_state().events.len(),
                2,
                "{answer} never merges"
            );
            assert!(h.dedup_file().exists(), "{answer} is a recorded verdict");
            assert_eq!(legacy.calls.get(), 0);
        }
        // Not a vote: the pair stays pending and nothing is saved. `Same`, trailing space, empty, unknown, JSON-ish
        // and a canary that must not be echoed anywhere.
        for answer in [
            None,
            Some("Same"),
            Some("same "),
            Some(" same"),
            Some(""),
            Some("unknown"),
            Some("{\"choice\":\"same\"}"),
            Some("INVALID_OUTPUT_CANARY"),
        ] {
            let (h, callback, legacy) = run(registration(), true, answer).await;
            h.settle().await;
            assert!(!callback.seen.get().is_empty(), "{answer:?}");
            assert_eq!(h.engine.current_state().events.len(), 2, "{answer:?}");
            assert!(!h.dedup_file().exists(), "{answer:?} is not a verdict");
            assert_eq!(legacy.calls.get(), 0);
            let logged = format!("{:?}", h.diagnostics.get());
            for leaked in ["Meeting", "INVALID_OUTPUT_CANARY", "titleA"] {
                assert!(
                    !logged.contains(leaked),
                    "{answer:?} leaked {leaked}: {logged}"
                );
            }
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn an_ineligible_registration_is_inert_and_never_falls_back() {
        let mut remote = registration();
        remote.on_device = false;
        let mut unavailable = registration();
        unavailable.available = false;
        let mut bad_id = registration();
        bad_id.supported = vec!["timetug.same_appointment.v1".into(), "bad id".into()];
        let mut empty_model = registration();
        empty_model.model_id.clear();
        let mut unsupported = registration();
        unsupported.supported = vec!["other.example.v1".into()];
        for ineligible in [remote, unavailable, bad_id, empty_model, unsupported] {
            let (h, callback, legacy) = run(ineligible, true, Some("same")).await;
            h.engine.send(EngineCommand::Refresh).await;
            h.settle().await;
            assert!(matches!(
                h.engine.current_state().inference_status,
                InferenceStatus::NoEngine
            ));
            assert_eq!(legacy.calls.get(), 0);
            assert_eq!(callback.seen.get().len(), 0);
            assert_eq!(h.engine.current_state().events.len(), 2);
        }
    }
}

/// `LocalProvider::owned` (through `decide`, its only caller): what crosses is exactly one allowlisted evidence item and
/// the whole milliseconds left of the one monotonic budget. Any other shape, or a spent budget, is a `Refused` non-vote
/// that never reaches the host.
mod owned_request {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use inference_connectors::{
        BoxFuture, DecisionOutcome, DecisionProvider, DecisionRequest, EvidenceItem, FailureReason,
        RequestControl, RequestPolicy,
    };

    use super::super::support::LockedBox;
    use super::judge_guards::pair;
    use crate::clock::DecisionTimer;
    use crate::inference::local_decision::{
        LocalDecisionProvider, LocalDecisionRegistration, LocalDecisionRequest, LocalProvider,
    };
    use crate::inference::same_appointment::request;

    struct Recorder(LockedBox<Vec<LocalDecisionRequest>>);

    #[async_trait]
    impl LocalDecisionProvider for Recorder {
        async fn decide(&self, request: LocalDecisionRequest) -> Option<String> {
            self.0.mutate(|all| all.push(request));
            Some("different".into())
        }
    }

    struct Never;
    impl RequestControl for Never {
        fn cancelled(&self) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
        fn sleep_until(&self, _: Instant) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
    }

    fn provider() -> (LocalProvider, Arc<Recorder>) {
        let recorder = Arc::new(Recorder(LockedBox::new(Vec::new())));
        let registration = LocalDecisionRegistration {
            provider_id: "fixture".into(),
            model_id: "synthetic".into(),
            available: true,
            on_device: true,
            supported: Vec::new(),
        };
        let provider = LocalProvider::new(&registration, recorder.clone(), DecisionTimer::System)
            .expect("eligible");
        (provider, recorder)
    }

    fn built(deadline: Instant) -> DecisionRequest {
        request(&pair("p"), RequestPolicy::new(deadline, Arc::new(Never))).unwrap()
    }

    fn now() -> Instant {
        tokio::time::Instant::now().into_std()
    }

    fn refused(outcome: &DecisionOutcome) -> bool {
        matches!(
            outcome,
            DecisionOutcome::Failed {
                reason: FailureReason::Refused,
                ..
            }
        )
    }

    // Mutation record (Task 10a): accepting two items (`let [evidence, ..]`) and accepting none (a substituted empty item)
    // each make this test fail, at the `two` and `none` request respectively.
    #[tokio::test(start_paused = true)]
    async fn a_request_that_is_not_exactly_one_evidence_item_is_refused_without_a_call() {
        let (provider, recorder) = provider();
        let mut none = built(now() + Duration::from_secs(30));
        none.evidence.clear();
        let mut two = built(now() + Duration::from_secs(30));
        two.evidence.push(EvidenceItem("{}".into()));
        for bad in [&none, &two] {
            assert!(refused(&provider.decide(bad).await));
        }
        assert!(recorder.0.get().is_empty(), "nothing crossed");
        // The same provider still answers a well-formed request.
        let good = built(now() + Duration::from_secs(30));
        assert!(matches!(
            provider.decide(&good).await,
            DecisionOutcome::Chosen { .. }
        ));
        assert_eq!(recorder.0.get().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_spent_or_sub_millisecond_budget_is_refused_without_a_call() {
        let (provider, recorder) = provider();
        let at = now();
        let past = built(at); // exactly now: nothing left
        let sooner = built(at + Duration::from_micros(999)); // less than one whole millisecond
        for bad in [&past, &sooner] {
            assert!(refused(&provider.decide(bad).await));
        }
        assert!(recorder.0.get().is_empty());
        let one = built(at + Duration::from_millis(1));
        assert!(matches!(
            provider.decide(&one).await,
            DecisionOutcome::Chosen { .. }
        ));
        assert_eq!(recorder.0.get()[0].remaining_millis, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_milliseconds_are_clamped_to_the_budget() {
        let (provider, recorder) = provider();
        let far = built(now() + Duration::from_secs(600));
        provider.decide(&far).await;
        assert_eq!(recorder.0.get()[0].remaining_millis, 30_000);
    }

    #[tokio::test(start_paused = true)]
    async fn the_milliseconds_shrink_as_one_budget_is_spent_and_end_in_a_refusal() {
        let (provider, recorder) = provider();
        let deadline = now() + Duration::from_secs(30);
        for advance in [0, 10, 15] {
            tokio::time::advance(Duration::from_secs(advance)).await;
            provider.decide(&built(deadline)).await;
        }
        let left: Vec<u64> = recorder
            .0
            .get()
            .iter()
            .map(|r| r.remaining_millis)
            .collect();
        assert_eq!(left, [30_000, 20_000, 5_000]);
        tokio::time::advance(Duration::from_secs(6)).await;
        assert!(refused(&provider.decide(&built(deadline)).await));
        assert_eq!(recorder.0.get().len(), 3, "the spent pair never crossed");
    }
}
