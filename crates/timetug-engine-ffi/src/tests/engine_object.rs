//! The `Engine` object with Rust fakes for every host interface: construction (each invalid configuration), the first
//! observer call, a command that changes state, a full iCal-link scenario on the manual clock (account, events, takeover),
//! and the shutdown rules (observer silence, shutdown from inside an observer call, drop without shutdown).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use calendar_core::Timestamp;

use crate::config::{EngineConfig, GoogleClient, MicrosoftClient};
use crate::engine::{ClockChoice, Engine, EngineHostInterfaces};
use crate::errors::{FfiError, HostError};
use crate::host::authorization::{AuthorizationInteraction, OAuthRedirectHandle};
use crate::host::credentials::CredentialStore;
use crate::host::http::HttpTransport;
use crate::host::observer::EngineObserver;
use crate::host::remote_provider::{
    RemoteProtocol, RemoteProviderRegistration, RemoteReply, RemoteRequest, RemoteTestOutcome,
    RemoteTransport,
};
use crate::host::settings_storage::SettingsStorage;
use crate::host::sign_in::SignInPrompting;
use crate::telemetry::{TelemetryChannel, TelemetryConsent, TelemetryOptions, TelemetryPersisted};
use crate::values::ToMirror;
use crate::values::accounts::{CredentialField, CredentialHelp, CredentialSnapshot, Platform};
use crate::values::commands::{EngineCommand, SystemEvent};
use crate::values::events::EngineEvent;
use crate::values::host::{HttpRequest, HttpResponse};
use crate::values::settings::{EngineSettings, SettingsPatch};
use crate::values::state::InferenceStatus;
use crate::values::summary::EngineStateSummary;

use super::host_adapters::{FakeSystem, denied_tokens, warming_text};

const CLOCK_START: i64 = 1_794_650_400; // 2026-11-14T10:00:00Z

fn clock_start() -> Timestamp {
    Timestamp::from_second(CLOCK_START).unwrap()
}

const FEED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:uid-1@example.com\r\nDTSTAMP:20261114T100000Z\r\nDTSTART:20261114T110000Z\r\nDTEND:20261114T113000Z\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

// ---------- fakes ----------

#[derive(Default)]
struct MemoryCredentials(Mutex<HashMap<String, HashMap<String, String>>>);

#[async_trait]
impl CredentialStore for MemoryCredentials {
    async fn secrets(
        &self,
        connection_id: String,
    ) -> Result<Option<HashMap<String, String>>, HostError> {
        Ok(self.0.lock().unwrap().get(&connection_id).cloned())
    }
    async fn set_secrets(
        &self,
        secrets: HashMap<String, String>,
        connection_id: String,
    ) -> Result<(), HostError> {
        self.0.lock().unwrap().insert(connection_id, secrets);
        Ok(())
    }
    async fn remove_secrets(&self, connection_id: String) -> Result<(), HostError> {
        self.0.lock().unwrap().remove(&connection_id);
        Ok(())
    }
    async fn credential_snapshot(
        &self,
        connection_id: String,
    ) -> Result<Option<CredentialSnapshot>, HostError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&connection_id)
            .map(|secrets| CredentialSnapshot {
                secrets: secrets.clone(),
                revision: uuid::Uuid::from_u128(1),
            }))
    }
    async fn update_refresh_token(
        &self,
        _token: String,
        _connection_id: String,
        _expected: uuid::Uuid,
    ) -> Result<bool, HostError> {
        Ok(false)
    }
}

/// A form that types the feed address.
struct LinkInteraction;

#[async_trait]
impl AuthorizationInteraction for LinkInteraction {
    async fn begin_oauth_redirect(&self) -> Result<OAuthRedirectHandle, HostError> {
        Err(HostError::Denied)
    }
    async fn prompt_credentials(
        &self,
        _fields: Vec<CredentialField>,
    ) -> Result<HashMap<String, String>, HostError> {
        Ok(HashMap::from([(
            "link".to_string(),
            "https://feeds.example.com/team.ics".to_string(),
        )]))
    }
}

struct NoPrompt;

#[async_trait]
impl SignInPrompting for NoPrompt {
    async fn prepare(
        &self,
        _title: String,
        _help: Option<CredentialHelp>,
        _values: HashMap<String, String>,
        _error: Option<String>,
    ) {
    }
    async fn last_non_secret_values(&self) -> Option<HashMap<String, String>> {
        None
    }
}

#[derive(Default)]
struct MemorySettings(Mutex<Option<EngineSettings>>);

impl SettingsStorage for MemorySettings {
    fn load(&self) -> EngineSettings {
        self.0
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| timetug_engine::settings::EngineSettings::default().to_mirror())
    }
    fn save(&self, settings: EngineSettings) {
        *self.0.lock().unwrap() = Some(settings);
    }
}

/// Serves the feed for any address.
struct FeedHttp;

#[async_trait]
impl HttpTransport for FeedHttp {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HostError> {
        Ok(HttpResponse {
            status: 200,
            headers: HashMap::from([("content-type".to_string(), "text/calendar".to_string())]),
            body: FEED.as_bytes().to_vec(),
        })
    }
}

type Hook = Arc<dyn Fn(&Observed) + Send + Sync>;

/// Records what the observer saw.
#[derive(Default)]
struct Observed {
    summaries: Mutex<Vec<EngineStateSummary>>,
    events: Mutex<Vec<EngineEvent>>,
    calls: AtomicUsize,
    first_is_state: Mutex<Option<bool>>,
    hook: Mutex<Option<Hook>>,
}

