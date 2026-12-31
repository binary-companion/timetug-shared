//! The runtime provider lifecycle (TimeTug #263; `docs/runtime-provider-lifecycle.md`). Synthetic providers only: every
//! callback is a scripted fake, "suspended" work waits on a gate, nothing leaves the process.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use calendar_core::model::CalendarEvent;
use timetug_core::InferenceStatus;

use super::support::LockedBox;
use super::support::account_fakes::Gate;
use super::support::engine_harness::{EngineHarness, FakeEngineGenerator, HarnessOptions, sample};
use crate::command::EngineCommand;
use crate::engine::Engine;
use crate::inference::local_decision::{LocalDecisionProvider, LocalDecisionRequest};
use crate::inference::provider_registry::{
    RuntimeModel, RuntimeProvider, RuntimeProviderChange, RuntimeProviderError, RuntimeSelection,
};
use crate::inference::text_generator::TextGenerator;

/// A scripted host callback. It counts the requests it saw and the futures dropped before they answered (the signal a
/// Swift host turns into task cancellation).
struct Fake {
    answer: LockedBox<Option<String>>,
    gate: Option<Arc<Gate>>,
    seen: LockedBox<Vec<LocalDecisionRequest>>,
    cancelled: LockedBox<usize>,
    /// Runs once inside the first request, before it answers (to change the registry mid-request).
    during: LockedBox<Option<Box<dyn Fn() + Send + Sync>>>,
}

struct DropFlag<'a>(&'a Fake, bool);

impl Drop for DropFlag<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.cancelled.mutate(|n| *n += 1);
        }
    }
}

impl Fake {
    fn new(answer: &str) -> Arc<Fake> {
        Arc::new(Fake {
            answer: LockedBox::new(Some(answer.to_string())),
            gate: None,
            seen: LockedBox::new(Vec::new()),
            cancelled: LockedBox::new(0),
            during: LockedBox::new(None),
        })
    }

    fn gated(answer: &str, gate: &Arc<Gate>) -> Arc<Fake> {
        Arc::new(Fake {
            answer: LockedBox::new(Some(answer.to_string())),
            gate: Some(gate.clone()),
            seen: LockedBox::new(Vec::new()),
            cancelled: LockedBox::new(0),
            during: LockedBox::new(None),
        })
    }

    fn requests(&self) -> usize {
        self.seen.get().len()
    }

    fn cancelled(&self) -> usize {
        self.cancelled.get()
    }
}

#[async_trait]
impl LocalDecisionProvider for Fake {
    async fn decide(&self, request: LocalDecisionRequest) -> Option<String> {
        self.seen.mutate(|all| all.push(request));
        let mut flag = DropFlag(self, false);
        if let Some(hook) = self.during.mutate(Option::take) {
            hook();
        }
        if let Some(gate) = &self.gate {
            gate.wait().await;
        }
        flag.1 = true;
        self.answer.get()
    }
}

fn model(id: &str, available: bool) -> RuntimeModel {
    RuntimeModel {
        model_id: id.into(),
        available,
        supported: Vec::new(),
    }
}

fn provider(id: &str, revision: u32, models: &[(&str, bool)]) -> RuntimeProvider {
    RuntimeProvider {
        provider_id: id.into(),
        revision,
        on_device: true,
        models: models.iter().map(|(m, a)| model(m, *a)).collect(),
    }
}

fn look_alikes(count: usize) -> BTreeMap<String, Vec<CalendarEvent>> {
    (1..=count)
        .map(|n| (format!("c{n}"), vec![sample(&format!("a{n}"), 3600.0)]))
        .collect()
}

fn set_inference(enabled: bool) -> EngineCommand {
    EngineCommand::ApplySettings(Box::new(move |s| s.inference_enabled = enabled))
}

async fn run(enabled: bool, legacy: Option<Arc<dyn TextGenerator>>) -> EngineHarness {
    let h = EngineHarness::with(HarnessOptions {
        accounts: look_alikes(2),
        runtime_providers: true,
        text_generator: legacy,
        inference_enabled: enabled,
        ..HarnessOptions::default()
    })
    .await;
    h.engine.send(EngineCommand::Start).await;
    h.wait_for_state(|s| s.statuses.len() == 2).await;
    h
}

fn register(h: &EngineHarness, id: &str, models: &[(&str, bool)], fake: &Arc<Fake>) {
    h.engine
        .register_runtime_provider(provider(id, 0, models), fake.clone())
        .unwrap();
}

