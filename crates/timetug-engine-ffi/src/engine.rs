//! The `Engine` object: what a Swift or Kotlin host creates, sends commands to and shuts down.
//!
//! Threads, as behind the C interface: one engine thread owns a `tokio` current-thread runtime and runs until shutdown; one
//! delivery thread calls the observer. The exported async methods never run on the host's executor: each hands its work to
//! the engine runtime and awaits a `oneshot`, so the host's executor only holds a waker (`docs/bindings-spike.md`).
//!
//! Commands: `send` converts the mirror, hands the command to its lane (commands in one lane reach the engine one after
//! another in send order; lanes do not wait for each other, so a sign-in that waits for a person never holds up a takeover)
//! and returns when the engine finished the command. `CancelAuthorization` acts at once, because the work it ends may be
//! what its lane is waiting on.
//!
//! Delivery: the first observer call after `start` is a state summary; summaries coalesce (newest wins), events are never
//! dropped; nothing is delivered after `shutdown()` returns. `shutdown()` called from inside an observer call returns at
//! once and no further observer call starts after that one returns.
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use calendar_core::external_tokens::ExternalTokenSource as EngineTokenSource;
use calendar_core::http::HttpTransport as EngineTransport;
use calendar_core::time::Zone;
use timetug_bridge::ConnectedSource;
use timetug_engine::clock::{EngineClock, SystemClock};
use timetug_engine::command::EngineCommand as EngineEngineCommand;
use timetug_engine::connector_setup;
use timetug_engine::diagnostic::{
    EngineDiagnostic as EngineEngineDiagnostic, EngineDiagnosticSink,
    Level as EngineDiagnosticLevel,
};
use timetug_engine::engine::Engine as CoreEngine;
use timetug_engine::event::EngineEvent as EngineEngineEvent;
use timetug_engine::host::{BuildSystemSource, EngineHost, RequestSystemAccess};
use timetug_engine::host_delivery::{Delivery, DeliverySink};
use timetug_engine::manual_clock::ManualEngineClock;
use timetug_engine::state::EngineState as EngineEngineState;
use timetug_engine::telemetry::ExportError;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::config::{EngineConfig, ValidConfig};
use crate::errors::FfiError;
use crate::host::authorization::{AuthorizationInteraction, AuthorizationInteractionAdapter};
use crate::host::credentials::{CredentialStore, CredentialStoreAdapter};
use crate::host::diagnostics::DiagnosticSink;
use crate::host::external_tokens::{ExternalTokenSource, ExternalTokenSourceAdapter};
use crate::host::http::{HttpTransport, HttpTransportAdapter};
use crate::host::local_decision::{
    LocalDecisionAdapter, LocalDecisionProvider, LocalDecisionRegistration,
};
use crate::host::observer::EngineObserver;
use crate::host::remote_provider::{
    RemoteProviderRegistration, RemoteTestOutcome, RemoteTransport, RemoteTransportAdapter,
};
use crate::host::runtime_providers::{
    RuntimeProviderChange, RuntimeProviderError, RuntimeProviderRegistration,
    RuntimeProviderSnapshot,
};
use crate::host::settings_storage::{SettingsStorage, SettingsStorageAdapter};
use crate::host::sign_in::{SignInPrompting, SignInPromptingAdapter};
use crate::host::system_calendar::{SystemCalendarAdapter, SystemCalendarSource};
use crate::host::text_generator::{TextGenerator, TextGeneratorAdapter};
use crate::runtime::{FireOnDrop, SHUTDOWN_WAIT, Signal};
use crate::telemetry::{TelemetryConsent, TelemetryPersisted, TelemetryPreview};
use crate::values::commands::EngineCommand;
use crate::values::events::EngineEvent;
use crate::values::model::TimeTugCalendarEvent;
use crate::values::state::{DayAgenda, EngineState};
use crate::values::summary::{
    EngineStateSummary, PartRevisions, agenda_of, candidates_of, events_of,
};
use crate::values::{ToEngine, ToMirror};

