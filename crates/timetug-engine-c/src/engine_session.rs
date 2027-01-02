//! Port of `EngineSession.swift`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use calendar_core::external_tokens::ExternalTokenSource;
use calendar_core::http::HttpTransport;
use calendar_core::time::Zone;
use serde_json::Value;
use timetug_engine::clock::{EngineClock, SystemClock};
use timetug_engine::command::EngineCommand;
use timetug_engine::diagnostic::{EngineDiagnostic, EngineDiagnosticSink, Level};
use timetug_engine::engine::Engine;
use timetug_engine::event::EngineEvent;
use timetug_engine::host::{EngineHost, current_zone};
use timetug_engine::inference::provider_registry::RuntimeProviderError;
use timetug_engine::inference::remote_provider::RemoteTestOutcome;
use timetug_engine::persistence::file_settings_storage::FileSettingsStorage;
use timetug_engine::state::EngineState;
use timetug_engine::telemetry::install_crash_hook;
use timetug_engine_protocol::command_mapping::{CommandDecoder, CommandOutcome, ProviderCommand};
use timetug_engine_protocol::config::WireConfig;
use timetug_engine_protocol::envelope::{Envelope, EnvelopeError, MessageId};
use timetug_engine_protocol::message_catalog::{WireReady, WireReadyCapabilities};
use timetug_engine_protocol::service_messages::ReplyErrorKind;
use timetug_engine_protocol::state_mapping::{
    json_value, wire_diagnostic, wire_message_for_event, wire_message_for_state,
};
use timetug_engine_protocol::telemetry::{
    TelemetryCommand, WireTelemetryPreview, WireTelemetryResult,
};
use timetug_engine_protocol::wire_types::WireDates;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::connectors::ConnectorSetup;
use crate::delivery::{Delivery, MessageSink, Outbox};
use crate::manual_engine_clock::ManualEngineClock;
use crate::remote_host_services::{
    RemoteAuthorizationInteraction, RemoteCredentialStore, RemoteExternalTokenSource,
    RemoteHttpTransport, RemoteInferenceTransport, RemoteSignInPrompting, RemoteTextGenerator,
};
use crate::request_table::RequestTable;

/// The engine's version as reported in `ready`. The release workflow sets `TIMETUG_ENGINE_VERSION` before it builds the
/// package (`build.rs`); the repository keeps the development value.
pub enum EngineBuild {}

impl EngineBuild {
    /// The version string, fixed when the crate is built.
    pub const VERSION: &'static str = env!("TIMETUG_ENGINE_VERSION");
}

/// How long `shutdown` waits for the engine thread to end (Swift: `stoppedSignal.wait(timeout: 10)`).
const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Lane {
    General,
    Accounts,
    Settings,
    Countdown,
    Takeover,
    Dedup,
}

fn lane_for(command: &EngineCommand) -> Lane {
    match command {
        EngineCommand::Start
        | EngineCommand::Refresh
        | EngineCommand::System(_)
        | EngineCommand::Stop
        | EngineCommand::SettingsChangedExternally => Lane::General,
        EngineCommand::AddAccount { .. }
        | EngineCommand::ReauthorizeAccount { .. }
        | EngineCommand::RemoveAccount { .. }
        | EngineCommand::CancelAuthorization => Lane::Accounts,
        EngineCommand::ApplySettings(_) => Lane::Settings,
        EngineCommand::SetCountdownVisible(_) => Lane::Countdown,
        EngineCommand::TakeoverPresented { .. }
        | EngineCommand::TakeoverClosed { .. }
        | EngineCommand::Join { .. }
        | EngineCommand::Snooze { .. }
        | EngineCommand::Dismiss { .. }
        | EngineCommand::TestTug { .. } => Lane::Takeover,
        EngineCommand::Merge(..)
        | EngineCommand::Unmerge(_)
        | EngineCommand::Separate { .. }
        | EngineCommand::ForgetCorrections => Lane::Dedup,
    }
}

/// The time zone the engine's calendar uses: the config's or a `timeZoneChanged` zone, else the process zone.
pub struct ZoneOverride {
    zone: Mutex<Option<Zone>>,
}

impl ZoneOverride {
    /// Creates the override with `zone` (`None` until one is set, so the process zone applies).
    pub fn new(zone: Option<Zone>) -> ZoneOverride {
        ZoneOverride {
            zone: Mutex::new(zone),
        }
    }

