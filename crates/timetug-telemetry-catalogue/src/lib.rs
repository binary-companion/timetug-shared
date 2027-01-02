//! The fixed list of facts TimeTug can record. Nothing else is ever recorded or sent.
//!
//! The list is add-only, and `fixtures/telemetry/catalogue-1.json` holds the published version 1. The crate does not
//! depend on the engine, so the server that receives the summaries can use it too.

use telemetry_core::{Catalogue, Key};

/// TimeTug's catalogue.
#[derive(Clone, Copy, Debug)]
pub struct TimeTugCatalogue;

/// A takeover was shown, on screen or as a toast.
pub const TAKEOVER_SHOWN: Key = plain("takeover_shown");
/// The user joined the meeting from a takeover.
pub const TAKEOVER_JOINED: Key = plain("takeover_joined");
/// The user snoozed a takeover.
pub const TAKEOVER_SNOOZED: Key = plain("takeover_snoozed");
/// The user dismissed a takeover.
pub const TAKEOVER_DISMISSED: Key = plain("takeover_dismissed");
/// A takeover was shown more than 10 seconds late because the engine's timer was late. A computer that was asleep
/// counts too.
pub const TAKEOVER_LATE_TIMER: Key = labelled("takeover_late", "timer");
/// A takeover was shown more than 10 seconds late although the engine asked for it in time.
pub const TAKEOVER_LATE_SCREEN: Key = labelled("takeover_late", "screen");
/// A text model judges duplicates.
pub const FEATURE_INFERENCE: Key = labelled("feature", "inference");
/// The computer's own calendar is used.
pub const FEATURE_SYSTEM_CALENDAR: Key = labelled("feature", "system_calendar");

const UI_ACTIONS: [Key; 2] = [plain("ui_menu_opened"), plain("ui_settings_opened")];

/// Who supplies a calendar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Provider {
    /// Google Calendar.
    Google,
    /// Outlook or Microsoft 365, by either sign-in.
    Microsoft,
    /// iCloud.
    Icloud,
    /// Any other CalDAV server.
    Caldav,
    /// A subscribed iCalendar address.
    IcalSubscription,
    /// The computer's own calendar. It is not an account.
    System,
    /// A provider that this list does not know yet.
    Other,
}

impl Provider {
    /// Every provider, in declaration order.
    pub const ALL: [Provider; 7] = [
        Provider::Google,
        Provider::Microsoft,
        Provider::Icloud,
        Provider::Caldav,
        Provider::IcalSubscription,
        Provider::System,
        Provider::Other,
    ];

    /// The provider of a connector kind. An ID that is not listed becomes [`Provider::Other`] and is not kept.
    pub fn from_kind_id(kind_id: &str) -> Provider {
        match kind_id {
            "google" => Provider::Google,
            "microsoft" | "microsoft-brokered" => Provider::Microsoft,
            "icloud" => Provider::Icloud,
            "caldav" => Provider::Caldav,
            "icalsub" => Provider::IcalSubscription,
            "eventkit" => Provider::System,
            _ => Provider::Other,
        }
    }
}

/// Why a calendar could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailureKind {
    /// The user must sign in again.
    Auth,
    /// The system has not granted access.
    Permission,
    /// The server could not be reached.
    Network,
    /// The server asked to slow down.
    RateLimited,
    /// The server failed.
    Server,
    /// The answer could not be understood.
    InvalidResponse,
    /// Anything else.
    Other,
}

impl FailureKind {
    /// Every kind, in declaration order.
    pub const ALL: [FailureKind; 7] = [
        FailureKind::Auth,
        FailureKind::Permission,
        FailureKind::Network,
        FailureKind::RateLimited,
        FailureKind::Server,
        FailureKind::InvalidResponse,
        FailureKind::Other,
    ];
}

/// A calendar of `provider` changed from working to failing.
pub fn refresh_failure(provider: Provider, kind: FailureKind) -> Key {
    FAILURES[provider as usize][kind as usize]
}

/// The number of connected accounts of `provider`.
pub fn accounts(provider: Provider) -> Key {
    labelled(
        "accounts",
        match provider {
            Provider::Google => "google",
            Provider::Microsoft => "microsoft",
            Provider::Icloud => "icloud",
            Provider::Caldav => "caldav",
            Provider::IcalSubscription => "icalsub",
            Provider::System | Provider::Other => "other",
        },
    )
}

/// The action an app reports by name, or nothing when the name is not on the list.
pub fn ui_action(name: &str) -> Option<Key> {
    UI_ACTIONS.into_iter().find(|key| key.name == name)
}

impl Catalogue for TimeTugCatalogue {
    const PRODUCT: &'static str = "timetug";
    const CATALOGUE_VERSION: u32 = 1;

    fn counts() -> &'static [Key] {
        &COUNTS
    }

    fn flags() -> &'static [Key] {
        const FLAGS: [Key; 4] = [
            FEATURE_INFERENCE,
            FEATURE_SYSTEM_CALENDAR,
            UI_ACTIONS[0],
            UI_ACTIONS[1],
        ];
        &FLAGS
    }

    fn levels() -> &'static [Key] {
        const LEVELS: [Key; 6] = [
            labelled("accounts", "google"),
            labelled("accounts", "microsoft"),
            labelled("accounts", "icloud"),
            labelled("accounts", "caldav"),
            labelled("accounts", "icalsub"),
            labelled("accounts", "other"),
        ];
        &LEVELS
    }
}

const fn plain(name: &'static str) -> Key {
    Key { name, label: None }
}

const fn labelled(name: &'static str, label: &'static str) -> Key {
    Key {
        name,
        label: Some(label),
    }
}

/// The failure keys of one provider, in the order of [`FailureKind::ALL`].
macro_rules! failures_of {
    ($provider:literal) => {
        [
            labelled("refresh_failures", concat!($provider, ".auth")),
            labelled("refresh_failures", concat!($provider, ".permission")),
            labelled("refresh_failures", concat!($provider, ".network")),
            labelled("refresh_failures", concat!($provider, ".rate_limited")),
            labelled("refresh_failures", concat!($provider, ".server")),
            labelled("refresh_failures", concat!($provider, ".invalid_response")),
            labelled("refresh_failures", concat!($provider, ".other")),
        ]
    };
}

/// In the order of [`Provider::ALL`].
static FAILURES: [[Key; 7]; 7] = [
    failures_of!("google"),
    failures_of!("microsoft"),
    failures_of!("icloud"),
    failures_of!("caldav"),
    failures_of!("icalsub"),
    failures_of!("system"),
    failures_of!("other"),
];

static COUNTS: [Key; 6 + 49] = {
    let mut all = [TAKEOVER_SHOWN; 6 + 49];
    all[1] = TAKEOVER_JOINED;
    all[2] = TAKEOVER_SNOOZED;
    all[3] = TAKEOVER_DISMISSED;
    all[4] = TAKEOVER_LATE_TIMER;
    all[5] = TAKEOVER_LATE_SCREEN;
    let mut index = 0;
    while index < 49 {
        all[6 + index] = FAILURES[index / 7][index % 7];
        index += 1;
    }
    all
};