/// The host objects the engine calls. The first five are required; the others default to nil / null.
/// Supplying an optional adapter makes that service available to the engine, independent of readiness or permission.
/// A new optional interface is added as a new field with `#[uniffi(default = None)]`, which is additive for every host.
#[derive(uniffi::Record)]
pub struct EngineHostInterfaces {
    /// Where secrets are kept.
    pub credentials: Arc<dyn CredentialStore>,
    /// The sign-in interactions (browser and form).
    pub authorization: Arc<dyn AuthorizationInteraction>,
    /// The password sign-in form.
    pub sign_in: Arc<dyn SignInPrompting>,
    /// Where the user's preferences are kept.
    pub settings: Arc<dyn SettingsStorage>,
    /// Sends every HTTP request.
    pub http: Arc<dyn HttpTransport>,
    /// Receives the engine's log lines; without it they arrive as `EngineEvent.diagnostic`.
    #[uniffi(default = None)]
    pub diagnostics: Option<Arc<dyn DiagnosticSink>>,
    /// The host's text model.
    #[uniffi(default = None)]
    pub text_generator: Option<Arc<dyn TextGenerator>>,
    /// The host's account broker; brokered Microsoft still requires a Microsoft client id.
    #[uniffi(default = None)]
    pub external_tokens: Option<Arc<dyn ExternalTokenSource>>,
    /// The host's calendar store.
    #[uniffi(default = None)]
    pub system_calendar: Option<Arc<dyn SystemCalendarSource>>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Lane {
    General,
    Accounts,
    Settings,
    Countdown,
    Takeover,
    Dedup,
}

fn lane_for(command: &EngineEngineCommand) -> Lane {
    match command {
        EngineEngineCommand::Start
        | EngineEngineCommand::Refresh
        | EngineEngineCommand::System(_)
        | EngineEngineCommand::Stop
        | EngineEngineCommand::SettingsChangedExternally => Lane::General,
        EngineEngineCommand::AddAccount { .. }
        | EngineEngineCommand::ReauthorizeAccount { .. }
        | EngineEngineCommand::RemoveAccount { .. }
        | EngineEngineCommand::CancelAuthorization => Lane::Accounts,
        EngineEngineCommand::ApplySettings(_) => Lane::Settings,
        EngineEngineCommand::SetCountdownVisible(_) => Lane::Countdown,
        EngineEngineCommand::TakeoverPresented { .. }
        | EngineEngineCommand::TakeoverClosed { .. }
        | EngineEngineCommand::Join { .. }
        | EngineEngineCommand::Snooze { .. }
        | EngineEngineCommand::Dismiss { .. }
        | EngineEngineCommand::TestTug { .. } => Lane::Takeover,
        EngineEngineCommand::Merge(..)
        | EngineEngineCommand::Unmerge(_)
        | EngineEngineCommand::Separate { .. }
        | EngineEngineCommand::ForgetCorrections => Lane::Dedup,
    }
}

/// What the delivery thread hands to the observer. Built once and moved once; boxing a variant would only add an allocation.
#[allow(clippy::large_enum_variant)]
enum Outgoing {
    State(EngineStateSummary),
    Event(EngineEvent),
}

struct ObserverSink(Arc<dyn EngineObserver>);

impl DeliverySink<Outgoing> for ObserverSink {
    fn deliver(&self, item: Outgoing) {
        match item {
            Outgoing::State(summary) => self.0.state_changed(summary),
            Outgoing::Event(event) => self.0.event(event),
        }
    }
}

/// The time zone the engine's calendar uses: the configured one, or the one the host last set.
struct ZoneCell(Mutex<Zone>);

impl ZoneCell {
    fn current(&self) -> Zone {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    fn set(&self, zone: Zone) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = zone;
    }
}

/// The latest published state and the revisions of its large parts.
struct Latest {
    state: Arc<EngineEngineState>,
    parts: PartRevisions,
}

// The core-completion reply carries a publication target only for Start.
type CommandReply = oneshot::Sender<Option<u64>>;

struct SessionState {
    latest: Latest,
    published_revision: Option<watch::Receiver<Option<u64>>>,
    started: bool,
    stopped: bool,
    lanes: BTreeMap<Lane, UnboundedSender<(EngineEngineCommand, CommandReply)>>,
    tasks: Vec<JoinHandle<()>>,
    #[cfg(test)]
    state_pump_gate: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

struct Session {
    engine: Arc<CoreEngine>,
    handle: tokio::runtime::Handle,
    delivery: Arc<Delivery<Outgoing>>,
    zone: Arc<ZoneCell>,
    #[cfg_attr(not(any(test, feature = "test-clock")), allow(dead_code))]
    manual_clock: Option<Arc<ManualEngineClock>>,
    state: Mutex<SessionState>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    stopped_signal: Arc<Signal>,
    shut_down: AtomicBool,
}

/// Stops a spawned task when the caller's future is dropped; dropping a `JoinHandle` alone only detaches it.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The engine behind the bindings.
#[derive(uniffi::Object)]
pub struct Engine {
    session: Arc<Session>,
    _typed: Option<Arc<dyn TypedAdjudicator>>,
}

enum BuildMode {
    Legacy,
    Typed(Arc<dyn TypedAdjudicator>),
    /// The registration and the host's callback; the core engine owns both once it is built.
    Local(LocalDecisionRegistration, Arc<dyn LocalDecisionProvider>),
    /// No provider yet: the host registers, selects and updates them while the engine runs.
    Runtime,
}

/// Inert callback for the typed-construction compatibility probe only.
#[uniffi::export(foreign)]
pub trait TypedAdjudicator: Send + Sync {
    /// Synthetic slot; no inference is performed by the probe.
    fn probe(&self) -> bool;
}

/// Which clock an engine reads: the system's, or a manual one that starts at the given time (tests).
#[derive(Clone, Copy)]
pub(crate) enum ClockChoice {
    System,
    #[cfg_attr(not(any(test, feature = "test-clock")), allow(dead_code))]
    Manual(calendar_core::Timestamp),
}

impl Engine {
    /// Validates the configuration, builds the engine (not started) and its two threads.
    pub(crate) fn build(
        config: EngineConfig,
        host: EngineHostInterfaces,
        observer: Arc<dyn EngineObserver>,
        clock_choice: ClockChoice,
    ) -> Result<Arc<Engine>, FfiError> {
        Self::build_with_mode(config, host, observer, clock_choice, BuildMode::Legacy)
    }