    /// The zone in force: the one set, else the process zone.
    pub fn current(&self) -> Zone {
        self.zone
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(current_zone)
    }

    /// Replaces the zone, for example after a `timeZoneChanged` command.
    pub fn set(&self, zone: Zone) {
        *self.zone.lock().unwrap_or_else(PoisonError::into_inner) = Some(zone);
    }
}

/// A one-shot signal a thread can wait on with a timeout.
pub struct Signal {
    fired: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    /// Creates a signal that has not fired.
    pub fn new() -> Signal {
        Signal {
            fired: Mutex::new(false),
            changed: Condvar::new(),
        }
    }

    /// Fires the signal and wakes every waiter. It stays fired.
    pub fn fire(&self) {
        *self.fired.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    /// Returns true when fired, false after `timeout`.
    pub fn wait(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut fired = self.fired.lock().unwrap_or_else(PoisonError::into_inner);
        while !*fired {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            fired = self
                .changed
                .wait_timeout(fired, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

impl Default for Signal {
    fn default() -> Self {
        Signal::new()
    }
}

/// Fires its signal when dropped, however the engine thread ends.
struct FireOnDrop(Arc<Signal>);

impl Drop for FireOnDrop {
    fn drop(&mut self) {
        self.0.fire();
    }
}

type TelemetryLane = UnboundedSender<(TelemetryCommand, Option<MessageId>)>;

struct SessionState {
    latest_state: Arc<EngineState>,
    started: bool,
    stopped: bool,
    lanes: BTreeMap<Lane, UnboundedSender<EngineCommand>>,
    /// The consent lane, and the lane of the other telemetry commands.
    telemetry_lanes: [Option<TelemetryLane>; 2],
    tasks: Vec<JoinHandle<()>>,
}

/// What the tasks on the engine thread share: the engine, the outbox and the session's bookkeeping.
struct Shared {
    config: WireConfig,
    engine: Arc<Engine>,
    manual_clock: Option<Arc<ManualEngineClock>>,
    zone: Arc<ZoneOverride>,
    decoder: CommandDecoder,
    outbox: Arc<Outbox>,
    requests: Arc<RequestTable>,
    has_telemetry: bool,
    state: Mutex<SessionState>,
}

/// One engine behind the C interface: the `Engine`, its remote host services, the command intake and the delivery to
/// the host. Created by `tt_engine_create`, ended by `tt_engine_destroy` (`shutdown`).
///
/// Threads: one engine thread owns a `tokio` current-thread runtime and runs until shutdown; one delivery thread calls
/// the host. Nothing is delivered until `start`.
///
/// Commands: `send` only enqueues (never blocks). One intake task decodes them in order against the latest published
/// state and hands them to lanes, as the Mac app's command queue does: commands in the same lane reach the engine one
/// after another in send order, and lanes do not wait for each other, so a sign-in waiting for a person never holds up a
/// takeover. `account.cancel` and `test.advanceClock` act at once, because the work they end or unblock may itself be
/// what a lane is waiting on.
///
/// Messages: `ready` first (on the first `start`), then states from the state pump and events from the event pump,
/// through `Outbox` and `Delivery`. Engine diagnostics reach the host through the engine host's diagnostic sink, which
/// sees every diagnostic, including the persistence stores' that never become `.diagnostic` events; the event pump
/// skips `.diagnostic` so none is delivered twice.
pub struct EngineSession {
    /// The validated config the engine was created with.
    pub config: WireConfig,
    /// The outstanding host-service requests; `reply` fulfils them.
    pub requests: Arc<RequestTable>,
    shared: Arc<Shared>,
    delivery: Arc<Delivery>,
    intake: Mutex<Option<UnboundedSender<String>>>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    stopped_signal: Arc<Signal>,
    shut_down: AtomicBool,
}

fn encode(envelope: &Envelope) -> String {
    envelope.to_json()
}

impl EngineSession {
    /// Parses and validates `config_json`, creates the data directory and builds the engine (not started). Returns
    /// `None` for any invalid config; nothing is delivered then.
    pub fn make(config_json: &str, sink: Arc<dyn MessageSink>) -> Option<Arc<EngineSession>> {
        let config = WireConfig::parse(config_json).ok()?;
        let directory = std::path::PathBuf::from(&config.data_directory);
        std::fs::create_dir_all(&directory).ok()?;
        EngineSession::build(config, directory, sink)
    }

    fn build(
        config: WireConfig,
        directory: std::path::PathBuf,
        sink: Arc<dyn MessageSink>,
    ) -> Option<Arc<EngineSession>> {
        // Before any thread starts. A later engine of the process keeps the first one's hook.
        if let Some(telemetry) = config.telemetry.as_ref().map(|t| t.options()) {
            let _ = install_crash_hook(
                &telemetry.directory,
                &telemetry.app_version,
                &telemetry.os_version,
                telemetry.channel,
            );
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .ok()?;
        let delivery = Delivery::new(sink);
        let outbox = Arc::new(Outbox::new(delivery.clone()));

        let (clock, manual_clock): (Arc<dyn EngineClock>, Option<Arc<ManualEngineClock>>) =
            if config.testing {
                let start = config
                    .test_clock_start
                    .as_deref()
                    .and_then(WireDates::date)
                    .unwrap_or_else(|| SystemClock.now());
                let manual = Arc::new(ManualEngineClock::new(start));
                (manual.clone(), Some(manual))
            } else {
                (Arc::new(SystemClock), None)
            };
        let zone = Arc::new(ZoneOverride::new(
            config.time_zone.as_deref().and_then(Zone::named),
        ));
        let decoder = CommandDecoder::new(config.testing);

        let request_outbox = outbox.clone();
        let requests = RequestTable::new(
            Arc::new(move |envelope| request_outbox.post(encode(&envelope))),
            clock.clone(),
        );
        let diagnostic_outbox = outbox.clone();
        let diagnostics: EngineDiagnosticSink = Arc::new(move |diagnostic: EngineDiagnostic| {
            diagnostic_outbox.post(encode(&wire_diagnostic(&diagnostic, None)));
        });
        let token_source: Option<Arc<dyn ExternalTokenSource>> =
            config.external_tokens.then(|| {
                Arc::new(RemoteExternalTokenSource::new(
                    requests.clone(),
                    diagnostics.clone(),
                )) as Arc<dyn ExternalTokenSource>
            });
        let transport: Arc<dyn HttpTransport> =
            Arc::new(RemoteHttpTransport::new(requests.clone()));
        let telemetry = config.telemetry.as_ref().and_then(|telemetry| {
            match telemetry.options().into_host(transport.clone()) {
                Ok(telemetry) => Some(telemetry),
                Err(error) => {
                    diagnostics(EngineDiagnostic::new(
                        Level::Warning,
                        "telemetry",
                        format!("telemetry is off: {error}"),
                    ));
                    None
                }
            }
        });
        let has_telemetry = telemetry.is_some();
        let connectors = ConnectorSetup::make(
            &config,
            transport,
            clock.clone(),
            zone.current(),
            token_source,
        );
        let zone_for_host = zone.clone();
        let mut host = EngineHost::new(
            directory.clone(),
            Arc::new(FileSettingsStorage::new(&directory, diagnostics.clone())),
            Arc::new(RemoteCredentialStore::new(requests.clone())),
            Arc::new(RemoteAuthorizationInteraction::new(requests.clone())),
            Arc::new(RemoteSignInPrompting::new(requests.clone())),
            connectors.registry,
        );
        host.unconfigured_kind_ids = connectors.unconfigured_kind_ids;
        host.text_generator = config
            .text_generation
            .then(|| Arc::new(RemoteTextGenerator::new(requests.clone())) as Arc<_>);
        host.diagnostics = diagnostics;
        host.clock = clock;
        host.zone = Arc::new(move || zone_for_host.current());
        host.telemetry = telemetry;
        // `Engine::new` spawns its status task, so it needs the runtime; the engine thread runs it below.
        let engine = {
            let _enter = runtime.enter();
            if config.remote_inference {
                Engine::new_with_runtime_providers(host)
            } else {
                Engine::new(host)
            }
        };

        let (intake_tx, intake_rx) = unbounded_channel::<String>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let stopped_signal = Arc::new(Signal::new());
        let shared = Arc::new(Shared {
            config: config.clone(),
            engine,
            manual_clock,
            zone,
            decoder,
            outbox,
            requests: requests.clone(),
            has_telemetry,
            state: Mutex::new(SessionState {
                latest_state: Arc::new(EngineState::empty()),
                started: false,
                stopped: false,
                lanes: BTreeMap::new(),
                telemetry_lanes: [None, None],
                tasks: Vec::new(),
            }),
        });
        delivery.start().ok()?;
        let thread_shared = shared.clone();
        let fire = FireOnDrop(stopped_signal.clone());
        let spawned = std::thread::Builder::new()
            .name("TimeTug engine".to_string())
            .spawn(move || {
                let _fire = fire;
                runtime.block_on(engine_main(thread_shared, intake_rx, stop_rx));
                drop(runtime);
            });
        if spawned.is_err() {
            delivery.close(false);
            return None;
        }
        Some(Arc::new(EngineSession {
            config,
            requests,
            shared,
            delivery,
            intake: Mutex::new(Some(intake_tx)),
            stop: Mutex::new(Some(stop_tx)),
            stopped_signal,
            shut_down: AtomicBool::new(false),
        }))
    }

    // MARK: - From the host

    /// Enqueues one command; never blocks. Dropped after `shutdown`.
    pub fn send(&self, json: String) {
        let intake = self.intake.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(intake) = intake.as_ref() {
            let _ = intake.send(json);
        }
    }

    /// Passes the host's answer to service request `request_id` (`tt_engine_reply`). Never blocks; an unknown or
    /// already resolved id is ignored.
    pub fn reply(&self, request_id: u64, json: &str) {
        self.requests.fulfill(request_id, json);
    }

    /// Stops the engine. From outside this engine's callback it waits until no callback runs (none starts after it
    /// returns) and, bounded, until the engine has stopped, so the data directory is free for a new engine. From inside
    /// a callback it only cancels and returns at once (the threads end on their own). Idempotent.
    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.lock().stopped = true;
        let from_callback = self.delivery.is_delivery_thread();
        drop(
            self.intake
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        self.delivery.close(!from_callback);
        self.requests.fail_all(ReplyErrorKind::Cancelled);
        let stop = self
            .stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(stop) = stop {
            let _ = stop.send(());
        }
        if !from_callback {
            self.stopped_signal.wait(SHUTDOWN_WAIT);
        }
    }
}

/// The engine thread's one future: the intake task, then, on the stop signal, the cancellation of every task and the
/// engine's own `stop`.
async fn engine_main(
    shared: Arc<Shared>,
    mut intake: tokio::sync::mpsc::UnboundedReceiver<String>,
    stop: oneshot::Receiver<()>,
) {
    let intake_shared = shared.clone();
    let intake_task = tokio::spawn(async move {
        while let Some(text) = intake.recv().await {
            intake_shared.handle(&text);
        }
    });
    // Both a signal and a dropped sender end the wait.
    let _ = stop.await;
    intake_task.abort();
    let (tasks, lanes) = {
        let mut state = shared.lock();
        (
            std::mem::take(&mut state.tasks),
            std::mem::take(&mut state.lanes),
        )
    };
    drop(lanes);
    for task in tasks {
        task.abort();
    }
    shared.engine.send(EngineCommand::Stop).await;
}

fn test_outcome(result: Result<RemoteTestOutcome, RuntimeProviderError>) -> &'static str {
    match result {
        Ok(RemoteTestOutcome::Succeeded) => "succeeded",
        Ok(RemoteTestOutcome::Unreachable) => "unreachable",
        Ok(RemoteTestOutcome::ProviderError) => "providerError",
        Ok(RemoteTestOutcome::BadReply) => "badReply",
        Ok(RemoteTestOutcome::TimedOut) => "timedOut",
        // Unknown provider, no consent, or consent ended while the test ran.
        Err(_) => "notAllowed",
    }
}

async fn run_telemetry(engine: &Arc<Engine>, command: TelemetryCommand) -> Option<Envelope> {
    let result = match command {
        TelemetryCommand::Consent {
            summaries,
            crash_reports,
        } => engine
            .set_telemetry_consent(summaries, crash_reports)
            .await
            .into(),
        TelemetryCommand::Export { path } => engine.export_telemetry(path.into()).await.into(),
        TelemetryCommand::Delete => engine.delete_telemetry().await.into(),
        TelemetryCommand::CleanExit => {
            let engine = engine.clone();
            let _ = tokio::task::spawn_blocking(move || engine.note_clean_exit()).await; // it writes to the disk
            WireTelemetryResult::default()
        }
        TelemetryCommand::Preview => {
            let preview = WireTelemetryPreview::from(engine.telemetry_preview().await);
            return Some(
                Envelope::new("event.telemetryPreview").with_payload(json_value(&preview)),
            );
        }
        TelemetryCommand::UiAction { key } => {
            if engine.record_ui_action(&key) {
                return None;
            }
            let diagnostic =
                EngineDiagnostic::new(Level::Warning, "command", "unknown telemetry action");
            return Some(wire_diagnostic(&diagnostic, None));
        }
        TelemetryCommand::NetworkAvailable => {
            engine.network_available();
            return None;
        }
    };
    Some(Envelope::new("event.telemetryResult").with_payload(json_value(&result)))
}

/// Fixed text: a diagnostic never repeats what the host sent.
fn provider_message(error: RuntimeProviderError) -> &'static str {
    match error {
        RuntimeProviderError::Invalid => "the provider registration is not valid",
        RuntimeProviderError::Duplicate => "the provider is registered already",
        RuntimeProviderError::UnknownProvider => "unknown provider",
        RuntimeProviderError::UnknownModel => "unknown model",
        RuntimeProviderError::RemoteNotSupported => "the provider has no consent",
        _ => "the provider command failed",
    }
}

/// The `id` of a text that is not an envelope, when it is a JSON object with a usable one (Swift's `IDOnly`).
fn id_only(text: &str) -> Option<MessageId> {
    let value: Value = serde_json::from_str(text).ok()?;
    MessageId::from_value(value.as_object()?.get("id")?)
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, SessionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // MARK: - Command intake (one task, in order)

    fn handle(self: &Arc<Self>, text: &str) {
        if self.lock().stopped {
            return;
        }
        let envelope = match Envelope::parse(text) {
            Ok(envelope) => envelope,
            Err(error) => {
                let message = match error {
                    EnvelopeError::NotJson => "invalid JSON",
                    EnvelopeError::NotAnObject | EnvelopeError::Member(_) => "invalid envelope",
                };
                self.reject(id_only(text), message);
                return;
            }
        };
        let state = self.lock().latest_state.clone();
        match self.decoder.decode(&envelope, &state) {
            CommandOutcome::Rejected(diagnostic) => self
                .outbox
                .post(encode(&wire_diagnostic(&diagnostic, envelope.id.clone()))),
            CommandOutcome::TestAdvanceClock { seconds } => {
                if let Some(clock) = &self.manual_clock {
                    clock.advance(seconds);
                }
            }
            CommandOutcome::Provider(command) => self.apply_provider(command, envelope.id.clone()),
            CommandOutcome::Telemetry(command) => {
                self.apply_telemetry(command, envelope.id.clone());
            }
            CommandOutcome::TimeZone(zone, command) => {
                self.zone.set(zone);
                self.dispatch(command);
            }
            CommandOutcome::Engine(EngineCommand::Start) => {
                self.start_once();
                self.dispatch(EngineCommand::Start);
            }
            CommandOutcome::Engine(EngineCommand::CancelAuthorization) => {
                let engine = self.engine.clone();
                self.track(tokio::spawn(async move {
                    engine.send(EngineCommand::CancelAuthorization).await;
                }));
            }
            CommandOutcome::Engine(command) => self.dispatch(command),
        }
    }

    fn reject(&self, id: Option<MessageId>, message: &str) {
        let diagnostic = EngineDiagnostic::new(Level::Warning, "command", message);
        self.outbox.post(encode(&wire_diagnostic(&diagnostic, id)));
    }

    /// The first `start` publishes `ready` and subscribes the pumps before the engine starts, so no state or event of
    /// the start is missed. A later `start` goes to the engine alone (which refuses it with a diagnostic).
    fn start_once(self: &Arc<Self>) {
        {
            let mut state = self.lock();
            if state.started {
                return;
            }
            state.started = true;
        }
        let mut capabilities = WireReadyCapabilities::with_external_tokens(
            false,
            self.config.text_generation,
            self.config.external_tokens.then_some(true),
        );
        capabilities.remote_inference = self.config.remote_inference.then_some(true);
        capabilities.telemetry = self.has_telemetry.then_some(true);
        let ready = WireReady::new(
            EngineBuild::VERSION,
            self.config.platform.clone(),
            capabilities,
        );
        self.outbox.open_with(encode(
            &Envelope::new("ready").with_payload(json_value(&ready)),
        ));
        let mut states = self.engine.states();
        let mut events = self.engine.events();
        let state_outbox = self.outbox.clone();
        // The state pump records the latest state for the decoder, then hands it to the outbox. It holds the session
        // weakly (Swift: `[weak self]`), so the tasks the session keeps do not keep it alive.
        let session = Arc::downgrade(self);
        self.track(tokio::spawn(async move {
            while states.changed().await.is_ok() {
                let state = states.borrow_and_update().clone();
                if let Some(session) = session.upgrade() {
                    session.lock().latest_state = Arc::new(state.clone());
                }
                state_outbox.post_state(encode(&wire_message_for_state(&state)));
            }
        }));
        let event_outbox = self.outbox.clone();
        self.track(tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if matches!(event, EngineEvent::Diagnostic(_)) {
                    continue;
                }
                event_outbox.post(encode(&wire_message_for_event(&event)));
            }
        }));
    }

    /// Applied in intake order: the registry calls are synchronous. A test runs beside the intake, so it can be
    /// ended by a later command (withdrawn consent, removal).
    fn apply_provider(self: &Arc<Self>, command: ProviderCommand, id: Option<MessageId>) {
        if !self.config.remote_inference {
            self.reject(id, "remote inference is not enabled");
            return;
        }
        let engine = &self.engine;
        let result = match command {
            ProviderCommand::Register(registration) => {
                let transport = Arc::new(RemoteInferenceTransport::new(
                    self.requests.clone(),
                    registration.provider_id.clone(),
                ));
                engine.register_remote_provider(registration, transport)
            }
            ProviderCommand::Remove { provider_id } => {
                engine.remove_runtime_provider(&provider_id).map(drop)
            }
            ProviderCommand::Consent {
                provider_id,
                granted,
            } => engine.set_remote_provider_consent(&provider_id, granted),
            ProviderCommand::Select(Some((provider_id, model_id))) => {
                engine.select_runtime_model(&provider_id, &model_id)
            }
            ProviderCommand::Select(None) => engine.clear_runtime_selection(),
            ProviderCommand::Test { provider_id } => {
                let engine = self.engine.clone();
                let outbox = self.outbox.clone();
                self.track(tokio::spawn(async move {
                    let outcome = test_outcome(engine.test_remote_provider(&provider_id).await);
                    let mut envelope = Envelope::new("event.providerTest").with_payload(
                        serde_json::json!({ "providerID": provider_id, "outcome": outcome }),
                    );
                    envelope.id = id;
                    outbox.post(encode(&envelope));
                }));
                return;
            }
        };
        if let Err(error) = result {
            self.reject(id, provider_message(error));
        }
    }

    /// The telemetry commands run one after another in send order, once the engine has opened the folder, and never in the
    /// way of the other lanes. Consent has its own lane: a withdrawal must not wait for an export to a dead network folder.
    fn apply_telemetry(self: &Arc<Self>, command: TelemetryCommand, id: Option<MessageId>) {
        let lane = usize::from(!matches!(command, TelemetryCommand::Consent { .. }));
        let mut state = self.lock();
        if state.stopped {
            return;
        }
        if state.telemetry_lanes[lane].is_none() {
            let (sender, mut commands) = unbounded_channel();
            let (engine, outbox) = (self.engine.clone(), self.outbox.clone());
            state.tasks.push(tokio::spawn(async move {
                engine.telemetry_opened().await;
                while let Some((command, id)) = commands.recv().await {
                    if let Some(mut answer) = run_telemetry(&engine, command).await {
                        answer.id = id;
                        outbox.post(encode(&answer));
                    }
                }
            }));
            state.telemetry_lanes[lane] = Some(sender);
        }
        if let Some(lane) = &state.telemetry_lanes[lane] {
            let _ = lane.send((command, id));
        }
    }

    fn dispatch(&self, command: EngineCommand) {
        let lane = lane_for(&command);
        let sender = {
            let mut state = self.lock();
            if state.stopped {
                return;
            }
            match state.lanes.get(&lane) {
                Some(existing) => existing.clone(),
                None => {
                    let (sender, mut receiver) = unbounded_channel::<EngineCommand>();
                    let engine = self.engine.clone();
                    state.tasks.push(tokio::spawn(async move {
                        while let Some(command) = receiver.recv().await {
                            engine.send(command).await;
                        }
                    }));
                    state.lanes.insert(lane, sender.clone());
                    sender
                }
            }
        };
        let _ = sender.send(command);
    }

    fn track(&self, task: JoinHandle<()>) {
        let mut state = self.lock();
        if state.stopped {
            drop(state);
            task.abort();
            return;
        }
        state.tasks.retain(|task| !task.is_finished());
        state.tasks.push(task);
    }
}
