//! Remote providers in the runtime registry (TimeTug #169, ADR 0024): manageable without consent, selectable and
//! dispatched only with it. Every transport here is a fake; nothing leaves the process.

use std::sync::Arc;

use async_trait::async_trait;
use timetug_core::InferenceStatus;

use super::support::LockedBox;
use super::support::account_fakes::Gate;
use super::support::engine_harness::{EngineHarness, HarnessOptions, sample};
use crate::command::EngineCommand;
use crate::inference::local_decision::{LocalDecisionProvider, LocalDecisionRequest};
use crate::inference::provider_registry::{RuntimeModel, RuntimeProvider, RuntimeProviderError};
use crate::inference::remote_provider::{
    RemoteProtocol, RemoteRegistration, RemoteRequest, RemoteResponse, RemoteTestOutcome,
    RemoteTransport, RemoteTransportError,
};

const ENDPOINT: &str = "https://api.example.invalid/v1/responses";

type Reply = Result<RemoteResponse, RemoteTransportError>;

struct Wire {
    reply: LockedBox<Reply>,
    gate: Option<Arc<Gate>>,
    sent: LockedBox<Vec<RemoteRequest>>,
    cancelled: LockedBox<usize>,
}

struct DropFlag<'a>(&'a Wire, bool);

impl Drop for DropFlag<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.cancelled.mutate(|n| *n += 1);
        }
    }
}

#[async_trait]
impl RemoteTransport for Wire {
    async fn send(&self, request: RemoteRequest) -> Reply {
        self.sent.mutate(|all| all.push(request));
        let mut flag = DropFlag(self, false);
        if let Some(gate) = &self.gate {
            gate.wait().await;
        }
        flag.1 = true;
        self.reply.get()
    }
}

fn openai(status: u16, text: &str) -> Reply {
    let body = serde_json::json!({
        "status": "completed",
        "output": [{ "type": "message", "content": [{ "type": "output_text", "text": text }] }],
    });
    Ok(RemoteResponse {
        status,
        body: body.to_string().into_bytes(),
    })
}

