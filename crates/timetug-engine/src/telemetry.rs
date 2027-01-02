//! What the host supplies for telemetry, and the store the engine records into.
//!
//! Recording touches memory only, so it is safe while the engine's lock is held. Everything that touches the disk runs
//! in `spawn_blocking`, except `note_clean_exit`, which an app calls while it quits.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use calendar_core::Timestamp;
use calendar_core::http::{HttpRequest, HttpTransport};
use calendar_core::url_string::UrlString;
use telemetry_core::{
    AppInfo, Arch, Endpoints, HttpsUrl, InvalidAppInfo, Key, Platform, PostResponse, PostTransport,
    Telemetry, TransportUnavailable, UnixMillis,
};
pub use telemetry_core::{Channel, Consent, ExportError, Persisted, Preview};
use telemetry_crash::{collect_crash_files, delete_crash_file, install_panic_hook};
use timetug_telemetry_catalogue::TimeTugCatalogue;
use tokio::runtime::Handle;
use tokio::sync::{Notify, watch};
use tokio::task::spawn_blocking;

use crate::accounts::cancellation::CancelToken;

/// What the host supplies for telemetry.
#[derive(Clone)]
pub struct TelemetryHost {
    /// The folder for facts, waiting reports and crash files. The crash hook and crash writer use the same one.
    pub directory: PathBuf,
    /// The build that is running.
    pub app: AppInfo,
    /// The user's answer about weekly summaries.
    pub summaries: Consent,
    /// The user's answer about crash reports.
    pub crash_reports: Consent,
    /// Where reports go; `None` records but never sends.
    pub endpoints: Option<Endpoints>,
    /// Sends a report.
    pub transport: Arc<dyn PostTransport>,
}

/// The address reports go to. Released apps keep it for years: when the server moves, its DNS record changes, not this.
const SERVER: &str = "https://telemetry.binarycompanion.com";

/// What an app says about telemetry, in plain values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetryOptions {
    /// See [`TelemetryHost::directory`].
    pub directory: String,
    /// The app's version, such as `2.3.0`.
    pub app_version: String,
    /// The system's version in numbers, such as `27.3`.
    pub os_version: String,
    /// Where the build came from.
    pub channel: Channel,
    /// The user's answer about weekly summaries.
    pub summaries: Consent,
    /// The user's answer about crash reports.
    pub crash_reports: Consent,
    /// Another server, for test builds: an `https` address without a path.
    pub endpoint_override: Option<String>,
}

/// Why telemetry options were refused. It holds none of the refused text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidTelemetry {
    /// The folder is empty.
    #[error("the telemetry folder is empty")]
    Directory,
    /// A version is not one.
    #[error(transparent)]
    App(#[from] InvalidAppInfo),
    /// The other server's address is not an `https` address without a path.
    #[error("the telemetry address is not valid")]
    Endpoint,
    /// This platform or processor is not one that telemetry knows.
    #[error("telemetry does not support this platform")]
    Platform,
}

impl TelemetryOptions {
    /// Checks the options. Reports go through `http`, the host's own transport.
    pub fn into_host(
        self,
        http: Arc<dyn HttpTransport>,
    ) -> Result<TelemetryHost, InvalidTelemetry> {
        if self.directory.trim().is_empty() {
            return Err(InvalidTelemetry::Directory);
        }
        let server = self.endpoint_override.as_deref().unwrap_or(SERVER);
        Ok(TelemetryHost {
            directory: PathBuf::from(&self.directory),
            app: app_info(&self.app_version, &self.os_version, self.channel)?,
            summaries: self.summaries,
            crash_reports: self.crash_reports,
            endpoints: Some(endpoints(server)?),
            transport: Arc::new(HttpPost(http)),
        })
    }
}

fn endpoints(server: &str) -> Result<Endpoints, InvalidTelemetry> {
    let server = server.strip_suffix('/').unwrap_or(server);
    let has_path = server
        .strip_prefix("https://")
        .is_none_or(|host| host.contains(['/', '?', '#']));
    if has_path {
        return Err(InvalidTelemetry::Endpoint);
    }
    let url =
        |path| HttpsUrl::new(&format!("{server}{path}")).map_err(|_| InvalidTelemetry::Endpoint);
    Ok(Endpoints {
        summaries: url("/v1/summary")?,
        crash_reports: url("/v1/crash")?,
    })
}

/// The platform and processor come from the build, so that the crash hook and the engine always agree.
fn app_info(
    app_version: &str,
    os_version: &str,
    channel: Channel,
) -> Result<AppInfo, InvalidTelemetry> {
    let platform = if cfg!(target_os = "macos") {
        Platform::Macos
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "ios") {
        Platform::Ios
    } else if cfg!(target_os = "android") {
        Platform::Android
    } else if cfg!(target_os = "linux") {
        Platform::Linux
    } else {
        return Err(InvalidTelemetry::Platform);
    };
    let arch = if cfg!(target_arch = "aarch64") {
        Arch::Arm64
    } else if cfg!(target_arch = "x86_64") {
        Arch::X64
    } else {
        return Err(InvalidTelemetry::Platform);
    };
    Ok(AppInfo::new(
        platform,
        app_version,
        os_version,
        arch,
        channel,
    )?)
}