fn saved(h: &EngineHarness) -> String {
    std::fs::read_to_string(h.dedup_file()).unwrap_or_default()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_supported_but_unavailable_model_becomes_usable_without_recreating_the_engine() {
    let fake = Fake::new("same");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", false)], &fake);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.engine.send(EngineCommand::Refresh).await;
    h.settle().await;
    // Registered and selected, but not available: nothing is sent and nothing merges.
    assert_eq!(fake.requests(), 0);
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert!(matches!(
        h.engine.current_state().inference_status,
        InferenceStatus::Unavailable { .. }
    ));
    // The host reports availability; the same engine now judges.
    h.engine
        .update_runtime_model_availability("p1", "m1", true)
        .unwrap();
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(fake.requests(), 1);
    assert!(matches!(
        h.engine.current_state().inference_status,
        InferenceStatus::Active(_)
    ));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn selection_is_independent_of_consent_and_nothing_is_sent_before_opt_in() {
    let fake = Fake::new("same");
    let legacy = FakeEngineGenerator::new(Some("same"));
    let h = run(false, Some(legacy.clone() as Arc<dyn TextGenerator>)).await;
    register(&h, "p1", &[("m1", true)], &fake);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.engine.send(EngineCommand::Refresh).await;
    h.settle().await;
    assert_eq!(fake.requests(), 0, "selected, available, but not consented");
    assert!(matches!(
        h.engine.current_state().inference_status,
        InferenceStatus::Disabled
    ));
    h.engine.send(set_inference(true)).await;
    h.settle().await;
    assert_eq!(fake.requests(), 1);
    assert_eq!(h.engine.current_state().events.len(), 1);
    assert_eq!(legacy.calls.get(), 0, "never the legacy generator");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn consent_without_a_selection_sends_nothing_and_does_not_pick_a_default() {
    let fake = Fake::new("same");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true)], &fake);
    h.engine.send(EngineCommand::Refresh).await;
    h.settle().await;
    assert_eq!(fake.requests(), 0, "registered is not selected");
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert_eq!(
        h.engine.runtime_provider_snapshot().unwrap().selection,
        None
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn no_cache_hit_while_ineligible_and_the_cache_is_reused_after_recovery() {
    let fake = Fake::new("same");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true)], &fake);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(fake.requests(), 1);
    // Unavailable (for example the device was suspended): the cached verdict must not merge anything.
    h.engine
        .update_runtime_model_availability("p1", "m1", false)
        .unwrap();
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 2, "no cache hit");
    h.engine.send(EngineCommand::Refresh).await;
    h.settle().await;
    assert_eq!(fake.requests(), 1, "no send while unavailable");
    // Recovered: the same identity reads its own verdict, no new request.
    h.engine
        .update_runtime_model_availability("p1", "m1", true)
        .unwrap();
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(
        fake.requests(),
        1,
        "the verdict of the same identity is reused"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn losing_availability_in_flight_cancels_the_request_and_discards_the_late_answer() {
    let gate = Arc::new(Gate::new());
    let fake = Fake::gated("same", &gate);
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true)], &fake);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    h.engine
        .update_runtime_model_availability("p1", "m1", false)
        .unwrap();
    h.wait_until("the host was told", || fake.cancelled() == 1)
        .await;
    gate.open().await;
    h.settle().await;
    assert_eq!(
        h.engine.current_state().events.len(),
        2,
        "the late answer is discarded"
    );
    assert!(!saved(&h).contains("\"same\""));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_availability_flap_during_a_request_discards_its_answer_and_asks_again() {
    let fake = Fake::new("same");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true)], &fake);
    // While the first request is being answered the model goes away and comes back (same identity).
    let weak: Weak<Engine> = Arc::downgrade(&h.engine);
    fake.during.set(Some(Box::new(move || {
        let engine = weak.upgrade().unwrap();
        engine
            .update_runtime_model_availability("p1", "m1", false)
            .unwrap();
        engine
            .update_runtime_model_availability("p1", "m1", true)
            .unwrap();
    })));
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_until("asked again", || fake.requests() >= 2).await;
    h.settle().await;
    // The first answer belonged to a pass that no longer exists; the second pass is the one that counts.
    assert_eq!(fake.requests(), 2);
    assert_eq!(h.engine.current_state().events.len(), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn removal_replacement_and_deselection_cancel_in_flight_work_and_discard_late_answers() {
    for action in ["remove", "replace", "clear", "select-other"] {
        let gate = Arc::new(Gate::new());
        let fake = Fake::gated("same", &gate);
        let replacement = Fake::new("different");
        let h = run(true, None).await;
        register(&h, "p1", &[("m1", true), ("m2", true)], &fake);
        h.engine.select_runtime_model("p1", "m1").unwrap();
        h.wait_until("the suspended request", || gate.is_waiting_now())
            .await;
        match action {
            "remove" => {
                h.engine.remove_runtime_provider("p1").unwrap();
            }
            "replace" => {
                h.engine
                    .replace_runtime_provider(
                        provider("p1", 1, &[("m1", true), ("m2", true)]),
                        replacement.clone(),
                    )
                    .unwrap();
            }
            "clear" => h.engine.clear_runtime_selection().unwrap(),
            _ => h.engine.select_runtime_model("p1", "m2").unwrap(),
        }
        h.wait_until("the host was told", || fake.cancelled() == 1)
            .await;
        gate.open().await;
        h.settle().await;
        if action != "select-other" {
            assert!(
                !saved(&h).contains("\"same\""),
                "{action}: the late answer was discarded"
            );
        }
        assert!(fake.requests() >= 1, "{action}");
        match action {
            "replace" => {
                // Still selected, new revision: the new callback is asked, never the old one's cached answer.
                assert_eq!(replacement.requests(), 1, "{action}");
                assert_eq!(
                    h.engine.current_state().events.len(),
                    2,
                    "{action}: different"
                );
            }
            "select-other" => {
                // m2 is asked on its own and its own answer counts; m1's late answer never did.
                assert_eq!(fake.requests(), 2, "{action}");
                assert_eq!(h.engine.current_state().events.len(), 1, "{action}");
            }
            _ => {
                assert_eq!(
                    h.engine.current_state().events.len(),
                    2,
                    "{action}: rules only"
                );
                assert_eq!(fake.requests(), 1, "{action}: nothing new is sent");
            }
        }
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn two_providers_on_one_engine_keep_separate_verdicts() {
    let one = Fake::new("different");
    let two = Fake::new("same");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true), ("m2", true)], &one);
    register(&h, "p2", &[("m1", true)], &two);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_until("p1 asked", || one.requests() == 1).await;
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    // Another provider with the same model name never reads p1's verdict.
    h.engine.select_runtime_model("p2", "m1").unwrap();
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!((one.requests(), two.requests()), (1, 1));
    // Another model of the same provider is its own identity too.
    h.engine.select_runtime_model("p1", "m2").unwrap();
    h.wait_until("p1/m2 asked", || one.requests() == 2).await;
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    // Going back to p1/m1 reads its own cached verdict and sends nothing.
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.settle().await;
    assert_eq!((one.requests(), two.requests()), (2, 1));
    assert_eq!(h.engine.current_state().events.len(), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_late_result_from_a_deselected_provider_loses_to_the_newly_selected_one() {
    let gate = Arc::new(Gate::new());
    let slow = Fake::gated("same", &gate);
    let quick = Fake::new("different");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true)], &slow);
    register(&h, "p2", &[("m1", true)], &quick);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    h.engine.select_runtime_model("p2", "m1").unwrap();
    h.wait_until("p2 asked", || quick.requests() == 1).await;
    gate.open().await;
    h.settle().await;
    assert_eq!(slow.cancelled(), 1);
    assert_eq!(h.engine.current_state().events.len(), 2);
    let saved = saved(&h);
    assert!(saved.contains("\"different\"") && !saved.contains("\"same\""));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn changes_to_providers_that_are_not_selected_do_not_cancel_in_flight_work() {
    let gate = Arc::new(Gate::new());
    let selected = Fake::gated("same", &gate);
    let other = Fake::new("different");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true)], &selected);
    register(&h, "p2", &[("m1", false)], &other);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    h.engine
        .update_runtime_model_availability("p2", "m1", true)
        .unwrap();
    h.engine
        .update_runtime_model_availability("p1", "m1", true)
        .unwrap(); // unchanged value
    h.engine
        .register_runtime_provider(provider("p3", 0, &[("m", true)]), other.clone())
        .unwrap();
    h.engine.remove_runtime_provider("p3").unwrap();
    h.engine
        .replace_runtime_provider(provider("p2", 1, &[("m1", true)]), other.clone())
        .unwrap();
    assert_eq!(selected.cancelled(), 0);
    gate.open().await;
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(selected.requests(), 1);
    assert_eq!(
        other.requests(),
        0,
        "registered and available, never selected"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_new_revision_misses_the_old_revisions_verdicts() {
    let old = Fake::new("different");
    let new = Fake::new("same");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true)], &old);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_until("asked", || old.requests() == 1).await;
    h.settle().await;
    h.engine
        .replace_runtime_provider(provider("p1", 1, &[("m1", true)]), new.clone())
        .unwrap();
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!((old.requests(), new.requests()), (1, 1));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn removing_the_selected_provider_returns_to_rules_only_without_fallback() {
    let fake = Fake::new("same");
    let legacy = FakeEngineGenerator::new(Some("same"));
    let h = run(true, Some(legacy.clone() as Arc<dyn TextGenerator>)).await;
    register(&h, "p1", &[("m1", true)], &fake);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    h.engine.remove_runtime_provider("p1").unwrap();
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 2);
    assert!(matches!(
        h.engine.current_state().inference_status,
        InferenceStatus::Unavailable { .. }
    ));
    assert_eq!(
        h.engine.runtime_provider_snapshot().unwrap().selection,
        None
    );
    assert_eq!(legacy.calls.get(), 0);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_remote_provider_can_be_managed_but_never_selected_or_sent_anything() {
    let fake = Fake::new("same");
    let h = run(true, None).await;
    let mut remote = provider("remote", 0, &[("m1", true)]);
    remote.on_device = false;
    h.engine
        .register_runtime_provider(remote, fake.clone())
        .unwrap();
    assert_eq!(
        h.engine.select_runtime_model("remote", "m1"),
        Err(RuntimeProviderError::RemoteNotSupported)
    );
    h.engine
        .update_runtime_model_availability("remote", "m1", false)
        .unwrap();
    h.engine.send(EngineCommand::Refresh).await;
    h.settle().await;
    assert_eq!(fake.requests(), 0);
    h.engine.remove_runtime_provider("remote").unwrap();
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn invalid_duplicate_stale_and_unknown_operations_are_rejected_without_effect() {
    let fake = Fake::new("same");
    let h = run(true, None).await;
    let engine = &h.engine;
    register(&h, "p1", &[("m1", true)], &fake);
    let dup = engine.register_runtime_provider(provider("p1", 0, &[("m1", true)]), fake.clone());
    assert_eq!(dup, Err(RuntimeProviderError::Duplicate));
    let stale = engine.replace_runtime_provider(provider("p1", 0, &[("m1", true)]), fake.clone());
    assert_eq!(stale, Err(RuntimeProviderError::StaleRevision));
    let missing = engine.replace_runtime_provider(provider("zz", 1, &[("m1", true)]), fake.clone());
    assert_eq!(missing, Err(RuntimeProviderError::UnknownProvider));
    assert_eq!(
        engine.remove_runtime_provider("zz"),
        Err(RuntimeProviderError::UnknownProvider)
    );
    assert_eq!(
        engine.update_runtime_model_availability("p1", "zz", true),
        Err(RuntimeProviderError::UnknownModel)
    );
    assert_eq!(
        engine.update_runtime_model_availability("zz", "m1", true),
        Err(RuntimeProviderError::UnknownProvider)
    );
    assert_eq!(
        engine.select_runtime_model("p1", "zz"),
        Err(RuntimeProviderError::UnknownModel)
    );
    assert_eq!(
        engine.select_runtime_model("zz", "m1"),
        Err(RuntimeProviderError::UnknownProvider)
    );
    for bad in ["", " p", "p ", "a\nb", &"x".repeat(129)] {
        assert_eq!(
            engine.register_runtime_provider(provider(bad, 0, &[("m", true)]), fake.clone()),
            Err(RuntimeProviderError::Invalid),
            "{bad:?}"
        );
    }
    let two_same = provider("p9", 0, &[("m", true), ("m", false)]);
    assert_eq!(
        engine.register_runtime_provider(two_same, fake.clone()),
        Err(RuntimeProviderError::Invalid)
    );
    let mut other_decision = provider("p8", 0, &[("m", true)]);
    other_decision.models[0].supported = vec!["timetug.unrelated.v1".into()];
    engine
        .register_runtime_provider(other_decision, fake.clone())
        .unwrap();
    assert_eq!(
        engine.select_runtime_model("p8", "m"),
        Err(RuntimeProviderError::Unsupported)
    );
    let mut unparsable = provider("p7", 0, &[("m", true)]);
    unparsable.models[0].supported = vec!["bad id".into()];
    assert_eq!(
        engine.register_runtime_provider(unparsable, fake.clone()),
        Err(RuntimeProviderError::Invalid)
    );
    // Nothing above changed what is selected or sent.
    assert_eq!(
        engine.runtime_provider_snapshot().unwrap().selection,
        None::<RuntimeSelection>
    );
    assert_eq!(fake.requests(), 0);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn replacing_the_selected_provider_keeps_the_selection_only_while_its_model_remains() {
    let fake = Fake::new("same");
    let h = run(false, None).await;
    register(&h, "p1", &[("m1", true), ("m2", true)], &fake);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.engine
        .replace_runtime_provider(provider("p1", 1, &[("m1", true)]), fake.clone())
        .unwrap();
    assert_eq!(
        h.engine.runtime_provider_snapshot().unwrap().selection,
        Some(RuntimeSelection {
            provider_id: "p1".into(),
            model_id: "m1".into()
        })
    );
    h.engine
        .replace_runtime_provider(provider("p1", 2, &[("m2", true)]), fake.clone())
        .unwrap();
    assert_eq!(
        h.engine.runtime_provider_snapshot().unwrap().selection,
        None
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn engines_built_the_old_ways_have_no_runtime_registry_and_are_unchanged() {
    let h = EngineHarness::with(HarnessOptions {
        accounts: look_alikes(2),
        ..HarnessOptions::default()
    })
    .await;
    let fake = Fake::new("same");
    assert_eq!(
        h.engine
            .register_runtime_provider(provider("p1", 0, &[("m1", true)]), fake),
        Err(RuntimeProviderError::NotRuntimeEngine)
    );
    assert_eq!(
        h.engine.runtime_provider_snapshot(),
        Err(RuntimeProviderError::NotRuntimeEngine)
    );
}

/// Review finding 1: removal must not let a re-registration of the same provider, model and revision read the old
/// instance's cached verdict, even though the host reused every identifier.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn remove_then_register_the_same_identity_never_reuses_the_old_verdict() {
    let old = Fake::new("same");
    let fresh = Fake::new("different");
    let h = run(true, None).await;
    register(&h, "p1", &[("m1", true)], &old);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(old.requests(), 1);
    assert!(saved(&h).contains("\"same\""), "the old verdict exists");
    h.engine.remove_runtime_provider("p1").unwrap();
    h.settle().await;
    assert_eq!(h.engine.current_state().events.len(), 2, "rules only");
    // Same provider id, model id and revision 0, a different backend behind them.
    register(&h, "p1", &[("m1", true)], &fresh);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_until("a real call to the new provider", || fresh.requests() == 1)
        .await;
    h.settle().await;
    assert_eq!(fresh.requests(), 1, "the new instance was asked");
    assert_eq!(
        h.engine.current_state().events.len(),
        2,
        "the old verdict was not reused; the new answer is different"
    );
}

/// Review finding 1, persistence: an in-memory counter that restarts with the engine must not collide with a
/// verdict a previous engine lifetime persisted for a later instance.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_restart_does_not_alias_a_persisted_instance_identity() {
    // Lifetime 1: the first instance is removed, the second one's verdict is persisted.
    let h1 = run(true, None).await;
    let first = Fake::new("different");
    let second = Fake::new("same");
    register(&h1, "p1", &[("m1", true)], &first);
    h1.engine.select_runtime_model("p1", "m1").unwrap();
    h1.wait_until("first asked", || first.requests() == 1).await;
    h1.settle().await;
    h1.engine.remove_runtime_provider("p1").unwrap();
    register(&h1, "p1", &[("m1", true)], &second);
    h1.engine.select_runtime_model("p1", "m1").unwrap();
    h1.wait_for_state(|s| s.events.len() == 1).await;
    h1.settle().await;
    assert!(saved(&h1).contains("\"same\""));
    h1.engine.send(EngineCommand::Stop).await;
    // Lifetime 2 over the same data directory: its own remove then register must not land on that persisted key.
    let h2 = EngineHarness::with(HarnessOptions {
        runtime_providers: true,
        inference_enabled: true,
        directory: Some(h1.directory.clone()),
        accounts: look_alikes(2),
        ..HarnessOptions::default()
    })
    .await;
    h2.engine.send(EngineCommand::Start).await;
    h2.wait_for_state(|s| s.statuses.len() == 2).await;
    let throwaway = Fake::new("different");
    let third = Fake::new("different");
    register(&h2, "p1", &[("m1", true)], &throwaway);
    h2.engine.remove_runtime_provider("p1").unwrap();
    register(&h2, "p1", &[("m1", true)], &third);
    h2.engine.select_runtime_model("p1", "m1").unwrap();
    h2.wait_until("the new instance is really asked", || third.requests() == 1)
        .await;
    assert_eq!(h2.engine.current_state().events.len(), 2);
}

/// The intended 3.2.0 compatibility: the first instance of an identity at revision 0 still uses the published id, so a
/// verdict persisted for it is read after a restart.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_first_instance_keeps_the_published_identity_across_a_restart() {
    let h1 = run(true, None).await;
    let first = Fake::new("same");
    register(&h1, "p1", &[("m1", true)], &first);
    h1.engine.select_runtime_model("p1", "m1").unwrap();
    h1.wait_for_state(|s| s.events.len() == 1).await;
    h1.settle().await;
    h1.engine.send(EngineCommand::Stop).await;
    let h2 = EngineHarness::with(HarnessOptions {
        runtime_providers: true,
        inference_enabled: true,
        directory: Some(h1.directory.clone()),
        accounts: look_alikes(2),
        ..HarnessOptions::default()
    })
    .await;
    h2.engine.send(EngineCommand::Start).await;
    h2.wait_for_state(|s| s.statuses.len() == 2).await;
    let again = Fake::new("different");
    register(&h2, "p1", &[("m1", true)], &again);
    h2.engine.select_runtime_model("p1", "m1").unwrap();
    h2.wait_for_state(|s| s.events.len() == 1).await;
    h2.settle().await;
    assert_eq!(again.requests(), 0, "served from the persisted verdict");
}

async fn restart(previous: &EngineHarness) -> EngineHarness {
    previous.engine.send(EngineCommand::Stop).await;
    let next = EngineHarness::with(HarnessOptions {
        runtime_providers: true,
        inference_enabled: true,
        directory: Some(previous.directory.clone()),
        accounts: look_alikes(2),
        ..HarnessOptions::default()
    })
    .await;
    next.engine.send(EngineCommand::Start).await;
    next.wait_for_state(|s| s.statuses.len() == 2).await;
    next
}

/// Persisted-removal finding: a removed first instance must not regain its persisted verdict after a restart and a
/// fresh registration of the same provider, model and revision.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_removed_first_instance_does_not_regain_its_verdict_after_a_restart() {
    let h1 = run(true, None).await;
    let old = Fake::new("same");
    register(&h1, "p1", &[("m1", true)], &old);
    h1.engine.select_runtime_model("p1", "m1").unwrap();
    h1.wait_for_state(|s| s.events.len() == 1).await;
    h1.settle().await;
    assert!(
        saved(&h1).contains("\"same\""),
        "the old verdict is persisted"
    );
    h1.engine.remove_runtime_provider("p1").unwrap();
    h1.settle().await;
    assert!(
        !saved(&h1).contains("\"same\""),
        "removal purged the persisted verdict"
    );
    let h2 = restart(&h1).await;
    let fresh = Fake::new("different");
    register(&h2, "p1", &[("m1", true)], &fresh);
    h2.engine.select_runtime_model("p1", "m1").unwrap();
    h2.wait_until("the new provider is really called", || {
        fresh.requests() == 1
    })
    .await;
    h2.settle().await;
    assert_eq!(
        h2.engine.current_state().events.len(),
        2,
        "the old verdict was not replayed"
    );
}