impl Observed {
    fn summaries(&self) -> Vec<EngineStateSummary> {
        self.summaries.lock().unwrap().clone()
    }
    fn events(&self) -> Vec<EngineEvent> {
        self.events.lock().unwrap().clone()
    }
    fn note_first(&self, is_state: bool) {
        self.first_is_state.lock().unwrap().get_or_insert(is_state);
    }
    fn run_hook(&self) {
        let hook = self.hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(self);
        }
    }
}

struct Recorder(Arc<Observed>);

impl EngineObserver for Recorder {
    fn state_changed(&self, summary: EngineStateSummary) {
        self.0.note_first(true);
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        self.0.summaries.lock().unwrap().push(summary);
        self.0.run_hook();
    }
    fn event(&self, event: EngineEvent) {
        self.0.note_first(false);
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        self.0.events.lock().unwrap().push(event);
        self.0.run_hook();
    }
}

/// Keeps the connector events the engine forwards.
#[derive(Default)]
struct ConnectorEvents(Mutex<Vec<crate::values::diagnostics::DiagnosticEvent>>);

impl crate::host::diagnostics::DiagnosticSink for ConnectorEvents {
    fn log(&self, _diagnostic: crate::values::diagnostics::EngineDiagnostic) {}
    fn record(&self, event: crate::values::diagnostics::DiagnosticEvent) {
        self.0.lock().unwrap().push(event);
    }
}

fn interfaces(settings: Arc<MemorySettings>) -> EngineHostInterfaces {
    EngineHostInterfaces {
        credentials: Arc::new(MemoryCredentials::default()),
        authorization: Arc::new(LinkInteraction),
        sign_in: Arc::new(NoPrompt),
        settings,
        http: Arc::new(FeedHttp),
        diagnostics: None,
        text_generator: None,
        external_tokens: None,
        system_calendar: None,
    }
}

