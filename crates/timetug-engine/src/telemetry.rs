//! What the host supplies for telemetry, and the store the engine records into.
//!
//! Recording touches memory only, so it is safe while the engine's lock is held. Everything that touches the disk runs
//! in `spawn_blocking`, except [`Recorder::note_clean_exit`], which an app calls while it quits.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use calendar_core::Timestamp;
use telemetry_core::{
    AppInfo, Consent, Endpoints, Key, Persisted, PostTransport, Telemetry, UnixMillis,
};
use telemetry_crash::{collect_crash_files, delete_crash_file};
use timetug_telemetry_catalogue::TimeTugCatalogue;
use tokio::runtime::Handle;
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

type Store = Telemetry<TimeTugCatalogue>;

/// The engine's telemetry. It holds the folder from `open` to `close`.
pub(crate) struct Recorder {
    host: TelemetryHost,
    state: Mutex<State>,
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