/// Leaves a file in `directory`, the telemetry folder, when the engine panics. Call it once at launch, before the
/// engine is made. False when a version is not valid or the hook is already installed.
pub fn install_crash_hook(
    directory: &str,
    app_version: &str,
    os_version: &str,
    channel: Channel,
) -> bool {
    !directory.trim().is_empty()
        && app_info(app_version, os_version, channel).is_ok_and(|app| {
            install_panic_hook(PathBuf::from(directory), app, crate::clock::crash_time).is_ok()
        })
}

/// Posts through the host's transport for calendar requests.
struct HttpPost(Arc<dyn HttpTransport>);

#[async_trait]
impl PostTransport for HttpPost {
    async fn post(
        &self,
        url: &HttpsUrl,
        body: Vec<u8>,
    ) -> Result<PostResponse, TransportUnavailable> {
        let url = UrlString::parse(url.as_str()).ok_or(TransportUnavailable)?;
        let mut request = HttpRequest::new(url);
        request.method = "POST".to_string();
        request
            .headers
            .insert("Content-Type".to_string(), "application/json".to_string());
        request.body = Some(body);
        let response = self
            .0
            .send(request)
            .await
            .map_err(|_| TransportUnavailable)?;
        Ok(PostResponse {
            status: u16::try_from(response.status).unwrap_or(0), // not a status, so it is tried again
            retry_after_seconds: response
                .header("retry-after")
                .and_then(|seconds| seconds.trim().parse().ok()),
        })
    }
}

type Store = Telemetry<TimeTugCatalogue>;

/// The engine's telemetry. It holds the folder from `open` to `close`.
///
/// The disk may hang, so nothing here waits for it on the engine's thread: a takeover must not depend on it.
pub(crate) struct Recorder {
    host: TelemetryHost,
    state: Mutex<State>,
    /// Held while answers are applied, so that the latest one is applied last. Take it before `state`.
    applying: Mutex<()>,
    is_opened: watch::Sender<bool>,
    network_is_back: AtomicBool,
    network: Notify,
}

struct State {
    summaries: Consent,
    crash_reports: Consent,
    /// `None` too when the folder cannot be used.
    store: Option<Arc<Store>>,
    is_opening: bool,
    /// What happened while the folder was opening.
    early: Vec<(Fact, UnixMillis)>,
    is_closed: bool,
    last_levels: Option<(i64, Vec<(Key, u32)>)>,
}

#[derive(Clone, Copy)]
enum Fact {
    Count(Key),
    Flag(Key),
}

const MAX_EARLY: usize = 256;

pub(crate) fn unix_millis(at: Timestamp) -> UnixMillis {
    UnixMillis(at.as_millisecond())
}

fn record(store: &Store, fact: Fact, at: UnixMillis) {
    match fact {
        Fact::Count(key) => store.count(key, at),
        Fact::Flag(key) => store.flag(key, at),
    }
}

/// Says that opening has ended, however it ended.
struct Opening(Arc<Recorder>);

impl Drop for Opening {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.is_opening = false;
        state.early = Vec::new();
        drop(state);
        self.0.is_opened.send_replace(true);
    }
}