fn verdict_count(h: &EngineHarness) -> usize {
    saved(h).matches("\"answer\"").count()
}

/// The purge covers every model and every revision of the removed provider, and nothing else.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn removal_purges_every_model_and_revision_of_that_provider_only() {
    let h1 = run(true, None).await;
    let other = Fake::new("same");
    register(&h1, "q", &[("m1", true)], &other);
    h1.engine.select_runtime_model("q", "m1").unwrap();
    h1.wait_for_state(|s| s.events.len() == 1).await;
    h1.settle().await;
    assert_eq!(verdict_count(&h1), 1);
    let old = Fake::new("different");
    register(&h1, "p1", &[("m1", true), ("m2", true)], &old);
    h1.engine.select_runtime_model("p1", "m1").unwrap();
    h1.wait_until("m1 asked", || old.requests() == 1).await;
    h1.settle().await;
    h1.engine.select_runtime_model("p1", "m2").unwrap();
    h1.wait_until("m2 asked", || old.requests() == 2).await;
    h1.settle().await;
    let next = Fake::new("different");
    h1.engine
        .replace_runtime_provider(
            provider("p1", 1, &[("m1", true), ("m2", true)]),
            next.clone(),
        )
        .unwrap();
    h1.settle().await;
    h1.engine.select_runtime_model("p1", "m1").unwrap();
    h1.wait_until("revision 1 asked", || next.requests() >= 1)
        .await;
    h1.settle().await;
    assert_eq!(
        verdict_count(&h1),
        3,
        "q, plus p1 at revision 1 for m1 and m2"
    );
    h1.engine.remove_runtime_provider("p1").unwrap();
    h1.settle().await;
    assert_eq!(verdict_count(&h1), 1, "only the unrelated verdict is left");
    assert!(saved(&h1).contains("\"same\""));
    // After a restart the unrelated provider still reads its own verdict and every p1 identity is asked afresh.
    let h2 = restart(&h1).await;
    let again = Fake::new("different");
    register(&h2, "q", &[("m1", true)], &again);
    h2.engine.select_runtime_model("q", "m1").unwrap();
    h2.wait_for_state(|s| s.events.len() == 1).await;
    h2.settle().await;
    assert_eq!(again.requests(), 0, "unrelated cache was not evicted");
    let fresh = Fake::new("different");
    register(&h2, "p1", &[("m1", true), ("m2", true)], &fresh);
    h2.engine.select_runtime_model("p1", "m2").unwrap();
    h2.wait_until("m2 asked afresh", || fresh.requests() == 1)
        .await;
}