    fn build_with_mode(
        config: EngineConfig,
        host: EngineHostInterfaces,
        observer: Arc<dyn EngineObserver>,
        clock_choice: ClockChoice,
        mode: BuildMode,
    ) -> Result<Arc<Engine>, FfiError> {
        let valid: ValidConfig = config.validate()?;
        std::fs::create_dir_all(&valid.data_directory).map_err(|error| {
            FfiError::InvalidConfig {
                reason: format!("cannot create the data directory: {error}"),
            }
        })?;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|error| FfiError::Host {
                detail: format!("cannot start the engine runtime: {error}"),
            })?;
        let delivery: Arc<Delivery<Outgoing>> = Delivery::new(Arc::new(ObserverSink(observer)));
        let (clock, manual_clock): (Arc<dyn EngineClock>, Option<Arc<ManualEngineClock>>) =
            match clock_choice {
                ClockChoice::System => (Arc::new(SystemClock), None),
                ClockChoice::Manual(start) => {
                    let manual = Arc::new(ManualEngineClock::new(start));
                    (manual.clone(), Some(manual))
                }
            };
        let zone = Arc::new(ZoneCell(Mutex::new(valid.zone.clone())));

        // Engine diagnostics reach the host's sink when it gave one, else the observer as events.
        let diagnostics: EngineDiagnosticSink = match &host.diagnostics {
            Some(sink) => crate::host::diagnostics::engine_sink(sink.clone()),
            None => {
                let delivery = delivery.clone();
                Arc::new(move |diagnostic: EngineEngineDiagnostic| {
                    delivery.enqueue(Outgoing::Event(EngineEvent::Diagnostic(
                        diagnostic.to_mirror(),
                    )));
                })
            }
        };
        let token_source: Option<Arc<dyn EngineTokenSource>> =
            host.external_tokens.clone().map(|source| {
                Arc::new(ExternalTokenSourceAdapter::new(source)) as Arc<dyn EngineTokenSource>
            });
        let transport: Arc<dyn EngineTransport> =
            Arc::new(HttpTransportAdapter::new(host.http.clone()));
        // The connectors' structured events reach the host's sink as `record`; without a sink they are dropped, as before.
        let connector_diagnostics = host
            .diagnostics
            .clone()
            .map(crate::host::diagnostics::connector_log);
        let telemetry = config.telemetry.clone().and_then(|options| {
            match options.to_engine().into_host(transport.clone()) {
                Ok(telemetry) => Some(telemetry),
                Err(error) => {
                    diagnostics(EngineEngineDiagnostic {
                        level: EngineDiagnosticLevel::Warning,
                        category: "telemetry".to_string(),
                        message: format!("telemetry is off: {error}"),
                    });
                    None
                }
            }
        });
        let connectors = connector_setup::make_with_diagnostics(
            &valid.connectors,
            transport,
            clock.clone(),
            zone.current(),
            token_source,
            connector_diagnostics,
        );
        let zone_for_host = zone.clone();
        let mut engine_host = EngineHost::new(
            valid.data_directory.clone(),
            Arc::new(SettingsStorageAdapter::new(host.settings.clone())),
            Arc::new(CredentialStoreAdapter::new(host.credentials.clone())),
            Arc::new(AuthorizationInteractionAdapter::new(
                host.authorization.clone(),
            )),
            Arc::new(SignInPromptingAdapter::new(host.sign_in.clone())),
            connectors.registry,
        );
        engine_host.unconfigured_kind_ids = connectors.unconfigured_kind_ids;
        engine_host.text_generator = host
            .text_generator
            .clone()
            .map(|generator| Arc::new(TextGeneratorAdapter::new(generator)) as Arc<_>);
        if let Some(system) = host.system_calendar.clone() {
            let for_build = system.clone();
            let build: BuildSystemSource = Arc::new(move || {
                Arc::new(ConnectedSource::new(Arc::new(SystemCalendarAdapter::new(
                    for_build.clone(),
                ))))
            });
            engine_host.build_system_source = Some(build);
            let request: RequestSystemAccess = Arc::new(move || {
                let system = system.clone();
                Box::pin(async move { system.request_access().await })
            });
            engine_host.request_system_access = Some(request);
        }
        engine_host.diagnostics = diagnostics;
        engine_host.clock = clock;
        engine_host.zone = Arc::new(move || zone_for_host.current());
        engine_host.platform = valid.platform;
        engine_host.telemetry = telemetry;

