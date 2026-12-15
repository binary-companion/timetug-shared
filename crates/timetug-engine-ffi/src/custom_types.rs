//! The custom types of the bindings: the engine's own value types, passed across the boundary as a builtin type and shown
//! to Swift as a Foundation type by `uniffi.toml` (`Timestamp` as `Date`, `Zone` as `TimeZone`, `UrlString` as `URL`,
//! `Uuid` as `UUID`). Durations stay `f64` seconds, which Swift spells `TimeInterval`.
//!
//! A custom type that cannot be lifted is a `fatalError` in a Swift function that does not throw, and a typed error in one
//! that does (`docs/bindings-spike.md`). So a lift here fails only for a value no host can produce by accident (an unknown
//! zone identifier, text that is not a URL or a UUID), and `Timestamp` never fails: it is clamped.

use calendar_core::Timestamp;
use calendar_core::time::Zone;
use calendar_core::url_string::UrlString;
use uuid::Uuid;

use crate::errors::FfiError;

/// `Timestamp` as milliseconds since 1970, rounded half up to the nearest millisecond (what a Swift `Date` converts to).
pub fn timestamp_to_millis(timestamp: Timestamp) -> i64 {
    let rounded = (timestamp.as_nanosecond() + 500_000).div_euclid(1_000_000);
    // `Timestamp` spans years -9999 to 9999, so the millisecond count always fits `i64`.
    i64::try_from(rounded).unwrap_or(if rounded < 0 { i64::MIN } else { i64::MAX })
}

/// The largest millisecond count that lifts to its exact instant: the start of `Timestamp::MAX`'s final second.
/// Jiff 0.2 accepted milliseconds only up to here. Connector 3 accepts the rest of that second too, but UniFFI must
/// still return the exact maximum for every input above this bound.
pub(crate) const LEGACY_MAX_EXACT_MILLIS: i64 = 253_402_207_200_000;

/// Lift host milliseconds without failing, preserving the legacy UniFFI clamping boundaries.
pub fn timestamp_from_millis(millis: i64) -> Timestamp {
    if millis > LEGACY_MAX_EXACT_MILLIS {
        return Timestamp::MAX;
    }
    Timestamp::from_millisecond(millis).unwrap_or(if millis < 0 {
        Timestamp::MIN
    } else {
        Timestamp::MAX
    })
}

/// `TimeZone(identifier:)`, or an `InvalidConfig` error naming the identifier.
pub fn zone_from_identifier(identifier: &str) -> Result<Zone, FfiError> {
    Zone::named(identifier).ok_or_else(|| FfiError::InvalidConfig {
        reason: format!("unknown time zone identifier \"{identifier}\""),
    })
}

uniffi::custom_type!(Timestamp, i64, {
    remote,
    lower: |timestamp| timestamp_to_millis(timestamp),
    try_lift: |millis| Ok(timestamp_from_millis(millis)),
});

uniffi::custom_type!(Zone, String, {
    remote,
    lower: |zone| zone.identifier().to_string(),
    try_lift: |identifier| Ok(zone_from_identifier(&identifier)?),
});

uniffi::custom_type!(UrlString, String, {
    remote,
    lower: |url| url.as_str().to_string(),
    // Never refused: a failed lift of an argument of an exported function that cannot fail is a panic, and a Swift host's `try!` turns
    // that into a crash (an event URL that macOS accepts but `UrlString::parse` refuses took the Mac app down on its first
    // calendar read). Text that is not a link is held as given; every accessor answers nothing for it, so it is never a
    // host, a conference or a join link.
    try_lift: |text| Ok(UrlString::lenient(&text)),
});

uniffi::custom_type!(Uuid, String, {
    remote,
    // Swift's `uuidString` is upper case, and so is every identifier the engine stores.
    lower: |uuid| uuid.hyphenated().to_string().to_uppercase(),
    try_lift: |text| Uuid::parse_str(&text).map_err(|_| FfiError::InvalidConfig {
        reason: format!("not a UUID: {text}"),
    }.into()),
});