/// A failed write is not silent and is retried: the next successful save carries the purged state, and until then the
/// in-memory cache is already purged.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_purge_write_is_retried_by_the_next_save() {
    let h1 = run(true, None).await;
    let old = Fake::new("same");
    register(&h1, "p1", &[("m1", true)], &old);
    h1.engine.select_runtime_model("p1", "m1").unwrap();
    h1.wait_for_state(|s| s.events.len() == 1).await;
    h1.settle().await;
    let file = h1.dedup_file();
    let kept = std::fs::read_to_string(&file).unwrap();
    // Make the write fail: a directory sits where the file goes.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    h1.engine.remove_runtime_provider("p1").unwrap();
    h1.settle().await;
    assert!(file.is_dir(), "the write failed");
    assert_eq!(
        h1.engine.current_state().events.len(),
        2,
        "purged in memory"
    );
    // The disk recovers; the next save (any dedup persist) writes the purged state.
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, &kept).unwrap();
    let other = Fake::new("different");
    register(&h1, "q", &[("m1", true)], &other);
    h1.engine.select_runtime_model("q", "m1").unwrap();
    h1.wait_until("q asked", || other.requests() == 1).await;
    h1.settle().await;
    assert!(
        !saved(&h1).contains("\"same\""),
        "the retried save carries the purge"
    );
}

/// A removal before `Start` cannot purge what is not loaded yet; `Start` applies it after loading.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_removal_before_start_purges_the_persisted_verdict_when_it_loads() {
    let h1 = run(true, None).await;
    let old = Fake::new("same");
    register(&h1, "p1", &[("m1", true)], &old);
    h1.engine.select_runtime_model("p1", "m1").unwrap();
    h1.wait_for_state(|s| s.events.len() == 1).await;
    h1.settle().await;
    h1.engine.send(EngineCommand::Stop).await;
    let h2 = EngineHarness::with(HarnessOptions {
        runtime_providers: true,
        inference_enabled: true,
        directory: Some(h1.directory.clone()),
        accounts: look_alikes(2),
        ..HarnessOptions::default()
    })
    .await;
    register(&h2, "p1", &[("m1", true)], &Fake::new("same"));
    h2.engine.remove_runtime_provider("p1").unwrap();
    h2.engine.send(EngineCommand::Start).await;
    h2.wait_for_state(|s| s.statuses.len() == 2).await;
    h2.settle().await;
    assert!(!saved(&h2).contains("\"same\""), "purged at load");
}