        // `Engine::new` spawns its status task, so it needs the runtime; the engine thread runs it below.
        let handle = runtime.handle().clone();
        let (engine, typed) = {
            let _enter = runtime.enter();
            match mode {
                BuildMode::Legacy => (CoreEngine::new(engine_host), None),
                BuildMode::Typed(callback) => {
                    (CoreEngine::new_for_typed_probe(engine_host), Some(callback))
                }
                // The core engine (not this wrapper) owns the registration and the host's callback from here on,
                // like the text generator above; it registers one provider on its one resolution task and makes no
                // task of its own.
                BuildMode::Local(registration, provider) => (
                    CoreEngine::new_with_local_decision_provider(
                        engine_host,
                        registration.to_engine(),
                        Arc::new(LocalDecisionAdapter::new(provider)),
                    ),
                    None,
                ),
                BuildMode::Runtime => (CoreEngine::new_with_runtime_providers(engine_host), None),
            }
        };
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let stopped_signal = Arc::new(Signal::new());
        let session = Arc::new(Session {
            engine,
            handle,
            delivery: delivery.clone(),
            zone,
            manual_clock,
            state: Mutex::new(SessionState {
                latest: Latest {
                    state: Arc::new(EngineEngineState::empty()),
                    parts: PartRevisions::default(),
                },
                published_revision: None,
                started: false,
                stopped: false,
                lanes: BTreeMap::new(),
                tasks: Vec::new(),
                #[cfg(test)]
                state_pump_gate: None,
            }),
            stop: Mutex::new(Some(stop_tx)),
            stopped_signal: stopped_signal.clone(),
            shut_down: AtomicBool::new(false),
        });
        delivery.start().map_err(|error| FfiError::Host {
            detail: format!("cannot start the delivery thread: {error}"),
        })?;
        let thread_session = session.clone();
        let fire = FireOnDrop(stopped_signal);
        let spawned = std::thread::Builder::new()
            .name("TimeTug engine".to_string())
            .spawn(move || {
                let _fire = fire;
                runtime.block_on(engine_main(thread_session, stop_rx));
                drop(runtime);
            });
        if let Err(error) = spawned {
            delivery.close(false);
            return Err(FfiError::Host {
                detail: format!("cannot start the engine thread: {error}"),
            });
        }
        Ok(Arc::new(Engine {
            session,
            _typed: typed,
        }))
    }
}

/// The engine thread's one future: waits for the stop signal, cancels every task, then stops the engine.
async fn engine_main(session: Arc<Session>, stop: oneshot::Receiver<()>) {
    // Both a signal and a dropped sender end the wait.
    let _ = stop.await;
    let (tasks, lanes) = {
        let mut state = session.lock();
        (
            std::mem::take(&mut state.tasks),
            std::mem::take(&mut state.lanes),
        )
    };
    drop(lanes);
    for task in tasks {
        task.abort();
    }
    session.engine.send(EngineEngineCommand::Stop).await;
}

impl Session {
    fn lock(&self) -> MutexGuard<'_, SessionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Subscribes the pumps once, before the engine starts, so no state or event of the start is missed.
    fn start_once(self: &Arc<Self>) {
        let mut shared = self.lock();
        if shared.started || shared.stopped {
            return;
        }
        shared.started = true;
        // Only the pump owns the sender: if it ends or is aborted, all Start waiters are released.
        let (cache_published, published_revision) = watch::channel(None);
        shared.published_revision = Some(published_revision);
        #[cfg(test)]
        let mut gate = shared.state_pump_gate.take();
        drop(shared);
        let mut states = self.engine.states();
        let mut events = self.engine.events();
        let delivery = self.delivery.clone();
        let session = Arc::downgrade(self);
        let state_task = self.handle.spawn(async move {
            while states.changed().await.is_ok() {
                let state = states.borrow_and_update().clone();
                let Some(session) = session.upgrade() else {
                    break;
                };
                let summary = {
                    let mut shared = session.lock();
                    let parts =
                        PartRevisions::after(&shared.latest.state, shared.latest.parts, &state);
                    shared.latest = Latest {
                        state: Arc::new(state.clone()),
                        parts,
                    };
                    EngineStateSummary::of(&state, parts)
                };
                delivery.enqueue_state(Outgoing::State(summary));
                cache_published.send_replace(Some(state.revision));
                #[cfg(test)]
                if let Some((paused, resume)) = gate.take() {
                    let _ = paused.send(());
                    if resume.await.is_err() {
                        break;
                    }
                }
            }
        });
        let delivery = self.delivery.clone();
        let event_task = self.handle.spawn(async move {
            while let Some(event) = events.recv().await {
                // The engine host's diagnostic sink sees every diagnostic, including the persistence stores' that never
                // become events, and routes them; delivering the event as well would deliver each twice.
                if matches!(event, EngineEngineEvent::Diagnostic(_)) {
                    continue;
                }
                delivery.enqueue(Outgoing::Event(event.to_mirror()));
            }
        });
        self.track(state_task);
        self.track(event_task);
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

    /// Hands `command` to its lane; the reply reports core completion (or is dropped when the engine stops).
    fn dispatch(self: &Arc<Self>, command: EngineEngineCommand, done: CommandReply) {
        if matches!(command, EngineEngineCommand::Start) {
            self.start_once();
        }
        if matches!(command, EngineEngineCommand::CancelAuthorization) {
            let engine = self.engine.clone();
            let task = self.handle.spawn(async move {
                engine.send(EngineEngineCommand::CancelAuthorization).await;
                let _ = done.send(None);
            });
            self.track(task);
            return;
        }
        let lane = lane_for(&command);
        let sender = {
            let mut state = self.lock();
            if state.stopped {
                return;
            }
            match state.lanes.get(&lane) {
                Some(existing) => existing.clone(),
                None => {
                    let (sender, mut receiver) =
                        unbounded_channel::<(EngineEngineCommand, CommandReply)>();
                    let engine = self.engine.clone();
                    state.tasks.push(self.handle.spawn(async move {
                        while let Some((command, done)) = receiver.recv().await {
                            let is_start = matches!(command, EngineEngineCommand::Start);
                            engine.send(command).await;
                            // Sample the authoritative state after the core command, not the FFI cache.
                            let target = is_start.then(|| engine.states().borrow().revision);
                            let _ = done.send(target);
                        }
                    }));
                    state.lanes.insert(lane, sender.clone());
                    sender
                }
            }
        };
        let _ = sender.send((command, done));
    }

    async fn wait_for_publication(&self, target: u64) {
        let published_revision = self.lock().published_revision.clone();
        if let Some(mut published_revision) = published_revision {
            // The pump can coalesce publications. A newer revision also satisfies the barrier.
            let _ = published_revision
                .wait_for(|revision| revision.is_some_and(|revision| revision >= target))
                .await;
        }
    }

    fn latest(&self) -> (Arc<EngineEngineState>, PartRevisions) {
        let state = self.lock();
        (state.latest.state.clone(), state.latest.parts)
    }

    fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        self.lock().stopped = true;
        let from_callback = self.delivery.is_delivery_thread();
        self.delivery.close(!from_callback);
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

#[uniffi::export]
impl Engine {
    /// Creates the engine from its configuration, the host objects and the observer. Nothing is delivered until `start`.
    /// Throws `FfiError.InvalidConfig` for a configuration that is not acceptable.
    #[uniffi::constructor]
    pub fn new(
        config: EngineConfig,
        host: EngineHostInterfaces,
        observer: Arc<dyn EngineObserver>,
    ) -> Result<Arc<Engine>, FfiError> {
        Engine::build(config, host, observer, ClockChoice::System)
    }

    /// Construction-only probe: retains the separate callback but performs no inference.
    #[uniffi::constructor]
    pub fn new_with_typed_adjudicator(
        config: EngineConfig,
        host: EngineHostInterfaces,
        observer: Arc<dyn EngineObserver>,
        adjudicator: Arc<dyn TypedAdjudicator>,
    ) -> Result<Arc<Engine>, FfiError> {
        Self::build_with_mode(
            config,
            host,
            observer,
            ClockChoice::System,
            BuildMode::Typed(adjudicator),
        )
    }

    /// Routes the engine's typed duplicate decisions to the host's local provider. `registration` is an immutable
    /// snapshot of what the provider is; to change provider, model, locality or availability, shut this engine down
    /// and build another. Only an available on-device registration is used (anything else leaves the engine
    /// rules-only), and it is used only while inference is switched on.
    #[uniffi::constructor]
    pub fn new_with_local_decision_provider(
        config: EngineConfig,
        host: EngineHostInterfaces,
        observer: Arc<dyn EngineObserver>,
        registration: LocalDecisionRegistration,
        provider: Arc<dyn LocalDecisionProvider>,
    ) -> Result<Arc<Engine>, FfiError> {
        Self::build_with_mode(
            config,
            host,
            observer,
            ClockChoice::System,
            BuildMode::Local(registration, provider),
        )
    }

    /// Builds an engine whose typed duplicate decisions go to whichever provider model the host registers, selects
    /// and makes available while it runs (`registerRuntimeProvider` and the methods after it), with no engine
    /// reconstruction. It starts with no provider and nothing selected, so it is rules-only until the host chooses.
    /// Registering, selecting and availability never switch inference on, and nothing is ever a fallback.
    #[uniffi::constructor]
    pub fn new_with_runtime_providers(
        config: EngineConfig,
        host: EngineHostInterfaces,
        observer: Arc<dyn EngineObserver>,
    ) -> Result<Arc<Engine>, FfiError> {
        Self::build_with_mode(
            config,
            host,
            observer,
            ClockChoice::System,
            BuildMode::Runtime,
        )
    }

    /// Adds a provider instance to a runtime-provider engine. Throws `RuntimeProviderError.Duplicate` for an
    /// identifier that is registered already. Never calls `callback`.
    pub fn register_runtime_provider(
        &self,
        provider: RuntimeProviderRegistration,
        callback: Arc<dyn LocalDecisionProvider>,
    ) -> Result<(), RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self.session.engine.register_runtime_provider(
            provider.into(),
            Arc::new(LocalDecisionAdapter::new(callback)),
        )?)
    }