fn config(directory: &std::path::Path) -> EngineConfig {
    EngineConfig {
        data_directory: directory.to_string_lossy().into_owned(),
        platform: Platform::Macos,
        google_client: None,
        microsoft_client: None,
        time_zone: "Europe/Berlin".into(),
        ical_days_back: 3,
        ical_days_ahead: 7,
        telemetry: None,
    }
}

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(name: &str) -> TempDir {
        let path = std::env::temp_dir().join(format!(
            "timetug-ffi-{name}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    engine: Arc<Engine>,
    observed: Arc<Observed>,
    settings: Arc<MemorySettings>,
    _dir: TempDir,
}

fn fixture(name: &str) -> Fixture {
    let dir = TempDir::new(name);
    let observed = Arc::new(Observed::default());
    let settings = Arc::new(MemorySettings::default());
    let engine = Engine::build(
        config(&dir.0),
        interfaces(settings.clone()),
        Arc::new(Recorder(observed.clone())),
        ClockChoice::Manual(clock_start()),
    )
    .unwrap();
    Fixture {
        engine,
        observed,
        settings,
        _dir: dir,
    }
}

/// Drives an exported async method of the engine from a test thread.
fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(future)
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ---------- construction ----------

fn invalid_reason(result: Result<Arc<Engine>, FfiError>) -> String {
    match result {
        Err(FfiError::InvalidConfig { reason }) => reason,
        Err(other) => panic!("not InvalidConfig: {other:?}"),
        Ok(_) => panic!("the engine was created"),
    }
}

#[test]
fn every_invalid_configuration_is_refused_with_its_reason() {
    let dir = TempDir::new("invalid");
    let build = |config: EngineConfig, host: EngineHostInterfaces| {
        Engine::build(
            config,
            host,
            Arc::new(Recorder(Arc::new(Observed::default()))),
            ClockChoice::System,
        )
    };
    let host = || interfaces(Arc::new(MemorySettings::default()));

    let mut bad = config(&dir.0);
    bad.data_directory = String::new();
    assert_eq!(
        invalid_reason(build(bad, host())),
        "the data directory is empty"
    );
    let mut bad = config(&dir.0);
    bad.time_zone = "Nowhere/Land".into();
    assert_eq!(
        invalid_reason(build(bad, host())),
        "unknown time zone identifier \"Nowhere/Land\""
    );
    let mut bad = config(&dir.0);
    bad.google_client = Some(GoogleClient {
        id: "g".into(),
        secret: String::new(),
    });
    assert_eq!(
        invalid_reason(build(bad, host())),
        "the Google client needs an id and a secret"
    );
    // A path below a file cannot become a directory.
    let file = dir.0.join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let mut bad = config(&dir.0);
    bad.data_directory = file.join("below").to_string_lossy().into_owned();
    assert!(invalid_reason(build(bad, host())).starts_with("cannot create the data directory: "));
}

fn start_with_slots(config: EngineConfig, host: EngineHostInterfaces) -> EngineStateSummary {
    let engine = Engine::build(
        config,
        host,
        Arc::new(Recorder(Arc::new(Observed::default()))),
        ClockChoice::Manual(clock_start()),
    )
    .expect("optional slots need no other declaration");
    block_on(engine.start());
    let summary = engine.current_summary();
    engine.shutdown();
    summary
}

#[test]
fn optional_slot_presence_wires_text_generation_without_assuming_readiness() {
    for (name, generator, expected) in [
        ("no-text", None, InferenceStatus::NoEngine),
        (
            "text",
            Some(warming_text()),
            InferenceStatus::Unavailable {
                reason: "temporary: warming up".into(),
            },
        ),
    ] {
        let dir = TempDir::new(name);
        let mut settings = MemorySettings::default().load();
        settings.inference_enabled = true;
        let mut host = interfaces(Arc::new(MemorySettings(Mutex::new(Some(settings)))));
        host.text_generator = generator;
        assert_eq!(
            start_with_slots(config(&dir.0), host).inference_status,
            expected
        );
    }
}

#[test]
fn optional_slot_presence_offers_the_broker_without_replacing_the_client_id() {
    for (broker, client, expected) in [
        (false, true, None),
        (true, true, Some(true)),
        (true, false, Some(false)),
    ] {
        let dir = TempDir::new("broker");
        let mut config = config(&dir.0);
        config.platform = Platform::Windows;
        config.microsoft_client = client.then(|| MicrosoftClient { id: "m".into() });
        let mut host = interfaces(Arc::new(MemorySettings::default()));
        host.external_tokens = broker.then(denied_tokens);
        let kinds = start_with_slots(config, host).available_account_kinds;
        let configured = |id| {
            kinds
                .iter()
                .find(|kind| kind.id == id)
                .map(|k| k.is_configured)
        };
        assert_eq!(configured("microsoft"), Some(client));
        assert_eq!(configured("microsoft-brokered"), expected);
    }
}

#[test]
fn optional_slot_presence_wires_system_calendar_and_keeps_the_access_path() {
    for supplied in [false, true] {
        let dir = TempDir::new("system-calendar");
        let mut settings = MemorySettings::default().load();
        settings.system_calendar_enabled = true;
        let mut host = interfaces(Arc::new(MemorySettings(Mutex::new(Some(settings)))));
        let system = FakeSystem::new();
        if supplied {
            host.system_calendar = Some(system.clone());
        }
        let summary = start_with_slots(config(&dir.0), host);
        assert_eq!(summary.source_names.contains_key("eventkit"), supplied);
        assert_eq!(system.requested_access(), supplied);
    }
}

// ---------- state and commands ----------

#[test]
fn the_first_observer_call_after_start_is_a_state() {
    let fixture = fixture("first-call");
    assert_eq!(
        fixture.observed.calls.load(Ordering::SeqCst),
        0,
        "nothing is delivered before start"
    );
    block_on(fixture.engine.start());
    wait_until("a state", || !fixture.observed.summaries().is_empty());
    assert_eq!(*fixture.observed.first_is_state.lock().unwrap(), Some(true));
    wait_until("the state of the start", || {
        fixture
            .observed
            .summaries()
            .last()
            .is_some_and(|s| s.revision >= 1)
    });
    let last = fixture.observed.summaries().last().unwrap().clone();
    assert!(fixture.engine.current_summary().revision >= last.revision);
    assert!(fixture.engine.current_events().is_empty());
    fixture.engine.shutdown();
}

// The bounded timeout is only a failure guard; the gate and command FIFO control the ordering.
fn startup_case(test: impl Future<Output = ()>) {
    block_on(async {
        tokio::time::timeout(Duration::from_secs(5), test)
            .await
            .expect("startup regression test timed out");
    });
}

async fn poll_once<T>(mut future: Pin<&mut impl Future<Output = T>>) -> Poll<T> {
    poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
}

async fn finish_core_start(engine: &Engine) {
    // Unchanged settings are a no-op. This FIFO marker proves the Start core command returned without
    // the General lane waiting for the paused pump, and doesn't advance the sampled core revision.
    engine.send(EngineCommand::SettingsChangedExternally).await;
}

#[test]
fn start_waits_for_authoritative_revision_without_blocking_other_lanes() {
    let fixture = fixture("startup-state-barrier");
    startup_case(async {
        // Seed a real but stale publication before starting the pump. Waiting for *any* published
        // revision, rather than the revision sampled upon Start completion, must not suffice.
        fixture
            .engine
            .send(EngineCommand::System(SystemEvent::DisplayChanged))
            .await;
        let (paused, release) = fixture.engine.pause_state_pump_after_initial_state();
        paused.await.unwrap();
        let initial = fixture.engine.current_summary().revision;
        assert!(initial > 0);
        let mut start = pin!(fixture.engine.start());
        let _ = poll_once(start.as_mut()).await;
        finish_core_start(&fixture.engine).await;
        let target = fixture.engine.core_revision();
        assert!(
            target > initial,
            "core must be ahead of the gated FFI cache"
        );
        assert_eq!(fixture.engine.current_summary().revision, initial);
        assert!(
            poll_once(start.as_mut()).await.is_pending(),
            "Start acknowledged a stale cache"
        );

        fixture
            .engine
            .send(EngineCommand::ApplySettings(SettingsPatch {
                lead_time: Some(120.0),
                ..SettingsPatch::default()
            }))
            .await;
        assert_eq!(
            fixture
                .settings
                .0
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .takeover
                .lead_time,
            120.0
        );
        assert!(poll_once(start.as_mut()).await.is_pending());

        release.send(()).unwrap();
        start.await;
        assert!(fixture.engine.current_summary().revision >= target);
    });
}

#[test]
fn shutdown_releases_start_waiting_for_the_pump() {
    let fixture = fixture("shutdown-during-start-barrier");
    startup_case(async {
        let (paused, release) = fixture.engine.pause_state_pump_after_initial_state();
        paused.await.unwrap();
        let mut start = pin!(fixture.engine.send(EngineCommand::Start));
        let _ = poll_once(start.as_mut()).await;
        finish_core_start(&fixture.engine).await;
        assert!(
            poll_once(start.as_mut()).await.is_pending(),
            "Start did not wait for the paused pump before shutdown"
        );

        let engine = fixture.engine.clone();
        let (stopped, shutdown_done) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            engine.shutdown();
            let _ = stopped.send(());
        });
        start.await;
        shutdown_done.await.unwrap();
        assert!(
            release.send(()).is_err(),
            "shutdown must drop the gated pump"
        );
    });
}