// ---- Durability of a removal (Durable / PurgePending, flush, Stop, before Start) ----

/// A first instance with a persisted verdict "same" for `p1`/`m1`, on a running engine over `look_alikes(2)`.
async fn with_persisted_verdict() -> (EngineHarness, String) {
    let h = run(true, None).await;
    let old = Fake::new("same");
    register(&h, "p1", &[("m1", true)], &old);
    h.engine.select_runtime_model("p1", "m1").unwrap();
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    let kept = saved(&h);
    assert!(kept.contains("\"same\""), "the old verdict is persisted");
    (h, kept)
}

/// Makes every write of the dedup file fail: a directory sits where the file goes.
fn break_disk(h: &EngineHarness) {
    let file = h.dedup_file();
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir(&file).unwrap();
}

/// The disk recovers, holding `content` (what an earlier successful write left).
fn heal_disk(h: &EngineHarness, content: &str) {
    let file = h.dedup_file();
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, content).unwrap();
}

/// A fresh engine on the same data directory registers the same ids with a different provider and selects it; true
/// when that provider was really called (the removed instance's verdict was not replayed).
async fn restart_calls_the_fresh_provider(previous: &EngineHarness) -> bool {
    let h2 = restart(previous).await;
    let fresh = Fake::new("different");
    register(&h2, "p1", &[("m1", true)], &fresh);
    h2.engine.select_runtime_model("p1", "m1").unwrap();
    h2.wait_for_state(|s| !s.events.is_empty()).await;
    h2.settle().await;
    fresh.requests() == 1
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_healthy_removal_is_durable_and_a_restart_calls_the_fresh_provider() {
    let (h, _) = with_persisted_verdict().await;
    assert_eq!(
        h.engine.remove_runtime_provider("p1").unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(!saved(&h).contains("\"same\""));
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(restart_calls_the_fresh_provider(&h).await);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_healthy_replacement_is_durable_and_purges() {
    let (h, _) = with_persisted_verdict().await;
    let next = Fake::new("different");
    assert_eq!(
        h.engine
            .replace_runtime_provider(provider("p1", 1, &[("m1", true)]), next)
            .unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(!saved(&h).contains("\"same\""));
    assert!(restart_calls_the_fresh_provider(&h).await);
}

/// A failed write is `PurgePending`, never `Durable`: the registry change is complete (live no-vote, selection cleared,
/// in-memory purge) and a plain `Err` is not used for a partly applied change.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_save_is_pending_not_durable_and_a_later_flush_makes_it_durable() {
    let (h, kept) = with_persisted_verdict().await;
    break_disk(&h);
    let removed = h.engine.remove_runtime_provider("p1").unwrap();
    assert_eq!(removed, RuntimeProviderChange::PurgePending);
    let snapshot = h.engine.runtime_provider_snapshot().unwrap();
    assert!(snapshot.providers.is_empty() && snapshot.selection.is_none());
    assert_eq!(h.engine.current_state().events.len(), 2, "purged in memory");
    // Still failing: the flush says so and does not claim success.
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::PurgePending
    );
    heal_disk(&h, &kept);
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(!saved(&h).contains("\"same\""));
    assert!(restart_calls_the_fresh_provider(&h).await);
}

/// The reviewer's probe 1: a failed write, then an orderly Stop and a restart, is never acknowledged `Durable`.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_save_followed_by_stop_is_never_acknowledged_durable() {
    let (h, kept) = with_persisted_verdict().await;
    break_disk(&h);
    assert_eq!(
        h.engine.remove_runtime_provider("p1").unwrap(),
        RuntimeProviderChange::PurgePending
    );
    h.engine.send(EngineCommand::Stop).await;
    // The final write failed too; the disk recovers but a stopped engine never writes again.
    heal_disk(&h, &kept);
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::PurgePending,
        "a stopped engine cannot make the purge durable and must not say it did"
    );
    assert!(saved(&h).contains("\"same\""), "nothing was written");
}

/// Stop tries a final write: when the disk recovered before Stop, the pending purge becomes durable.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn stop_makes_a_pending_purge_durable_when_the_disk_has_recovered() {
    let (h, kept) = with_persisted_verdict().await;
    break_disk(&h);
    assert_eq!(
        h.engine.remove_runtime_provider("p1").unwrap(),
        RuntimeProviderChange::PurgePending
    );
    heal_disk(&h, &kept);
    h.engine.send(EngineCommand::Stop).await;
    assert!(!saved(&h).contains("\"same\""), "the final write landed");
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(restart_calls_the_fresh_provider(&h).await);
}

/// A second Stop keeps the outcome frozen by the first, so a durable purge is not reported pending again.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_repeated_stop_keeps_the_first_durable_outcome() {
    let (h, _) = with_persisted_verdict().await;
    h.engine.send(EngineCommand::Stop).await;
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable
    );
    h.engine.send(EngineCommand::Stop).await;
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable,
        "a repeated Stop keeps the first outcome"
    );
}

/// After Stop a removal or replacement is refused with no change at all.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn removal_and_replacement_after_stop_are_refused_without_effect() {
    let (h, _) = with_persisted_verdict().await;
    h.engine.send(EngineCommand::Stop).await;
    let before = h.engine.runtime_provider_snapshot().unwrap();
    assert_eq!(
        h.engine.remove_runtime_provider("p1"),
        Err(RuntimeProviderError::Stopped)
    );
    assert_eq!(
        h.engine
            .replace_runtime_provider(provider("p1", 1, &[("m1", true)]), Fake::new("x")),
        Err(RuntimeProviderError::Stopped)
    );
    assert_eq!(h.engine.runtime_provider_snapshot().unwrap(), before);
    assert!(saved(&h).contains("\"same\""), "nothing was purged");
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable,
        "nothing is owed: the refused calls changed nothing"
    );
}

/// A second engine on the previous one's data directory that has not been started.
async fn unstarted_after(previous: &EngineHarness) -> EngineHarness {
    previous.engine.send(EngineCommand::Stop).await;
    EngineHarness::with(HarnessOptions {
        runtime_providers: true,
        inference_enabled: true,
        directory: Some(previous.directory.clone()),
        accounts: look_alikes(2),
        ..HarnessOptions::default()
    })
    .await
}

/// Before `Start` nothing is loaded, so a removal is `PurgePending` and so is a flush, until `Start` has loaded and
/// written the purged state.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_removal_before_start_is_pending_until_start_has_written_the_purge() {
    let (h1, _) = with_persisted_verdict().await;
    let h2 = unstarted_after(&h1).await;
    register(&h2, "p1", &[("m1", true)], &Fake::new("same"));
    assert_eq!(
        h2.engine.remove_runtime_provider("p1").unwrap(),
        RuntimeProviderChange::PurgePending
    );
    assert_eq!(
        h2.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::PurgePending
    );
    assert!(saved(&h2).contains("\"same\""), "nothing loaded yet");
    h2.engine.send(EngineCommand::Start).await;
    h2.wait_for_state(|s| s.statuses.len() == 2).await;
    h2.settle().await;
    assert_eq!(
        h2.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(!saved(&h2).contains("\"same\""));
    assert!(restart_calls_the_fresh_provider(&h2).await);
}