    /// Adds a remote provider (OpenAI, Anthropic or Jev) with its one model. It starts without consent: it cannot
    /// be selected and `transport` is never called until `setRemoteProviderConsent`.
    pub fn register_remote_provider(
        &self,
        provider: RemoteProviderRegistration,
        transport: Arc<dyn RemoteTransport>,
    ) -> Result<(), RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self.session.engine.register_remote_provider(
            provider.into(),
            Arc::new(RemoteTransportAdapter::new(transport)),
        )?)
    }

    /// Records or withdraws the user's consent to send to one remote provider. Withdrawing cancels its work in
    /// flight. The engine does not persist it: restore it after registering.
    pub fn set_remote_provider_consent(
        &self,
        provider_id: String,
        granted: bool,
    ) -> Result<(), RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self
            .session
            .engine
            .set_remote_provider_consent(&provider_id, granted)?)
    }

    /// Sends one made-up question (no calendar data) to a consented remote provider and reports how it went.
    pub async fn test_remote_provider(
        &self,
        provider_id: String,
    ) -> Result<RemoteTestOutcome, RuntimeProviderError> {
        let engine = self.session.engine.clone();
        // On the engine's runtime, which has the timer; the caller's executor is the host's.
        let mut test = AbortOnDrop(
            self.session
                .handle
                .spawn(async move { engine.test_remote_provider(&provider_id).await }),
        );
        match (&mut test.0).await {
            Ok(outcome) => Ok(outcome?.into()),
            Err(_) => Err(RuntimeProviderError::Stopped),
        }
    }

    /// Replaces a provider instance; its revision must be greater than the registered one. In-flight work for the
    /// selected model is cancelled and its late answers are discarded. The result says whether the old instance's
    /// persisted verdicts are gone (`durable`) or the write is still owed (`purgePending`: call
    /// `flushRuntimeProviderPurge`); a thrown error means nothing changed, including `stopped`.
    pub fn replace_runtime_provider(
        &self,
        provider: RuntimeProviderRegistration,
        callback: Arc<dyn LocalDecisionProvider>,
    ) -> Result<RuntimeProviderChange, RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self
            .session
            .engine
            .replace_runtime_provider(
                provider.into(),
                Arc::new(LocalDecisionAdapter::new(callback)),
            )?
            .into())
    }

    /// Removes a provider instance. A selection of it is cleared and its in-flight work is cancelled. The result says
    /// whether the persisted verdicts are gone (`durable`) or the write is still owed (`purgePending`: a failed write,
    /// or the engine has not started); a thrown error means nothing changed, including `stopped`.
    pub fn remove_runtime_provider(
        &self,
        provider_id: String,
    ) -> Result<RuntimeProviderChange, RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self
            .session
            .engine
            .remove_runtime_provider(&provider_id)?
            .into())
    }

    /// Retries the write of a pending purge and reports what the disk holds: `durable` only when the saved state
    /// equals the purged state. After `stop` it never writes and reports whether the last write caught up.
    pub fn flush_runtime_provider_purge(
        &self,
    ) -> Result<RuntimeProviderChange, RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self.session.engine.flush_runtime_provider_purge()?.into())
    }

    /// Records whether one model can answer now. Cheap: no evidence is built and the host is not called.
    pub fn update_runtime_model_availability(
        &self,
        provider_id: String,
        model_id: String,
        available: bool,
    ) -> Result<(), RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self.session.engine.update_runtime_model_availability(
            &provider_id,
            &model_id,
            available,
        )?)
    }

    /// Selects the one model used for duplicate decisions. Independent of consent: it never switches inference on.
    pub fn select_runtime_model(
        &self,
        provider_id: String,
        model_id: String,
    ) -> Result<(), RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self
            .session
            .engine
            .select_runtime_model(&provider_id, &model_id)?)
    }

    /// Deselects; the engine is rules-only again.
    pub fn clear_runtime_selection(&self) -> Result<(), RuntimeProviderError> {
        let _runtime = self.session.handle.enter();
        Ok(self.session.engine.clear_runtime_selection()?)
    }

    /// What is registered and selected now (no callbacks, no evidence).
    pub fn runtime_provider_snapshot(
        &self,
    ) -> Result<RuntimeProviderSnapshot, RuntimeProviderError> {
        Ok(self.session.engine.runtime_provider_snapshot()?.into())
    }

    /// Loads the saved state, builds the sources and refreshes once; returns when the engine finished starting. The
    /// observer's first call, a state summary, comes with it.
    pub async fn start(&self) {
        self.send(EngineCommand::Start).await;
    }

    /// Sends a command and returns when the engine finished it. Commands of one kind of work (accounts, settings,
    /// takeovers, ...) run one after another in send order; different kinds do not wait for each other. After
    /// `shutdown()` it returns at once.
    pub async fn send(&self, command: EngineCommand) {
        let (done, finished) = oneshot::channel();
        self.session.dispatch(command.to_engine(), done);
        // A dropped sender (the engine stopped, or the command was dropped after shutdown) also ends the wait.
        if let Ok(Some(target)) = finished.await {
            // Only Start waits for cache publication, outside the command lanes. Cancelling the caller
            // just drops its wait; it doesn't cancel the core command or leave an engine task waiting.
            self.session.wait_for_publication(target).await;
        }
    }

    /// The latest summary of the state (the same value the observer last got, or the empty state before `start`).
    pub fn current_summary(&self) -> EngineStateSummary {
        let (state, parts) = self.session.latest();
        EngineStateSummary::of(&state, parts)
    }

    /// The latest state in full (the summary plus events, agenda and candidates). Large: prefer the summary and fetch the
    /// parts whose revision changed.
    pub fn current_state(&self) -> EngineState {
        self.session.latest().0.as_ref().clone().to_mirror()
    }

    /// The deduplicated events of the latest state.
    pub fn current_events(&self) -> Vec<TimeTugCalendarEvent> {
        events_of(&self.session.latest().0)
    }

    /// The day agenda of the latest state.
    pub fn current_agenda(&self) -> DayAgenda {
        agenda_of(&self.session.latest().0)
    }

    /// The merge candidates of the latest state.
    pub fn current_candidates(&self) -> HashMap<String, Vec<TimeTugCalendarEvent>> {
        candidates_of(&self.session.latest().0)
    }

    /// Records the current time zone identifier. Follow it with `send(.system(.timeZoneChanged))` so the engine
    /// republishes. Throws `FfiError.InvalidConfig` for an identifier the engine does not know (the zone is unchanged).
    pub fn set_time_zone(&self, identifier: String) -> Result<(), FfiError> {
        self.session
            .zone
            .set(crate::custom_types::zone_from_identifier(&identifier)?);
        Ok(())
    }

    /// Notes something the user did in the app. Only a name on TimeTug's fixed list is accepted, such as
    /// `ui_menu_opened`; any other text is discarded and false is returned.
    pub fn record_ui_action(&self, key: String) -> bool {
        self.session.engine.record_ui_action(&key)
    }

    /// Applies the user's answers at once. Waiting reports that they no longer allow are deleted, and a request in
    /// flight is dropped. The app keeps the answers and passes them in `TelemetryOptions` at the next launch.
    pub async fn set_telemetry_consent(
        &self,
        summaries: TelemetryConsent,
        crash_reports: TelemetryConsent,
    ) -> TelemetryPersisted {
        let (summaries, crash_reports) = (summaries.to_engine(), crash_reports.to_engine());
        self.telemetry(move |engine| async move {
            engine.set_telemetry_consent(summaries, crash_reports).await
        })
        .await
        .map_or(TelemetryPersisted::Unavailable, |saved| saved.to_mirror())
    }

    /// What would be sent.
    pub async fn telemetry_preview(&self) -> TelemetryPreview {
        self.telemetry(|engine| async move { engine.telemetry_preview().await })
            .await
            .flatten()
            .into()
    }

    /// Writes the exact facts on this device, as JSON, to a file the user chose. Throws `FfiError.Host` when the file
    /// cannot be written, and when `telemetryPreview().isAvailable` is false.
    pub async fn export_telemetry(&self, path: String) -> Result<(), FfiError> {
        self.telemetry(|engine| async move { engine.export_telemetry(path.into()).await })
            .await
            .unwrap_or(Err(ExportError::Unavailable))
            .map_err(|error| FfiError::Host {
                detail: error.to_string(),
            })
    }

    /// Deletes everything telemetry recorded, and the waiting reports.
    pub async fn delete_telemetry(&self) -> TelemetryPersisted {
        self.telemetry(|engine| async move { engine.delete_telemetry().await })
            .await
            .map_or(TelemetryPersisted::Unavailable, |saved| saved.to_mirror())
    }

    /// The device is online again, so that waiting reports go out at the next check. `send(.system(.networkReturned))` does
    /// this too.
    pub fn network_available(&self) {
        self.session.engine.network_available();
    }

    /// The app is quitting as intended; without it, or `shutdown()`, the next launch counts an unexpected exit. It writes
    /// to the disk before it returns.
    pub fn note_clean_exit(&self) {
        self.session.engine.note_clean_exit();
    }

    /// Stops the engine. Idempotent. From outside an observer call it returns when no observer call is running (none
    /// starts after it returns) and the engine has stopped, so the data directory is free for a new engine; from inside
    /// an observer call it returns at once and the engine ends on its own.
    pub fn shutdown(&self) {
        self.session.shutdown();
    }
}