fn same() -> Reply {
    openai(200, r#"{"choice":"same"}"#)
}

fn wire(reply: Reply, gate: Option<Arc<Gate>>) -> Arc<Wire> {
    Arc::new(Wire {
        reply: LockedBox::new(reply),
        gate,
        sent: LockedBox::new(Vec::new()),
        cancelled: LockedBox::new(0),
    })
}

impl Wire {
    fn calls(&self) -> usize {
        self.sent.get().len()
    }
}

fn registration(endpoint: &str) -> RemoteRegistration {
    RemoteRegistration {
        provider_id: "cloud".into(),
        revision: 0,
        protocol: RemoteProtocol::OpenAi,
        endpoint: endpoint.into(),
        model_id: "m".into(),
    }
}

async fn run() -> EngineHarness {
    let h = EngineHarness::with(HarnessOptions {
        accounts: (1..=2)
            .map(|n| (format!("c{n}"), vec![sample(&format!("a{n}"), 3600.0)]))
            .collect(),
        runtime_providers: true,
        inference_enabled: true,
        ..HarnessOptions::default()
    })
    .await;
    h.engine.send(EngineCommand::Start).await;
    h.wait_for_state(|s| s.statuses.len() == 2).await;
    h
}

fn register(h: &EngineHarness, wire: &Arc<Wire>) {
    h.engine
        .register_remote_provider(registration(ENDPOINT), wire.clone())
        .unwrap();
}

fn consent_and_select(h: &EngineHarness) {
    h.engine.set_remote_provider_consent("cloud", true).unwrap();
    h.engine.select_runtime_model("cloud", "m").unwrap();
}

async fn refresh(h: &EngineHarness) {
    h.engine.send(EngineCommand::Refresh).await;
    h.settle().await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn without_consent_a_remote_provider_is_not_selectable_and_nothing_is_sent() {
    let wire = wire(same(), None);
    let h = run().await;
    register(&h, &wire);
    assert_eq!(
        h.engine.select_runtime_model("cloud", "m"),
        Err(RuntimeProviderError::RemoteNotSupported)
    );
    refresh(&h).await;
    assert_eq!(wire.calls(), 0);
    assert_eq!(h.engine.current_state().events.len(), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn with_consent_it_is_selectable_and_judges_from_the_allowlisted_evidence() {
    let wire = wire(same(), None);
    let h = run().await;
    register(&h, &wire);
    consent_and_select(&h);
    h.wait_for_state(|s| s.events.len() == 1).await;
    h.settle().await;
    assert_eq!(wire.calls(), 1);
    let sent = wire.sent.get().remove(0);
    assert_eq!(sent.url, ENDPOINT);
    assert!(
        sent.headers
            .iter()
            .all(|(name, _)| name != "authorization" && name != "x-api-key"),
        "the engine never holds a credential"
    );
    let body = String::from_utf8(sent.body).unwrap();
    assert!(body.contains("titleA") && body.contains("overlapMinutes"));
    for field in ["notes", "attendee", "location", "calendar"] {
        assert!(!body.contains(field), "{field} must not be sent");
    }
    let InferenceStatus::Active(engine) = h.engine.current_state().inference_status else {
        panic!("not active");
    };
    assert!(!engine.is_on_device, "a remote engine says so");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn consent_without_selection_and_a_local_selection_send_nothing_off_the_device() {
    struct Local(LockedBox<usize>);
    #[async_trait]
    impl LocalDecisionProvider for Local {
        async fn decide(&self, _: LocalDecisionRequest) -> Option<String> {
            self.0.mutate(|n| *n += 1);
            Some("different".into())
        }
    }
    let wire = wire(same(), None);
    let h = run().await;
    register(&h, &wire);
    h.engine.set_remote_provider_consent("cloud", true).unwrap();
    refresh(&h).await;
    assert_eq!(wire.calls(), 0, "consent is not selection");
    let local = Arc::new(Local(LockedBox::new(0)));
    h.engine
        .register_runtime_provider(
            RuntimeProvider {
                provider_id: "local".into(),
                revision: 0,
                on_device: true,
                models: vec![RuntimeModel {
                    model_id: "m".into(),
                    available: true,
                    supported: Vec::new(),
                }],
            },
            local.clone(),
        )
        .unwrap();
    h.engine.select_runtime_model("local", "m").unwrap();
    refresh(&h).await;
    assert_eq!(local.0.get(), 1, "the control: something was judged");
    assert_eq!(wire.calls(), 0);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn withdrawing_consent_in_flight_cancels_the_request_and_discards_the_answer() {
    let gate = Arc::new(Gate::new());
    let wire = wire(same(), Some(gate.clone()));
    let h = run().await;
    register(&h, &wire);
    consent_and_select(&h);
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    let withdrawn = tokio::time::Instant::now();
    h.engine
        .set_remote_provider_consent("cloud", false)
        .unwrap();
    h.wait_until("the transport future was dropped", || {
        wire.cancelled.get() == 1
    })
    .await;
    assert!(
        withdrawn.elapsed() < std::time::Duration::from_secs(1),
        "the withdrawal dropped it, not the 30 s deadline"
    );
    gate.open().await;
    h.settle().await;
    assert_eq!(wire.calls(), 1);
    assert_eq!(h.engine.current_state().events.len(), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_request_that_never_answers_times_out_without_merging() {
    let gate = Arc::new(Gate::new());
    let wire = wire(same(), Some(gate.clone()));
    let h = run().await;
    register(&h, &wire);
    consent_and_select(&h);
    h.wait_until("the suspended request", || gate.is_waiting_now())
        .await;
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    h.wait_until("the transport future was dropped", || {
        wire.cancelled.get() == 1
    })
    .await;
    assert_eq!(h.engine.current_state().events.len(), 2);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn every_failure_and_unsure_leaves_the_events_unmerged() {
    let replies = [
        ("unsure", openai(200, r#"{"choice":"unsure"}"#)),
        ("off schema", openai(200, r#"{"choice":"maybe"}"#)),
        ("not json", openai(200, "same")),
        ("auth", openai(401, r#"{"choice":"same"}"#)),
        ("rate limit", openai(429, r#"{"choice":"same"}"#)),
        ("offline", Err(RemoteTransportError::Unavailable)),
        ("broken", Err(RemoteTransportError::Failed)),
    ];
    for (name, reply) in replies {
        let wire = wire(reply, None);
        let h = run().await;
        register(&h, &wire);
        consent_and_select(&h);
        h.wait_until("a request", || wire.calls() >= 1).await;
        h.settle().await;
        assert_eq!(h.engine.current_state().events.len(), 2, "{name}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn removal_and_replacement_drop_consent() {
    let wire = wire(same(), None);
    let h = run().await;
    register(&h, &wire);
    h.engine.set_remote_provider_consent("cloud", true).unwrap();
    h.engine.remove_runtime_provider("cloud").unwrap();
    register(&h, &wire);
    assert_eq!(
        h.engine.select_runtime_model("cloud", "m"),
        Err(RuntimeProviderError::RemoteNotSupported)
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn consent_and_registration_refuse_what_they_cannot_honour() {
    let wire = wire(same(), None);
    let h = run().await;
    assert_eq!(
        h.engine.set_remote_provider_consent("cloud", true),
        Err(RuntimeProviderError::UnknownProvider)
    );
    for bad in [
        "http://api.example.invalid/v1",
        "https://u:p@example.invalid/",
    ] {
        assert_eq!(
            h.engine
                .register_remote_provider(registration(bad), wire.clone()),
            Err(RuntimeProviderError::Invalid),
            "{bad}"
        );
    }
    register(&h, &wire);
    assert_eq!(
        h.engine
            .register_remote_provider(registration(ENDPOINT), wire.clone()),
        Err(RuntimeProviderError::Duplicate)
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_connection_test_needs_consent_and_sends_no_calendar_data() {
    let ok = wire(same(), None);
    let h = run().await;
    register(&h, &ok);
    assert_eq!(
        h.engine.test_remote_provider("cloud").await,
        Err(RuntimeProviderError::RemoteNotSupported)
    );
    assert_eq!(ok.calls(), 0);
    h.engine.set_remote_provider_consent("cloud", true).unwrap();
    assert_eq!(
        h.engine.test_remote_provider("cloud").await,
        Ok(RemoteTestOutcome::Succeeded)
    );
    let body = String::from_utf8(ok.sent.get().remove(0).body).unwrap();
    assert!(body.contains("Connection test"));
    assert!(!body.contains(&sample("a1", 3600.0).title));

    for (reply, outcome) in [
        (openai(401, ""), RemoteTestOutcome::ProviderError),
        (openai(200, "nonsense"), RemoteTestOutcome::BadReply),
        (
            Err(RemoteTransportError::Unavailable),
            RemoteTestOutcome::Unreachable,
        ),
    ] {
        ok.reply.mutate(|r| *r = reply);
        assert_eq!(h.engine.test_remote_provider("cloud").await, Ok(outcome));
    }
}

/// Starts a connection test, waits until its transport is suspended, then applies `change`.
async fn test_interrupted_by(change: fn(&EngineHarness)) {
    let gate = Arc::new(Gate::new());
    let wire = wire(same(), Some(gate.clone()));
    let h = run().await;
    register(&h, &wire);
    h.engine.set_remote_provider_consent("cloud", true).unwrap();
    let started = tokio::time::Instant::now();
    let (outcome, ()) = tokio::join!(h.engine.test_remote_provider("cloud"), async {
        h.wait_until("the suspended test", || gate.is_waiting_now())
            .await;
        change(&h);
    });
    assert_eq!(outcome, Err(RuntimeProviderError::RemoteNotSupported));
    assert_eq!(wire.cancelled.get(), 1, "the exchange was dropped");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the change ended it, not the 30 s deadline"
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn withdrawing_consent_cancels_a_connection_test_in_flight() {
    test_interrupted_by(|h| {
        h.engine
            .set_remote_provider_consent("cloud", false)
            .unwrap();
    })
    .await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn removing_a_provider_cancels_its_connection_test_in_flight() {
    test_interrupted_by(|h| {
        h.engine.remove_runtime_provider("cloud").unwrap();
    })
    .await;
}