/// Makes the dedup file readable but every write fail (its directory is read-only); returns the permissions to restore.
/// Unix only: the behaviour under test (a failed write at `Start`) does not depend on the platform.
#[cfg(unix)]
fn lock_directory(h: &EngineHarness) -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    let directory = h.dedup_file().parent().unwrap().to_path_buf();
    let original = std::fs::metadata(&directory).unwrap().permissions();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();
    original
}

/// A failed write at `Start` keeps the pre-start removal pending until a flush gets through.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_write_at_start_keeps_a_pre_start_removal_pending() {
    let (h1, _) = with_persisted_verdict().await;
    let h2 = unstarted_after(&h1).await;
    register(&h2, "p1", &[("m1", true)], &Fake::new("same"));
    assert_eq!(
        h2.engine.remove_runtime_provider("p1").unwrap(),
        RuntimeProviderChange::PurgePending
    );
    let original = lock_directory(&h2);
    h2.engine.send(EngineCommand::Start).await;
    h2.wait_for_state(|s| s.statuses.len() == 2).await;
    h2.settle().await;
    assert!(saved(&h2).contains("\"same\""), "Start could not write");
    assert_eq!(
        h2.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::PurgePending
    );
    let directory = h2.dedup_file().parent().unwrap().to_path_buf();
    std::fs::set_permissions(&directory, original).unwrap();
    assert_eq!(
        h2.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(!saved(&h2).contains("\"same\""));
    assert!(restart_calls_the_fresh_provider(&h2).await);
}

/// The same instance that was never removed keeps the published identity across a restart (compat), and a flush on an
/// engine with nothing owed is `Durable`.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_never_removed_instance_is_unaffected_and_has_nothing_owed() {
    let (h, _) = with_persisted_verdict().await;
    assert_eq!(
        h.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(
        !restart_calls_the_fresh_provider(&h).await,
        "served from the persisted verdict, as in 3.2.0"
    );
}

// ---- A dedup state file that exists but cannot be read at Start ----

/// The warnings the dedup store reported so far.
fn dedup_warnings(h: &EngineHarness) -> usize {
    h.diagnostics
        .get()
        .iter()
        .filter(|d| d.category == "dedup" && d.message.contains("could not be read"))
        .count()
}

/// An unreadable (not missing, not corrupt) state file at `Start` is an unknown baseline: a first-instance removal
/// that has nothing in memory to drop must not report `Durable` before a write has really replaced the file.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_unreadable_state_file_at_start_is_not_durable_until_a_write_succeeds() {
    let (h1, kept) = with_persisted_verdict().await;
    let h2 = unstarted_after(&h1).await;
    break_disk(&h2); // a directory where the file goes: it exists, and reading it fails
    h2.engine.send(EngineCommand::Start).await;
    h2.wait_for_state(|s| s.statuses.len() == 2).await;
    h2.settle().await;
    register(&h2, "p1", &[("m1", true)], &Fake::new("same"));
    assert_eq!(
        h2.engine.remove_runtime_provider("p1").unwrap(),
        RuntimeProviderChange::PurgePending,
        "nothing was read, so nothing proves the old verdict is gone"
    );
    assert_eq!(
        h2.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::PurgePending
    );
    heal_disk(&h2, &kept); // the disk recovers still holding the old verdict
    assert_eq!(
        h2.engine.flush_runtime_provider_purge().unwrap(),
        RuntimeProviderChange::Durable
    );
    assert!(!saved(&h2).contains("\"same\""), "the write replaced it");
    // (b) a restart after that completes does not replay the old verdict
    assert!(restart_calls_the_fresh_provider(&h2).await);
}

/// A missing file keeps today's behaviour: nothing is owed, the removal is `Durable`, and nothing was written.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_missing_state_file_at_start_keeps_a_removal_durable() {
    let h = run(true, None).await;
    assert!(!h.dedup_file().exists());
    register(&h, "p1", &[("m1", true)], &Fake::new("same"));
    assert_eq!(
        h.engine.remove_runtime_provider("p1").unwrap(),
        RuntimeProviderChange::Durable
    );
    assert_eq!(dedup_warnings(&h), 0);
}

/// A corrupt file is reported as today and is not fatal; the engine runs and the next persist replaces the corrupt
/// bytes with valid state (it cannot bring back anything: nothing was read from it).
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_corrupt_state_file_is_reported_not_fatal_and_is_rewritten() {
    let (h1, _) = with_persisted_verdict().await;
    let h2 = unstarted_after(&h1).await;
    std::fs::write(h2.dedup_file(), "{ not json").unwrap();
    h2.engine.send(EngineCommand::Start).await;
    h2.wait_for_state(|s| s.statuses.len() == 2).await;
    h2.settle().await;
    assert_eq!(dedup_warnings(&h2), 1, "reported once, as before");
    register(&h2, "p1", &[("m1", true)], &Fake::new("same"));
    assert_eq!(
        h2.engine.remove_runtime_provider("p1").unwrap(),
        RuntimeProviderChange::Durable,
        "Start already replaced the corrupt file"
    );
    let text = saved(&h2);
    assert!(serde_json::from_str::<serde_json::Value>(&text).is_ok());
    assert!(!text.contains("\"same\""));
    assert!(restart_calls_the_fresh_provider(&h2).await);
}

#[cfg(unix)]
mod issue_185 {
    use super::*;
    use serde_json::Value;
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    struct RestoreAccess(PathBuf, fs::Permissions);

    impl RestoreAccess {
        fn mode(path: &Path, mode: u32) -> Self {
            let guard = Self(path.to_owned(), fs::metadata(path).unwrap().permissions());
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            guard
        }

        fn deny(path: &Path) -> Self {
            Self::mode(path, 0o000)
        }
    }

    fn typed_id(provider: &str, model: &str) -> String {
        format!(
            "typed:27:timetug.same_appointment.v1:r1:fe6c6f978dfd960cd:{}:{}:{}:{}",
            provider.len(),
            provider,
            model.len(),
            model,
        )
    }

    /// A stopped engine over the seeded `p1`/`q` verdicts, with the committed lesson file injected and its bytes saved.
    /// Returns the seeding harness so its temporary directory outlives the returned copy.
    async fn seed_with_q_and_lessons() -> (EngineHarness, EngineHarness, Value, String, String) {
        let (seed, _) = with_persisted_verdict().await;
        let unrelated = Fake::new("different");
        register(&seed, "q", &[("m1", true)], &unrelated);
        seed.engine.select_runtime_model("q", "m1").unwrap();
        seed.wait_until("q answers", || unrelated.requests() == 1)
            .await;
        seed.settle().await;
        let running = unstarted_after(&seed).await;
        let path = running.dedup_file();
        let mut initial: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let entries = initial["verdicts"]["entries"].as_object().unwrap();
        let target = entries
            .iter()
            .find(|(_, v)| v["answer"] == "same")
            .unwrap()
            .0
            .clone();
        let other = entries
            .iter()
            .find(|(_, v)| v["answer"] == "different")
            .unwrap()
            .0
            .clone();
        let fixture: Value =
            serde_json::from_str(include_str!("../../../../fixtures/engine/dedup-state.json"))
                .unwrap();
        initial["lessons"] = fixture["lessons"].clone();
        initial["lessons"]["lessons"][0]["lastUsed"] =
            initial["verdicts"]["entries"][&target]["decidedAt"].clone();
        let original = serde_json::to_vec(&initial).unwrap();
        fs::write(&path, &original).unwrap();
        (seed, running, initial, target, other)
    }