impl Engine {
    /// Runs telemetry work on the engine's own runtime, which has the thread for file work; `None` once it has ended.
    async fn telemetry<T, F>(&self, work: impl FnOnce(Arc<CoreEngine>) -> F) -> Option<T>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let work = work(self.session.engine.clone());
        self.session.handle.spawn(work).await.ok()
    }
}

#[cfg(feature = "test-clock")]
#[uniffi::export]
impl Engine {
    /// Like `new`, with a manual clock that starts at `clock_start` and moves only with `advance_clock`. Only the Swift
    /// tests' own build of the library has it.
    #[uniffi::constructor]
    pub fn new_for_testing(
        config: EngineConfig,
        host: EngineHostInterfaces,
        observer: Arc<dyn EngineObserver>,
        clock_start: calendar_core::Timestamp,
    ) -> Result<Arc<Engine>, FfiError> {
        Engine::build(config, host, observer, ClockChoice::Manual(clock_start))
    }

    /// Moves the manual clock forward and wakes what sleeps until then.
    pub fn advance_clock(&self, seconds: f64) {
        self.advance_manual_clock(seconds);
    }
}

#[cfg(any(test, feature = "test-clock"))]
impl Engine {
    /// Moves the manual clock of an engine built with one (`ClockChoice::Manual`).
    pub(crate) fn advance_manual_clock(&self, seconds: f64) {
        if let Some(clock) = &self.session.manual_clock {
            clock.advance(seconds);
        }
    }
}

#[cfg(test)]
impl Engine {
    /// Starts the pumps without starting the core, then pauses the state pump after its initial publication.
    pub(crate) fn pause_state_pump_after_initial_state(
        &self,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (paused, at_gate) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        self.session.lock().state_pump_gate = Some((paused, resume));
        self.session.start_once();
        (at_gate, release)
    }

    pub(crate) fn core_revision(&self) -> u64 {
        self.session.engine.states().borrow().revision
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.session.shutdown();
    }
}
