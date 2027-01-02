//! Telemetry for Swift and Kotlin hosts: the options, the user's answers, and what the engine reports back.

use timetug_engine::telemetry as engine;

use crate::values::{ToEngine, ToMirror};

/// What the user answered about one kind of report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, uniffi::Enum)]
pub enum TelemetryConsent {
    /// The user has not answered. Nothing is sent.
    #[default]
    NotAsked,
    /// Nothing is sent, and waiting reports are deleted.
    Denied,
    /// Reports are sent.
    Granted,
}

impl ToEngine for TelemetryConsent {
    type Engine = engine::Consent;
    fn to_engine(self) -> engine::Consent {
        match self {
            TelemetryConsent::NotAsked => engine::Consent::NotAsked,
            TelemetryConsent::Denied => engine::Consent::Denied,
            TelemetryConsent::Granted => engine::Consent::Granted,
        }
    }
}

/// Where the running build came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum TelemetryChannel {
    /// Downloaded from the website.
    Direct,
    /// A beta build.
    Beta,
    /// Apple's App Store.
    AppStore,
    /// The Microsoft Store.
    MicrosoftStore,
    /// A developer's build. It never sends anything.
    Development,
}

impl ToEngine for TelemetryChannel {
    type Engine = engine::Channel;
    fn to_engine(self) -> engine::Channel {
        match self {
            TelemetryChannel::Direct => engine::Channel::Direct,
            TelemetryChannel::Beta => engine::Channel::Beta,
            TelemetryChannel::AppStore => engine::Channel::AppStore,
            TelemetryChannel::MicrosoftStore => engine::Channel::MicrosoftStore,
            TelemetryChannel::Development => engine::Channel::Development,
        }
    }
}

/// Turns telemetry on. Facts are kept in `directory` from the start; they are sent only with the user's consent.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TelemetryOptions {
    /// The telemetry folder, used for nothing else. Pass the same one to `installCrashHook`. Created if missing.
    pub directory: String,
    /// The app's version, such as `2.3.0`.
    pub app_version: String,
    /// The system's version in numbers only, such as `27.3`.
    pub os_version: String,
    /// Where the build came from.
    pub channel: TelemetryChannel,
    /// The user's answer about weekly summaries, which the app keeps and passes at every launch.
    pub summaries_consent: TelemetryConsent,
    /// The user's answer about crash reports, kept in the same way.
    pub crash_consent: TelemetryConsent,
    /// For test builds: an `https` address without a path that gets the reports instead.
    #[uniffi(default = None)]
    pub endpoint_override: Option<String>,
}

impl ToEngine for TelemetryOptions {
    type Engine = engine::TelemetryOptions;
    fn to_engine(self) -> engine::TelemetryOptions {
        engine::TelemetryOptions {
            directory: self.directory,
            app_version: self.app_version,
            os_version: self.os_version,
            channel: self.channel.to_engine(),
            summaries: self.summaries_consent.to_engine(),
            crash_reports: self.crash_consent.to_engine(),
            endpoint_override: self.endpoint_override,
        }
    }
}

/// Whether a change reached the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum TelemetryPersisted {
    /// It is on the disk.
    Durable,
    /// The disk refused some of it. The engine tries again. Tell the user.
    Pending,
    /// Telemetry is off, the engine is not started or already stopped, or another copy of the app uses the folder.
    Unavailable,
}

impl ToMirror for engine::Persisted {
    type Mirror = TelemetryPersisted;
    fn to_mirror(self) -> TelemetryPersisted {
        match self {
            engine::Persisted::Durable => TelemetryPersisted::Durable,
            engine::Persisted::Pending => TelemetryPersisted::Pending,
            engine::Persisted::Unavailable => TelemetryPersisted::Unavailable,
        }
    }
}

/// What would be sent, as JSON texts to show to the user.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TelemetryPreview {
    /// False when there is nothing to show because telemetry is off, the engine is not started, or another copy of the app
    /// uses the folder.
    pub is_available: bool,
    /// The waiting reports, exactly as they will be sent.
    pub waiting: Vec<String>,
    /// The summary of the current week so far. `{}` when nothing was recorded.
    pub current_week_so_far: String,
}

impl From<Option<engine::Preview>> for TelemetryPreview {
    fn from(preview: Option<engine::Preview>) -> TelemetryPreview {
        match preview {
            Some(preview) => TelemetryPreview {
                is_available: true,
                waiting: preview.waiting,
                current_week_so_far: preview.current_week_so_far,
            },
            None => TelemetryPreview {
                is_available: false,
                waiting: Vec::new(),
                current_week_so_far: "{}".to_string(),
            },
        }
    }
}

/// Leaves a file in `directory`, the telemetry folder, when the engine crashes; the next engine started with
/// `TelemetryOptions` picks it up. Call it once at launch, before the first engine is made. Returns false when a version
/// is not valid or the hook is already installed.
#[uniffi::export]
pub fn install_crash_hook(
    directory: String,
    app_version: String,
    os_version: String,
    channel: TelemetryChannel,
) -> bool {
    engine::install_crash_hook(&directory, &app_version, &os_version, channel.to_engine())
}
