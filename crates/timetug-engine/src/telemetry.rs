//! What the host supplies for telemetry, and the store the engine records into.
//!
//! Recording touches memory only, so it is safe while the engine's lock is held. Everything that touches the disk runs
//! in `spawn_blocking`, except [`Recorder::note_clean_exit`], which an app calls while it quits.

use std::path::PathBuf;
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
use tokio::sync::watch;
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

/// The address reports go to. Nothing can be sent while there is none: the server does not exist yet.
const SERVER: Option<&str> = None;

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
        let server = self.endpoint_override.as_deref().or(SERVER);
        Ok(TelemetryHost {
            directory: PathBuf::from(&self.directory),
            app: app_info(&self.app_version, &self.os_version, self.channel)?,
            summaries: self.summaries,
            crash_reports: self.crash_reports,
            endpoints: server.map(endpoints).transpose()?,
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
pub(crate) struct Recorder {
    host: TelemetryHost,
    state: Mutex<State>,
    is_opened: watch::Sender<bool>,
}

struct State {
    summaries: Consent,
    crash_reports: Consent,
    store: Option<Arc<Store>>,
    is_closed: bool,
    last_levels: Option<(i64, Vec<(Key, u32)>)>,
}

pub(crate) fn unix_millis(at: Timestamp) -> UnixMillis {
    UnixMillis(at.as_millisecond())
}

impl Recorder {
    pub(crate) fn new(host: TelemetryHost) -> Arc<Recorder> {
        Arc::new(Recorder {
            state: Mutex::new(State {
                summaries: host.summaries,
                crash_reports: host.crash_reports,
                store: None,
                is_closed: false,
                last_levels: None,
            }),
            is_opened: watch::Sender::new(false),
            host,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn store(&self) -> Option<Arc<Store>> {
        self.lock().store.clone()
    }

    /// Opens the folder and takes in the crashes of earlier runs.
    pub(crate) async fn open(self: &Arc<Self>, now: Timestamp) {
        let (recorder, now) = (self.clone(), unix_millis(now));
        let _ = spawn_blocking(move || {
            let host = &recorder.host;
            let (summaries, crash_reports) = {
                let state = recorder.lock();
                (state.summaries, state.crash_reports)
            };
            let store = Arc::new(Store::open(
                host.directory.clone(),
                host.app.clone(),
                summaries,
                crash_reports,
                now,
            ));
            {
                let mut state = recorder.lock();
                if state.is_closed {
                    store.mark_clean_exit();
                    return;
                }
                if (state.summaries, state.crash_reports) != (summaries, crash_reports) {
                    let _ = store.set_consent(state.summaries, state.crash_reports); // answered meanwhile
                }
                state.store = Some(store.clone());
            }
            for crash in collect_crash_files(&host.directory) {
                let id = crash.report_id();
                if store.submit_crash(crash, now) == Persisted::Durable {
                    delete_crash_file(&host.directory, &id); // otherwise collected again at the next start
                }
            }
        })
        .await;
        self.is_opened.send_replace(true);
    }

    /// Returns once `open` has run, whether or not the folder could be used.
    pub(crate) async fn opened(&self) {
        let _ = self.is_opened.subscribe().wait_for(|opened| *opened).await;
    }

    pub(crate) fn count(&self, key: Key, now: Timestamp) {
        if let Some(store) = self.store() {
            store.count(key, unix_millis(now));
        }
    }

    pub(crate) fn flag(&self, key: Key, now: Timestamp) {
        if let Some(store) = self.store() {
            store.flag(key, unix_millis(now));
        }
    }

    /// Notes how the app is set up: once a day and whenever it changed, so that every week has it.
    pub(crate) fn setup(&self, levels: Vec<(Key, u32)>, features: &[Key], now: Timestamp) {
        let day = now.as_second().div_euclid(86_400);
        let store = {
            let mut state = self.lock();
            let seen = Some((day, levels.clone()));
            if state.last_levels == seen {
                None
            } else {
                state.last_levels = seen;
                state.store.clone()
            }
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

    /// Runs file work on a thread that may block; `None` while the folder is not open.
    pub(crate) async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Store) -> T + Send + 'static,
    ) -> Option<T> {
        let store = self.store()?;
        spawn_blocking(move || work(&store)).await.ok()
    }

    pub(crate) async fn set_consent(
        &self,
        summaries: Consent,
        crash_reports: Consent,
    ) -> Persisted {
        {
            let mut state = self.lock();
            state.summaries = summaries;
            state.crash_reports = crash_reports;
        }
        self.with_store(move |store| store.set_consent(summaries, crash_reports))
            .await
            .unwrap_or(Persisted::Unavailable)
    }

    /// Writes to the disk, and sends what is due. Ends early, dropping a request in flight, when `token` is cancelled.
    pub(crate) async fn check(&self, now: Timestamp, token: CancelToken) {
        let (transport, endpoints) = (self.host.transport.clone(), self.host.endpoints.clone());
        let (runtime, now) = (Handle::current(), unix_millis(now));
        self.with_store(move |store| {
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

    pub(crate) fn network_returned(&self, now: Timestamp) {
        if let Some(store) = self.store() {
            store.network_returned(unix_millis(now));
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
        let store = {
            let mut state = self.lock();
            state.is_closed = true;
            state.store.take()
        };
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