#[test]
fn dropping_the_pump_releases_start_without_shutdown() {
    let fixture = fixture("pump-exit-during-start-barrier");
    startup_case(async {
        let (paused, release) = fixture.engine.pause_state_pump_after_initial_state();
        paused.await.unwrap();
        let mut start = pin!(fixture.engine.start());
        let _ = poll_once(start.as_mut()).await;
        finish_core_start(&fixture.engine).await;
        assert!(poll_once(start.as_mut()).await.is_pending());
        drop(release); // Dropping the gate sender makes the test pump exit.
        start.await;
    });
}

#[test]
fn cancelling_a_start_wait_does_not_prevent_a_later_start() {
    let fixture = fixture("cancel-start-barrier");
    startup_case(async {
        let (paused, release) = fixture.engine.pause_state_pump_after_initial_state();
        paused.await.unwrap();
        {
            let mut start = pin!(fixture.engine.start());
            let _ = poll_once(start.as_mut()).await;
            finish_core_start(&fixture.engine).await;
            assert!(poll_once(start.as_mut()).await.is_pending());
        }
        let mut retry = pin!(fixture.engine.start());
        let _ = poll_once(retry.as_mut()).await;
        finish_core_start(&fixture.engine).await;
        assert!(poll_once(retry.as_mut()).await.is_pending());
        let target = fixture.engine.core_revision();
        release.send(()).unwrap();
        retry.await;
        assert!(fixture.engine.current_summary().revision >= target);
    });
}

#[test]
fn a_command_changes_the_state_and_reaches_the_hosts_storage() {
    let fixture = fixture("settings");
    block_on(fixture.engine.start());
    let patch = SettingsPatch {
        lead_time: Some(120.0),
        ..SettingsPatch::default()
    };
    block_on(fixture.engine.send(EngineCommand::ApplySettings(patch)));
    wait_until("the new lead time", || {
        fixture
            .observed
            .summaries()
            .last()
            .is_some_and(|s| s.settings.takeover.lead_time == 120.0)
    });
    assert_eq!(
        fixture.engine.current_summary().settings.takeover.lead_time,
        120.0
    );
    assert_eq!(
        fixture
            .settings
            .0
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .takeover
            .lead_time,
        120.0
    );
    fixture.engine.shutdown();
}

#[test]
fn a_link_account_shows_its_events_and_a_takeover_comes_due_when_the_clock_gets_there() {
    let fixture = fixture("scenario");
    block_on(fixture.engine.start());
    block_on(fixture.engine.send(EngineCommand::AddAccount {
        kind_id: "icalsub".into(),
    }));
    wait_until("the account and its event", || {
        fixture
            .observed
            .summaries()
            .last()
            .is_some_and(|s| s.accounts.len() == 1)
            && !fixture.engine.current_events().is_empty()
    });
    let summary = fixture.engine.current_summary();
    assert_eq!(summary.accounts[0].kind_id, "icalsub");
    let events = fixture.engine.current_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.title, "Standup");
    assert_eq!(events[0].event.start.as_second(), CLOCK_START + 3600);
    assert_eq!(
        summary.events_revision,
        summary.revision.min(summary.events_revision)
    );
    let events_revision = summary.events_revision;
    assert!(events_revision > 0, "the events changed in some state");
    assert_eq!(fixture.engine.current_agenda().items.len(), 1);

    // Opt the calendar in, then let the clock reach the lead time.
    let calendar = &summary.calendars[0];
    let key = format!("{}/{}", calendar.source_id, calendar.calendar_id);
    let patch = SettingsPatch {
        takeover_calendar_keys: Some([key].into()),
        ..SettingsPatch::default()
    };
    block_on(fixture.engine.send(EngineCommand::ApplySettings(patch)));
    wait_until("the takeover to be scheduled", || {
        fixture.engine.current_summary().next_takeover.is_some()
    });
    // A state change that does not touch the events keeps the events revision.
    assert_eq!(
        fixture.engine.current_summary().events_revision,
        events_revision
    );
    let fire_at = fixture
        .engine
        .current_summary()
        .next_takeover
        .unwrap()
        .fire_at
        .as_second();
    assert_eq!(fire_at, CLOCK_START + 3600 - 60);
    assert_eq!(
        fixture
            .engine
            .current_summary()
            .next_pending_start
            .map(|start| start.as_second()),
        Some(CLOCK_START + 3600)
    );
    fixture.engine.advance_manual_clock(3600.0 - 30.0);
    wait_until("takeoverDue", || {
        fixture
            .observed
            .events()
            .iter()
            .any(|e| matches!(e, EngineEvent::TakeoverDue { .. }))
    });
    let due = fixture
        .observed
        .events()
        .into_iter()
        .find(|e| matches!(e, EngineEvent::TakeoverDue { .. }))
        .unwrap();
    let EngineEvent::TakeoverDue { request, .. } = due else {
        panic!("not due")
    };
    assert_eq!(request.event.event.title, "Standup");
    // The takeover is out (nothing is armed); the one event has fired, so nothing else is pending.
    let summary = fixture.engine.current_summary();
    assert!(summary.next_takeover.is_none());
    assert_eq!(summary.next_pending_start, None);
    block_on(fixture.engine.send(EngineCommand::Dismiss {
        event_id: request.event.event.event_id.clone(),
    }));
    block_on(
        fixture
            .engine
            .send(EngineCommand::System(SystemEvent::DisplayChanged)),
    );
    fixture.engine.shutdown();
}