    impl Drop for RestoreAccess {
        fn drop(&mut self) {
            fs::set_permissions(&self.0, self.1.clone()).expect("restore synthetic fixture access");
        }
    }

    #[derive(Debug)]
    enum Startup {
        Healthy,
        DeniedParent,
        DeniedFile,
    }

    async fn exercise(startup: Startup) {
        let (seed, _) = with_persisted_verdict().await;
        let unrelated = Fake::new("different");
        register(&seed, "q", &[("m1", true)], &unrelated);
        seed.engine.select_runtime_model("q", "m1").unwrap();
        seed.wait_until("q answers", || unrelated.requests() == 1)
            .await;
        seed.settle().await;
        let running = unstarted_after(&seed).await;
        let path = running.dedup_file();

        // Keep the independent lesson current without teaching a rule for the provider pair.
        let mut initial: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let entries = initial["verdicts"]["entries"].as_object().unwrap();
        assert_eq!(entries.len(), 2);
        let target = entries
            .iter()
            .find(|(_, v)| v["answer"] == "same")
            .unwrap()
            .0
            .clone();
        let other = entries
            .iter()
            .find(|(_, v)| v["answer"] == "different")
            .unwrap()
            .0
            .clone();
        let fixture: Value =
            serde_json::from_str(include_str!("../../../../fixtures/engine/dedup-state.json"))
                .unwrap();
        initial["lessons"] = fixture["lessons"].clone();
        initial["lessons"]["lessons"][0]["lastUsed"] =
            initial["verdicts"]["entries"][&target]["decidedAt"].clone();
        let original = serde_json::to_vec(&initial).unwrap();
        fs::write(&path, &original).unwrap();

        let guard = match startup {
            Startup::Healthy => None,
            Startup::DeniedParent => Some(RestoreAccess::deny(path.parent().unwrap())),
            Startup::DeniedFile => Some(RestoreAccess::deny(&path)),
        };
        if guard.is_some() {
            assert_eq!(
                fs::read(&path).unwrap_err().kind(),
                ErrorKind::PermissionDenied
            );
        }
        running.engine.send(EngineCommand::Start).await;
        // Denying traversal also hides accounts.json until restart.
        match startup {
            Startup::DeniedParent => {
                running.wait_for_state(|s| s.revision > 0).await;
            }
            _ => {
                running.wait_for_state(|s| s.statuses.len() == 2).await;
            }
        }
        running.settle().await;
        drop(guard);

        let after_start = fs::read(&path).unwrap();
        register(&running, "p1", &[("m1", true)], &Fake::new("same"));
        let removal = running.engine.remove_runtime_provider("p1").unwrap();
        let after_remove = fs::read(&path).unwrap();
        let flush = running.engine.flush_runtime_provider_purge().unwrap();
        let after_flush = fs::read(&path).unwrap();
        let observed = |bytes: &[u8]| {
            let data: Value = serde_json::from_slice(bytes).unwrap();
            let answers = &data["verdicts"]["entries"];
            (
                answers.get(&target).is_some(),
                answers[&other] == initial["verdicts"]["entries"][&other],
                data["lessons"] == initial["lessons"],
            )
        };

        let next = restart(&running).await;
        let fresh = Fake::new("different");
        register(&next, "p1", &[("m1", true)], &fresh);
        next.engine.select_runtime_model("p1", "m1").unwrap();
        next.settle().await;
        let event_count = next.engine.current_state().events.len();
        let q = Fake::new("same");
        register(&next, "q", &[("m1", true)], &q);
        next.engine.select_runtime_model("q", "m1").unwrap();
        next.settle().await;
        next.engine.send(EngineCommand::Stop).await;

        assert_eq!(
            observed(&after_start),
            (true, true, true),
            "preserve all saved data at startup"
        );
        assert_eq!(removal, RuntimeProviderChange::Durable);
        assert_eq!(
            observed(&after_remove),
            (false, true, true),
            "purge p1 only"
        );
        assert_eq!(flush, RuntimeProviderChange::Durable);
        assert_eq!(observed(&after_flush), (false, true, true));
        assert_eq!((fresh.requests(), event_count, q.requests()), (1, 2, 0));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn healthy_startup() {
        exercise(Startup::Healthy).await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn parent_traversal_denied() {
        exercise(Startup::DeniedParent).await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn only_file_read_denied() {
        exercise(Startup::DeniedFile).await;
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn prolonged_outage_retries_automatically_and_survives_a_failed_first_write() {
        use std::time::Duration;
        let (_seed, running, initial, target, other) = seed_with_q_and_lessons().await;
        let path = running.dedup_file();
        let original = fs::read(&path).unwrap();
        let denied = RestoreAccess::deny(path.parent().unwrap());
        assert_eq!(
            fs::read(&path).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        running.engine.send(EngineCommand::Start).await;
        running.wait_for_state(|s| s.revision > 0).await;
        running.settle().await;
        register(&running, "p1", &[("m1", true)], &Fake::new("same"));
        assert_eq!(
            running.engine.remove_runtime_provider("p1").unwrap(),
            RuntimeProviderChange::PurgePending
        );
        assert_eq!(
            running.engine.flush_runtime_provider_purge().unwrap(),
            RuntimeProviderChange::PurgePending
        );
        // Let the one retry task advance through several intervals while access is still denied.
        for _ in 0..8 {
            tokio::time::advance(Duration::from_secs(30)).await;
            running.settle().await;
        }
        drop(denied);
        assert_eq!(
            fs::read(&path).unwrap(),
            original,
            "denied startup and retries preserved the original bytes"
        );

        // Reads recover, but the first successful restore's write fails because the directory is read-only.
        let read_only = RestoreAccess::mode(path.parent().unwrap(), 0o555);
        for _ in 0..6 {
            tokio::time::advance(Duration::from_secs(60)).await;
            running.settle().await;
        }
        assert_eq!(
            fs::read(&path).unwrap(),
            original,
            "the failed first write preserved the verified bytes"
        );
        assert_eq!(
            running.engine.flush_runtime_provider_purge().unwrap(),
            RuntimeProviderChange::PurgePending
        );
        drop(read_only);
        // With no user command after restoring access, the retry saves the latest complete live state.
        for _ in 0..4 {
            tokio::time::advance(Duration::from_secs(60)).await;
            running.settle().await;
        }
        let after_bytes = fs::read(&path).unwrap();
        let after: Value = serde_json::from_slice(&after_bytes).unwrap();
        assert!(after["verdicts"]["entries"].get(&target).is_none());
        assert_eq!(
            after["verdicts"]["entries"][&other],
            initial["verdicts"]["entries"][&other]
        );
        assert_eq!(after["lessons"], initial["lessons"]);
        assert_eq!(
            running.engine.flush_runtime_provider_purge().unwrap(),
            RuntimeProviderChange::Durable
        );

        let next = restart(&running).await;
        let fresh = Fake::new("different");
        register(&next, "p1", &[("m1", true)], &fresh);
        next.engine.select_runtime_model("p1", "m1").unwrap();
        next.wait_until("fresh p1 asked", || fresh.requests() == 1)
            .await;
        next.settle().await;
        let q = Fake::new("same");
        register(&next, "q", &[("m1", true)], &q);
        next.engine.select_runtime_model("q", "m1").unwrap();
        next.settle().await;
        assert_eq!((fresh.requests(), q.requests()), (1, 0));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn clear_during_denial_excludes_old_data_but_keeps_later_learning() {
        let (_seed, running, initial, _target, _other) = seed_with_q_and_lessons().await;
        let path = running.dedup_file();
        let original = fs::read(&path).unwrap();
        let denied = RestoreAccess::deny(&path);
        running.engine.send(EngineCommand::Start).await;
        running.wait_for_state(|s| s.statuses.len() == 2).await;
        running.settle().await;
        running.engine.send(EngineCommand::ForgetCorrections).await;
        running.settle().await;
        let events = running.engine.current_state().events;
        assert_eq!(events.len(), 2);
        running
            .engine
            .send(EngineCommand::Merge(events[0].clone(), events[1].clone()))
            .await;
        running.settle().await;
        drop(denied);
        assert_eq!(
            fs::read(&path).unwrap(),
            original,
            "a clear does not write while the baseline is unknown"
        );
        assert_eq!(
            running.engine.flush_runtime_provider_purge().unwrap(),
            RuntimeProviderChange::Durable
        );
        let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(after["lessons"]["lessons"].as_array().unwrap().len(), 1);
        assert_ne!(after["lessons"], initial["lessons"]);
        assert!(after["verdicts"]["entries"].as_object().unwrap().is_empty());
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn upgrade_fixture_preserves_lessons_and_unrelated_verdicts_through_purge() {
        let (seed, _) = with_persisted_verdict().await;
        let unrelated = Fake::new("different");
        register(&seed, "q", &[("m1", true)], &unrelated);
        seed.engine.select_runtime_model("q", "m1").unwrap();
        seed.wait_until("q answers", || unrelated.requests() == 1)
            .await;
        seed.settle().await;
        let running = unstarted_after(&seed).await;
        let path = running.dedup_file();
        let mut initial: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let (real_p1, real_q, decided) = {
            let entries = initial["verdicts"]["entries"].as_object().unwrap();
            let p1 = entries
                .iter()
                .find(|(_, v)| v["answer"] == "same")
                .unwrap()
                .0
                .clone();
            let q = entries
                .iter()
                .find(|(_, v)| v["answer"] == "different")
                .unwrap()
                .0
                .clone();
            let decided = entries[&p1]["decidedAt"].clone();
            (p1, q, decided)
        };
        {
            let entries = initial["verdicts"]["entries"].as_object_mut().unwrap();
            let mut add = |key: &str, engine_id: String| {
                entries.insert(
                    key.to_string(),
                    serde_json::json!({
                        "answer": "same",
                        "decidedAt": decided.clone(),
                        "end": decided.clone(),
                        "engine": {"id": engine_id, "displayName": "fixture", "isOnDevice": true}
                    }),
                );
            };
            add("j2-upgrade-p1-m2", typed_id("p1", "m2"));
            add("j2-upgrade-p1-r2", typed_id("p1\u{1f}2", "m1"));
            add(
                "j2-upgrade-p1-instance",
                typed_id("p1\u{1f}1\u{1e}tag", "m1"),
            );
            add("j2-upgrade-p10", typed_id("p10", "m1"));
            add("j2-upgrade-q-other-model", typed_id("q", "m2"));
            add("j2-upgrade-legacy", "legacy-ai".to_string());
        }
        let fixture: Value =
            serde_json::from_str(include_str!("../../../../fixtures/engine/dedup-state.json"))
                .unwrap();
        let mut lesson_merge = fixture["lessons"]["lessons"][0].clone();
        lesson_merge["lastUsed"] = decided.clone();
        let mut lesson_separate = lesson_merge.clone();
        lesson_separate["titleA"] = Value::String("sample c".into());
        lesson_separate["titleB"] = Value::String("sample c".into());
        lesson_separate["calendarKeyA"] = Value::String("s/x".into());
        lesson_separate["calendarKeyB"] = Value::String("s/x".into());
        lesson_separate["contentKeyA"] = Value::String("occ-1".into());
        lesson_separate["contentKeyB"] = Value::String("occ-2".into());
        lesson_separate["decision"] = Value::String("different".into());
        initial["lessons"]["lessons"] = serde_json::json!([lesson_merge, lesson_separate]);
        let expected: timetug_core::DedupState = serde_json::from_value(initial.clone()).unwrap();
        let original = serde_json::to_vec(&initial).unwrap();
        let p1_old = [
            real_p1.clone(),
            "j2-upgrade-p1-m2".to_string(),
            "j2-upgrade-p1-r2".to_string(),
            "j2-upgrade-p1-instance".to_string(),
        ];
        let survivors = [
            real_q.clone(),
            "j2-upgrade-p10".to_string(),
            "j2-upgrade-q-other-model".to_string(),
            "j2-upgrade-legacy".to_string(),
        ];
        let assert_purged = |state: &timetug_core::DedupState| {
            assert_eq!(
                state.lessons, expected.lessons,
                "both lessons preserved in order"
            );
            for id in &p1_old {
                assert!(state.verdicts.entry_for(id).is_none(), "old p1 {id} purged");
            }
            for id in &survivors {
                assert_eq!(
                    state.verdicts.entry_for(id),
                    expected.verdicts.entry_for(id),
                    "unrelated verdict {id} preserved"
                );
            }
        };

        // Healthy upgrade read and selective purge.
        fs::write(&path, &original).unwrap();
        running.engine.send(EngineCommand::Start).await;
        running.wait_for_state(|s| s.statuses.len() == 2).await;
        running.settle().await;
        let healthy: timetug_core::DedupState =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            healthy, expected,
            "healthy upgrade read preserves every record"
        );
        register(&running, "p1", &[("m1", true)], &Fake::new("same"));
        assert_eq!(
            running.engine.remove_runtime_provider("p1").unwrap(),
            RuntimeProviderChange::Durable
        );
        let after: timetug_core::DedupState =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_purged(&after);

        // Restart: fresh p1 asks again, unrelated q uses its saved verdict.
        let next = restart(&running).await;
        let fresh = Fake::new("different");
        register(&next, "p1", &[("m1", true)], &fresh);
        next.engine.select_runtime_model("p1", "m1").unwrap();
        next.wait_until("fresh p1 asked", || fresh.requests() == 1)
            .await;
        next.settle().await;
        let q = Fake::new("same");
        register(&next, "q", &[("m1", true)], &q);
        next.engine.select_runtime_model("q", "m1").unwrap();
        next.settle().await;
        assert_eq!((fresh.requests(), q.requests()), (1, 0));

        // Denied startup on another fresh copy of the same upgrade fixture recovers selectively.
        let denied = unstarted_after(&next).await;
        let denied_path = denied.dedup_file();
        fs::write(&denied_path, &original).unwrap();
        let guard = RestoreAccess::deny(denied_path.parent().unwrap());
        assert_eq!(
            fs::read(&denied_path).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        denied.engine.send(EngineCommand::Start).await;
        denied.wait_for_state(|s| s.revision > 0).await;
        denied.settle().await;
        drop(guard);
        assert_eq!(
            fs::read(&denied_path).unwrap(),
            original,
            "denied startup preserved the upgrade fixture bytes"
        );
        register(&denied, "p1", &[("m1", true)], &Fake::new("same"));
        assert_eq!(
            denied.engine.remove_runtime_provider("p1").unwrap(),
            RuntimeProviderChange::Durable
        );
        let recovered: timetug_core::DedupState =
            serde_json::from_slice(&fs::read(&denied_path).unwrap()).unwrap();
        assert_purged(&recovered);
    }
}
