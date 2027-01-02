//! Telemetry on the wire: the configuration, the `telemetry.*` commands and what the engine answers.

use serde::{Deserialize, Serialize};
use timetug_engine::telemetry::{
    Channel, Consent, ExportError, Persisted, Preview, TelemetryOptions,
};

/// What the user answered about one kind of report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WireConsent {
    /// The user has not answered. Nothing is sent.
    NotAsked,
    /// Nothing is sent.
    Denied,
    /// Reports are sent.
    Granted,
}

impl From<WireConsent> for Consent {
    fn from(consent: WireConsent) -> Consent {
        match consent {
            WireConsent::NotAsked => Consent::NotAsked,
            WireConsent::Denied => Consent::Denied,
            WireConsent::Granted => Consent::Granted,
        }
    }
}

/// Where the running build came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WireChannel {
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

impl From<WireChannel> for Channel {
    fn from(channel: WireChannel) -> Channel {
        match channel {
            WireChannel::Direct => Channel::Direct,
            WireChannel::Beta => Channel::Beta,
            WireChannel::AppStore => Channel::AppStore,
            WireChannel::MicrosoftStore => Channel::MicrosoftStore,
            WireChannel::Development => Channel::Development,
        }
    }
}

/// `telemetry` in the `tt_engine_create` configuration. A member of the wrong type refuses the configuration; a version
/// or an address that is not valid only turns telemetry off, with a diagnostic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireTelemetry {
    /// The telemetry folder, used for nothing else.
    pub directory: String,
    /// The app's version, such as `2.3.0`.
    pub app_version: String,
    /// The system's version in numbers only, such as `10.0.26100`.
    pub os_version: String,
    /// Where the build came from.
    pub channel: WireChannel,
    /// The user's answer about weekly summaries.
    pub summaries_consent: WireConsent,
    /// The user's answer about crash reports.
    pub crash_consent: WireConsent,
    /// For test builds: an `https` address without a path that gets the reports instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_override: Option<String>,
}

impl WireTelemetry {
    /// The engine's form.
    pub fn options(&self) -> TelemetryOptions {
        TelemetryOptions {
            directory: self.directory.clone(),
            app_version: self.app_version.clone(),
            os_version: self.os_version.clone(),
            channel: self.channel.into(),
            summaries: self.summaries_consent.into(),
            crash_reports: self.crash_consent.into(),
            endpoint_override: self.endpoint_override.clone(),
        }
    }
}

/// The `telemetry.*` commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TelemetryCommand {
    /// The user answered, or changed an answer.
    Consent {
        /// About weekly summaries.
        summaries: Consent,
        /// About crash reports.
        crash_reports: Consent,
    },
    /// The user did something in the app.
    UiAction {
        /// A name on TimeTug's fixed list.
        key: String,
    },
    /// Show what would be sent.
    Preview,
    /// Write the exact facts to a file.
    Export {
        /// The file the user chose.
        path: String,
    },
    /// Delete everything that was recorded.
    Delete,
    /// The device is online again.
    NetworkAvailable,
    /// The app is quitting as intended.
    CleanExit,
}

/// Payload of `event.telemetryResult`, the answer to `telemetry.consent`, `.export`, `.delete` and `.cleanExit`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTelemetryResult {
    /// Absent when it worked. `pending`: the disk refused some of it and the engine tries again. `unavailable`:
    /// telemetry is off or in use by another copy of the app. `failed`: the file could not be written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<Persisted> for WireTelemetryResult {
    fn from(saved: Persisted) -> WireTelemetryResult {
        let error = match saved {
            Persisted::Durable => None,
            Persisted::Pending => Some("pending".to_string()),
            Persisted::Unavailable => Some("unavailable".to_string()),
        };
        WireTelemetryResult { error }
    }
}

impl From<Result<(), ExportError>> for WireTelemetryResult {
    fn from(written: Result<(), ExportError>) -> WireTelemetryResult {
        let error = match written {
            Ok(()) => None,
            Err(ExportError::Unavailable) => Some("unavailable".to_string()),
            Err(_) => Some("failed".to_string()),
        };
        WireTelemetryResult { error }
    }
}

/// Payload of `event.telemetryPreview`, the answer to `telemetry.preview`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireTelemetryPreview {
    /// The waiting reports, as the JSON texts that will be sent.
    pub waiting: Vec<String>,
    /// The summary of the current week so far, as a JSON text. `{}` when nothing was recorded.
    pub current_week_so_far: String,
    /// `unavailable` when telemetry is off or in use by another copy of the app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<Option<Preview>> for WireTelemetryPreview {
    fn from(preview: Option<Preview>) -> WireTelemetryPreview {
        match preview {
            Some(preview) => WireTelemetryPreview {
                waiting: preview.waiting,
                current_week_so_far: preview.current_week_so_far,
                error: None,
            },
            None => WireTelemetryPreview {
                waiting: Vec::new(),
                current_week_so_far: "{}".to_string(),
                error: Some("unavailable".to_string()),
            },
        }
    }
}