#[test]
fn connector_diagnostics_reach_the_hosts_sink_with_their_private_flags() {
    let dir = TempDir::new("connector-diagnostics");
    let observed = Arc::new(Observed::default());
    let events = Arc::new(ConnectorEvents::default());
    let mut host = interfaces(Arc::new(MemorySettings::default()));
    host.diagnostics = Some(events.clone());
    let engine = Engine::build(
        config(&dir.0),
        host,
        Arc::new(Recorder(observed)),
        ClockChoice::Manual(clock_start()),
    )
    .unwrap();
    block_on(engine.start());
    block_on(engine.send(EngineCommand::AddAccount {
        kind_id: "icalsub".into(),
    }));
    wait_until("the feed to be fetched and reported", || {
        !events.0.lock().unwrap().is_empty()
    });
    let recorded = events.0.lock().unwrap().clone();
    assert!(
        recorded.iter().all(|event| event.category == "icalsub"),
        "{recorded:?}"
    );
    assert!(
        recorded.iter().any(|event| event.date == clock_start()),
        "the connector's own clock is the engine clock: {recorded:?}"
    );
    // A string field is private unless the connector made it public; none carries the feed content.
    assert!(
        recorded
            .iter()
            .flat_map(|event| event.fields.iter())
            .all(|field| !matches!(&field.value, crate::values::diagnostics::DiagnosticFieldValue::String(text) if text.contains("Standup"))),
        "{recorded:?}"
    );
    engine.shutdown();
}

#[test]
fn an_unknown_time_zone_is_refused_and_the_zone_is_unchanged() {
    let fixture = fixture("zone");
    assert!(fixture.engine.set_time_zone("Asia/Tokyo".into()).is_ok());
    assert_eq!(
        fixture.engine.set_time_zone("Mars/Base".into()),
        Err(FfiError::InvalidConfig {
            reason: "unknown time zone identifier \"Mars/Base\"".into()
        })
    );
    fixture.engine.shutdown();
}

// ---------- shutdown ----------