impl Recorder {
    pub(crate) fn new(host: TelemetryHost) -> Arc<Recorder> {
        Arc::new(Recorder {
            state: Mutex::new(State {
                summaries: host.summaries,
                crash_reports: host.crash_reports,
                store: None,
                is_opening: false,
                early: Vec::new(),
                is_closed: false,
                last_levels: None,
            }),
            applying: Mutex::default(),
            is_opened: watch::Sender::new(false),
            network_is_back: AtomicBool::new(false),
            network: Notify::new(),
            host,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_applying(&self) -> MutexGuard<'_, ()> {
        self.applying.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answers(&self) -> (Consent, Consent) {
        let state = self.lock();
        (state.summaries, state.crash_reports)
    }

    fn store(&self) -> Option<Arc<Store>> {
        self.lock().store.clone()
    }

    /// Starts to open the folder, on another thread, and returns at once.
    pub(crate) fn open(self: &Arc<Self>, now: Timestamp) {
        self.lock().is_opening = true;
        let (opening, now) = (Opening(self.clone()), unix_millis(now));
        drop(spawn_blocking(move || opening.0.open_now(now)));
    }

    /// Opens the folder and takes in the crashes of earlier runs.
    fn open_now(&self, now: UnixMillis) {
        let directory = &self.host.directory;
        let (summaries, crash_reports) = self.answers();
        let store = Arc::new(Store::open(
            directory.clone(),
            self.host.app.clone(),
            summaries,
            crash_reports,
            now,
        ));
        if store.flush(now) == Persisted::Unavailable {
            return; // another copy of the app has the folder, and its crash files
        }
        {
            let _applying = self.lock_applying();
            let (latest_summaries, latest_crash_reports) = self.answers();
            if (latest_summaries, latest_crash_reports) != (summaries, crash_reports) {
                let _ = store.set_consent(latest_summaries, latest_crash_reports); // answered meanwhile
            }
        }
        for crash in collect_crash_files(directory) {
            let id = crash.report_id();
            if store.submit_crash(crash, now) == Persisted::Durable {
                delete_crash_file(directory, &id); // otherwise collected again at the next start
            }
        }
        let mut state = self.lock();
        for (fact, at) in std::mem::take(&mut state.early) {
            record(&store, fact, at);
        }
        if state.is_closed {
            drop(state);
            let _ = store.flush(now); // what the disk refuses now is lost
            store.mark_clean_exit();
            return;
        }
        state.is_opening = false;
        state.store = Some(store);
    }

    /// Returns once opening has ended, whether or not the folder can be used.
    pub(crate) async fn opened(&self) {
        let _ = self.is_opened.subscribe().wait_for(|opened| *opened).await;
    }

    fn note(&self, fact: Fact, now: Timestamp) {
        let at = unix_millis(now);
        let mut state = self.lock();
        if let Some(store) = &state.store {
            record(store, fact, at);
        } else if state.is_opening && state.early.len() < MAX_EARLY {
            state.early.push((fact, at));
        }
    }

    pub(crate) fn count(&self, key: Key, now: Timestamp) {
        self.note(Fact::Count(key), now);
    }

    pub(crate) fn flag(&self, key: Key, now: Timestamp) {
        self.note(Fact::Flag(key), now);
    }

    /// Notes how the app is set up: once a day and whenever it changed, so that every week has it.
    pub(crate) fn setup(&self, levels: Vec<(Key, u32)>, features: &[Key], now: Timestamp) {
        let day = now.as_second().div_euclid(86_400);
        let store = {
            let mut state = self.lock();
            let Some(store) = state.store.clone() else {
                return;
            };
            let seen = Some((day, levels.clone()));
            let is_new = state.last_levels != seen;
            state.last_levels = seen;
            is_new.then_some(store)
        };
        if let Some(store) = store {
            for (key, value) in levels {
                store.level(key, value, unix_millis(now));
            }
        }
        for key in features {
            self.flag(*key, now);
        }
    }

    /// Runs file work on a thread that may block, once the folder is open; `None` when it cannot be used.
    pub(crate) async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Store) -> T + Send + 'static,
    ) -> Option<T> {
        let is_opening = self.lock().is_opening;
        if is_opening {
            self.opened().await;
        }
        let store = self.store()?;
        spawn_blocking(move || work(&store)).await.ok()
    }

    pub(crate) async fn set_consent(
        self: &Arc<Self>,
        summaries: Consent,
        crash_reports: Consent,
    ) -> Persisted {
        {
            let mut state = self.lock();
            state.summaries = summaries;
            state.crash_reports = crash_reports;
        }
        let recorder = self.clone();
        self.with_store(move |store| {
            let _applying = recorder.lock_applying();
            // Threads can overtake each other, so each applies the latest answers and not its own.
            let (summaries, crash_reports) = recorder.answers();
            store.set_consent(summaries, crash_reports)
        })
        .await
        .unwrap_or(Persisted::Unavailable)
    }

    /// Writes to the disk, and sends what is due. Ends early, dropping a request in flight, when `token` is cancelled.
    pub(crate) async fn check(&self, now: Timestamp, token: CancelToken) {
        let (transport, endpoints) = (self.host.transport.clone(), self.host.endpoints.clone());
        let (runtime, now) = (Handle::current(), unix_millis(now));
        let network_returned = self.network_is_back.swap(false, Ordering::SeqCst);
        self.with_store(move |store| {
            if network_returned {
                store.network_returned(now);
            }
            let Some(endpoints) = endpoints else {
                let _ = store.flush(now); // what the disk refuses is tried again at the next check
                return;
            };
            runtime.block_on(async {
                tokio::select! {
                    biased;
                    () = token.cancelled() => {}
                    _ = store.deliver(transport.as_ref(), &endpoints, now) => {}
                }
            });
        })
        .await;
    }

    /// Only leaves a note for the next check, which it wakes.
    pub(crate) fn network_returned(&self) {
        self.network_is_back.store(true, Ordering::SeqCst);
        self.network.notify_one();
    }

    /// Returns when the network came back and no check has run since.
    pub(crate) async fn network_is_back(&self) {
        while !self.network_is_back.load(Ordering::SeqCst) {
            self.network.notified().await;
        }
    }

    pub(crate) fn note_clean_exit(&self, now: Timestamp) {
        if let Some(store) = self.store() {
            let _ = store.flush(unix_millis(now)); // what the disk refuses now is lost
            store.mark_clean_exit();
        }
    }

    /// The last write. Afterwards another engine can use the folder.
    pub(crate) async fn close(&self, now: Timestamp) {
        let (store, is_opening) = {
            let mut state = self.lock();
            state.is_closed = true;
            (state.store.take(), state.is_opening)
        };
        if is_opening {
            self.opened().await;
        }
        if let Some(store) = store {
            let now = unix_millis(now);
            let _ = spawn_blocking(move || {
                let _ = store.flush(now); // what the disk refuses now is lost
                store.mark_clean_exit();
            })
            .await;
        }
    }
}