#[test]
fn shutdown_stops_observer_calls_and_is_idempotent() {
    let fixture = fixture("shutdown");
    block_on(fixture.engine.start());
    block_on(fixture.engine.send(EngineCommand::AddAccount {
        kind_id: "icalsub".into(),
    }));
    wait_until("the account", || {
        fixture
            .observed
            .summaries()
            .last()
            .is_some_and(|s| s.accounts.len() == 1)
    });
    fixture.engine.shutdown();
    let calls = fixture.observed.calls.load(Ordering::SeqCst);
    fixture.engine.shutdown();
    fixture.engine.advance_manual_clock(86_400.0);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        fixture.observed.calls.load(Ordering::SeqCst),
        calls,
        "no observer call after shutdown returned"
    );
    // A command after shutdown returns at once instead of waiting for an engine that is gone.
    let started = Instant::now();
    block_on(fixture.engine.send(EngineCommand::Refresh));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn shutdown_inside_an_observer_call_returns_at_once_and_no_further_call_starts() {
    let fixture = fixture("shutdown-inside");
    let engine = fixture.engine.clone();
    let returned_in = Arc::new(Mutex::new(None));
    let slot = returned_in.clone();
    *fixture.observed.hook.lock().unwrap() = Some(Arc::new(move |_| {
        let begun = Instant::now();
        engine.shutdown();
        slot.lock().unwrap().get_or_insert(begun.elapsed());
    }));
    block_on(fixture.engine.start());
    wait_until("the first call", || {
        fixture.observed.calls.load(Ordering::SeqCst) >= 1
    });
    wait_until("shutdown to have run inside the call", || {
        returned_in.lock().unwrap().is_some()
    });
    assert!(returned_in.lock().unwrap().unwrap() < Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(fixture.observed.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn dropping_the_engine_without_shutdown_stops_it() {
    let dir = TempDir::new("drop");
    let observed = Arc::new(Observed::default());
    let engine = Engine::build(
        config(&dir.0),
        interfaces(Arc::new(MemorySettings::default())),
        Arc::new(Recorder(observed.clone())),
        ClockChoice::Manual(clock_start()),
    )
    .unwrap();
    block_on(engine.start());
    wait_until("a state", || observed.calls.load(Ordering::SeqCst) >= 1);
    let started = Instant::now();
    drop(engine);
    assert!(started.elapsed() < Duration::from_secs(5));
    let calls = observed.calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(observed.calls.load(Ordering::SeqCst), calls);
}

struct CountingText(AtomicUsize);

#[async_trait]
impl crate::host::text_generator::TextGenerator for CountingText {
    async fn availability(&self) -> crate::values::host::TextGeneratorAvailability {
        self.0.fetch_add(1, Ordering::SeqCst);
        crate::values::host::TextGeneratorAvailability::TemporarilyUnavailable {
            reason: "probe".into(),
        }
    }

    async fn generate(&self, _: String, _: String) -> Result<String, HostError> {
        panic!("unexpected generation")
    }
}

fn counting_host(generator: &Arc<CountingText>) -> EngineHostInterfaces {
    let mut settings = MemorySettings::default().load();
    settings.inference_enabled = true;
    let mut host = interfaces(Arc::new(MemorySettings(Mutex::new(Some(settings)))));
    host.text_generator = Some(generator.clone());
    host
}

#[test]
fn legacy_construction_calls_the_original_generator() {
    let dir = TempDir::new("legacy-construction");
    let generator = Arc::new(CountingText(AtomicUsize::new(0)));
    let engine = Engine::new(
        config(&dir.0),
        counting_host(&generator),
        Arc::new(Recorder(Arc::new(Observed::default()))),
    )
    .unwrap();
    block_on(engine.start());
    assert!(generator.0.load(Ordering::SeqCst) > 0);
    engine.shutdown();
}

#[test]
fn typed_construction_owns_the_callback_and_never_calls_legacy() {
    struct Fake(Arc<AtomicUsize>);
    impl crate::engine::TypedAdjudicator for Fake {
        fn probe(&self) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst);
            true
        }
    }
    let dir = TempDir::new("typed-construction");
    let generator = Arc::new(CountingText(AtomicUsize::new(0)));
    let calls = Arc::new(AtomicUsize::new(0));
    let typed = Arc::new(Fake(calls.clone()));
    let weak = Arc::downgrade(&typed);
    let engine = Engine::new_with_typed_adjudicator(
        config(&dir.0),
        counting_host(&generator),
        Arc::new(Recorder(Arc::new(Observed::default()))),
        typed,
    )
    .unwrap();
    assert!(weak.upgrade().is_some());
    block_on(engine.start());
    assert_eq!(
        engine.current_summary().inference_status,
        InferenceStatus::NoEngine
    );
    engine.shutdown();
    drop(engine);
    assert!(weak.upgrade().is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(generator.0.load(Ordering::SeqCst), 0);
}

// ---------- runtime providers (TimeTug #263) ----------

mod runtime_providers {
    use super::*;
    use crate::host::local_decision::{LocalDecisionProvider, LocalDecisionRequest};
    use crate::host::runtime_providers::{
        RuntimeModelRegistration, RuntimeProviderChange, RuntimeProviderError,
        RuntimeProviderRegistration, RuntimeSelection,
    };

    struct Counting(AtomicUsize);

    #[async_trait]
    impl LocalDecisionProvider for Counting {
        async fn decide(&self, _: LocalDecisionRequest) -> Option<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            None
        }
    }

    fn registration(id: &str, revision: u32, available: bool) -> RuntimeProviderRegistration {
        RuntimeProviderRegistration {
            provider_id: id.into(),
            revision,
            on_device: true,
            models: vec![RuntimeModelRegistration {
                model_id: "m1".into(),
                available,
                supported: Vec::new(),
            }],
        }
    }

    fn runtime_engine(name: &str) -> (Arc<Engine>, TempDir) {
        let dir = TempDir::new(name);
        let engine = Engine::new_with_runtime_providers(
            config(&dir.0),
            interfaces(Arc::new(MemorySettings::default())),
            Arc::new(Recorder(Arc::new(Observed::default()))),
        )
        .unwrap();
        (engine, dir)
    }

    #[test]
    fn a_remote_provider_needs_consent_before_it_is_selected_or_contacted() {
        struct Offline(AtomicUsize);
        #[async_trait::async_trait]
        impl RemoteTransport for Offline {
            async fn send(&self, _: RemoteRequest) -> RemoteReply {
                self.0.fetch_add(1, Ordering::SeqCst);
                RemoteReply::Unavailable
            }
        }
        let (engine, _dir) = runtime_engine("remote-consent");
        let transport = Arc::new(Offline(AtomicUsize::new(0)));
        engine
            .register_remote_provider(
                RemoteProviderRegistration {
                    provider_id: "cloud".into(),
                    revision: 0,
                    protocol: RemoteProtocol::Anthropic,
                    endpoint: "https://api.example.invalid/v1/messages".into(),
                    model_id: "m".into(),
                },
                transport.clone(),
            )
            .unwrap();
        assert_eq!(
            engine.select_runtime_model("cloud".into(), "m".into()),
            Err(RuntimeProviderError::RemoteNotSupported)
        );
        assert_eq!(
            block_on(engine.test_remote_provider("cloud".into())),
            Err(RuntimeProviderError::RemoteNotSupported)
        );
        assert_eq!(transport.0.load(Ordering::SeqCst), 0);
        engine
            .set_remote_provider_consent("cloud".into(), true)
            .unwrap();
        engine
            .select_runtime_model("cloud".into(), "m".into())
            .unwrap();
        assert_eq!(
            block_on(engine.test_remote_provider("cloud".into())),
            Ok(RemoteTestOutcome::Unreachable)
        );
        assert_eq!(transport.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancelling_a_connection_test_drops_the_exchange() {
        #[derive(Default)]
        struct Hanging {
            entered: AtomicUsize,
            dropped: AtomicUsize,
        }
        struct Dropped<'a>(&'a AtomicUsize);
        impl Drop for Dropped<'_> {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        #[async_trait::async_trait]
        impl RemoteTransport for Hanging {
            async fn send(&self, _: RemoteRequest) -> RemoteReply {
                let _dropped = Dropped(&self.dropped);
                self.entered.fetch_add(1, Ordering::SeqCst);
                std::future::pending().await
            }
        }
        fn wait(count: &AtomicUsize) {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while count.load(Ordering::SeqCst) == 0 {
                assert!(std::time::Instant::now() < limit, "nothing happened");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }

        let (engine, _dir) = runtime_engine("remote-test-cancel");
        let transport = Arc::new(Hanging::default());
        engine
            .register_remote_provider(
                RemoteProviderRegistration {
                    provider_id: "cloud".into(),
                    revision: 0,
                    protocol: RemoteProtocol::Anthropic,
                    endpoint: "https://api.example.invalid/v1/messages".into(),
                    model_id: "m".into(),
                },
                transport.clone(),
            )
            .unwrap();
        engine
            .set_remote_provider_consent("cloud".into(), true)
            .unwrap();
        let mut test = Box::pin(engine.test_remote_provider("cloud".into()));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(std::future::Future::poll(test.as_mut(), &mut context).is_pending());
        wait(&transport.entered);
        drop(test);
        wait(&transport.dropped);
    }

    #[test]
    fn a_runtime_engine_starts_rules_only_and_manages_providers_while_running() {
        let (engine, _dir) = runtime_engine("runtime-lifecycle");
        block_on(engine.start());
        // Consent is off by default and stays off: registering and selecting never switch it on.
        assert_eq!(
            engine.current_summary().inference_status,
            InferenceStatus::Disabled
        );
        let callback = Arc::new(Counting(AtomicUsize::new(0)));
        let weak = Arc::downgrade(&callback);
        // A supported but unavailable model registers and can be selected; consent is untouched.
        engine
            .register_runtime_provider(registration("p1", 0, false), callback.clone())
            .unwrap();
        drop(callback);
        engine
            .select_runtime_model("p1".into(), "m1".into())
            .unwrap();
        engine
            .update_runtime_model_availability("p1".into(), "m1".into(), true)
            .unwrap();
        let snapshot = engine.runtime_provider_snapshot().unwrap();
        assert_eq!(snapshot.providers.len(), 1);
        assert!(snapshot.providers[0].models[0].available);
        assert_eq!(
            snapshot.selection,
            Some(RuntimeSelection {
                provider_id: "p1".into(),
                model_id: "m1".into()
            })
        );
        assert!(weak.upgrade().is_some(), "the engine owns the callback");
        engine
            .replace_runtime_provider(
                registration("p1", 1, true),
                Arc::new(Counting(AtomicUsize::new(0))),
            )
            .unwrap();
        assert!(weak.upgrade().is_none(), "a replaced callback is released");
        assert_eq!(
            engine.current_summary().inference_status,
            InferenceStatus::Disabled
        );
        engine.clear_runtime_selection().unwrap();
        engine.remove_runtime_provider("p1".into()).unwrap();
        assert!(
            engine
                .runtime_provider_snapshot()
                .unwrap()
                .providers
                .is_empty()
        );
        engine.shutdown();
    }

    #[test]
    fn removal_and_replacement_report_the_disk_and_a_stopped_engine_refuses_them() {
        let (engine, _dir) = runtime_engine("runtime-durable");
        let callback = Arc::new(Counting(AtomicUsize::new(0)));
        // Before start nothing is loaded: pending, and a flush says so.
        engine
            .register_runtime_provider(registration("p1", 0, true), callback.clone())
            .unwrap();
        assert_eq!(
            engine.remove_runtime_provider("p1".into()),
            Ok(RuntimeProviderChange::PurgePending)
        );
        assert_eq!(
            engine.flush_runtime_provider_purge(),
            Ok(RuntimeProviderChange::PurgePending)
        );
        block_on(engine.start());
        assert_eq!(
            engine.flush_runtime_provider_purge(),
            Ok(RuntimeProviderChange::Durable)
        );
        engine
            .register_runtime_provider(registration("p2", 0, true), callback.clone())
            .unwrap();
        assert_eq!(
            engine.replace_runtime_provider(registration("p2", 1, true), callback.clone()),
            Ok(RuntimeProviderChange::Durable)
        );
        assert_eq!(
            engine.remove_runtime_provider("p2".into()),
            Ok(RuntimeProviderChange::Durable)
        );
        // Refusals change nothing.
        engine
            .register_runtime_provider(registration("p3", 0, true), callback.clone())
            .unwrap();
        engine.shutdown();
        assert_eq!(
            engine.remove_runtime_provider("p3".into()),
            Err(RuntimeProviderError::Stopped)
        );
        assert_eq!(
            engine.replace_runtime_provider(registration("p3", 1, true), callback.clone()),
            Err(RuntimeProviderError::Stopped)
        );
        assert_eq!(
            engine.runtime_provider_snapshot().unwrap().providers.len(),
            1
        );
        engine.shutdown();
    }

    #[test]
    fn management_never_calls_the_host_and_errors_map_one_to_one() {
        let (engine, _dir) = runtime_engine("runtime-errors");
        let callback = Arc::new(Counting(AtomicUsize::new(0)));
        engine
            .register_runtime_provider(registration("p1", 0, true), callback.clone())
            .unwrap();
        let again = engine.register_runtime_provider(registration("p1", 0, true), callback.clone());
        assert_eq!(again, Err(RuntimeProviderError::Duplicate));
        let stale = engine.replace_runtime_provider(registration("p1", 0, true), callback.clone());
        assert_eq!(stale, Err(RuntimeProviderError::StaleRevision));
        assert_eq!(
            engine.remove_runtime_provider("zz".into()),
            Err(RuntimeProviderError::UnknownProvider)
        );
        assert_eq!(
            engine.select_runtime_model("p1".into(), "zz".into()),
            Err(RuntimeProviderError::UnknownModel)
        );
        let mut remote = registration("r", 0, true);
        remote.on_device = false;
        engine
            .register_runtime_provider(remote, callback.clone())
            .unwrap();
        assert_eq!(
            engine.select_runtime_model("r".into(), "m1".into()),
            Err(RuntimeProviderError::RemoteNotSupported)
        );
        assert_eq!(
            engine.register_runtime_provider(registration(" bad", 0, true), callback.clone()),
            Err(RuntimeProviderError::Invalid)
        );
        assert_eq!(callback.0.load(Ordering::SeqCst), 0);
        engine.shutdown();
    }

    #[test]
    fn engines_built_the_old_ways_refuse_the_runtime_interface() {
        let dir = TempDir::new("runtime-legacy");
        let engine = Engine::new(
            config(&dir.0),
            interfaces(Arc::new(MemorySettings::default())),
            Arc::new(Recorder(Arc::new(Observed::default()))),
        )
        .unwrap();
        assert_eq!(
            engine.register_runtime_provider(
                registration("p1", 0, true),
                Arc::new(Counting(AtomicUsize::new(0)))
            ),
            Err(RuntimeProviderError::NotRuntimeEngine)
        );
        assert_eq!(
            engine.runtime_provider_snapshot(),
            Err(RuntimeProviderError::NotRuntimeEngine)
        );
        engine.shutdown();
    }
}

// ---------- telemetry ----------

fn with_telemetry(dir: &TempDir, change: impl FnOnce(&mut TelemetryOptions)) -> Arc<Engine> {
    let mut options = TelemetryOptions {
        directory: dir.0.join("telemetry").to_string_lossy().into_owned(),
        app_version: "2.3.0".into(),
        os_version: "27.3".into(),
        channel: TelemetryChannel::Direct,
        summaries_consent: TelemetryConsent::NotAsked,
        crash_consent: TelemetryConsent::NotAsked,
        endpoint_override: None,
    };
    change(&mut options);
    let mut config = config(&dir.0);
    config.telemetry = Some(options);
    let engine = Engine::build(
        config,
        interfaces(Arc::new(MemorySettings::default())),
        Arc::new(Recorder(Arc::new(Observed::default()))),
        ClockChoice::Manual(clock_start()),
    )
    .unwrap();
    block_on(engine.start());
    engine
}

#[test]
fn telemetry_can_be_shown_exported_and_deleted() {
    let dir = TempDir::new("telemetry");
    let engine = with_telemetry(&dir, |_| {});
    assert!(engine.record_ui_action("ui_menu_opened".into()));
    assert!(!engine.record_ui_action("Lunch with Dana".into()));
    let preview = block_on(engine.telemetry_preview());
    assert!(preview.current_week_so_far.contains("ui_menu_opened"));
    assert!(preview.is_available && preview.waiting.is_empty());

    let file = dir.0.join("export.json");
    block_on(engine.export_telemetry(file.to_string_lossy().into_owned())).unwrap();
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("ui_menu_opened")
    );
    let refused = block_on(engine.export_telemetry(dir.0.to_string_lossy().into_owned()));
    assert!(matches!(refused, Err(FfiError::Host { .. })));

    assert_eq!(
        block_on(engine.set_telemetry_consent(TelemetryConsent::Granted, TelemetryConsent::Denied)),
        TelemetryPersisted::Durable
    );
    assert_eq!(
        block_on(engine.delete_telemetry()),
        TelemetryPersisted::Durable
    );
    let preview = block_on(engine.telemetry_preview());
    assert!(!preview.current_week_so_far.contains("ui_menu_opened"));
}

#[test]
fn telemetry_is_harmless_when_it_is_off_or_the_engine_has_stopped() {
    let off = fixture("telemetry-off").engine;
    let dir = TempDir::new("telemetry-stopped");
    let stopped = with_telemetry(&dir, |_| {});
    stopped.shutdown();
    for engine in [off, stopped] {
        engine.network_available();
        engine.note_clean_exit();
        let preview = block_on(engine.telemetry_preview());
        assert!(!preview.is_available);
        assert_eq!(preview.current_week_so_far, "{}");
        assert!(block_on(engine.export_telemetry("export.json".into())).is_err());
        assert_eq!(
            block_on(engine.delete_telemetry()),
            TelemetryPersisted::Unavailable
        );
        assert_eq!(
            block_on(
                engine.set_telemetry_consent(TelemetryConsent::Granted, TelemetryConsent::Granted)
            ),
            TelemetryPersisted::Unavailable
        );
    }
}

#[test]
fn a_new_engine_can_use_the_telemetry_folder_after_shutdown() {
    let dir = TempDir::new("telemetry-again");
    let first = with_telemetry(&dir, |_| {});
    first.record_ui_action("ui_menu_opened".into());
    first.shutdown();
    let second = with_telemetry(&dir, |_| {});
    let week = block_on(second.telemetry_preview()).current_week_so_far;
    assert!(week.contains("ui_menu_opened"));
    assert!(week.contains("\"unexpected_exits\":\"0\""));
}

#[test]
fn bad_telemetry_options_turn_telemetry_off_and_never_stop_the_engine() {
    let dir = TempDir::new("telemetry-bad");
    let engine = with_telemetry(&dir, |options| options.app_version = "not a version".into());
    assert!(engine.current_summary().revision > 0);
    assert!(!dir.0.join("telemetry").exists());
}
