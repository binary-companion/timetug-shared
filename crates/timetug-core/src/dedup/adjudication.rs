use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use calendar_core::Timestamp;
use calendar_core::time::seconds_between;
use serde::{Deserialize, Serialize};

use crate::dedup::lesson_book::{Lesson, LessonBook, LessonDecision};
use crate::model::calendar_info::CalendarInfo;
use crate::model::event::TimeTugCalendarEvent;
use crate::text::{grapheme_count, graphemes, prefix_graphemes};

/// Identifies an inference engine: the id it is cached and recorded under, its name and where it runs.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineInfo {
    /// Stable id of the engine; verdict cache keys include it.
    pub id: String,
    /// Product name, e.g. "Apple Intelligence"; the front end words the badge around it.
    pub display_name: String,
    /// True when the engine runs on the user's device (and so may see calendar content).
    pub is_on_device: bool,
}

impl EngineInfo {
    /// Creates the description from its parts.
    pub fn new(
        id: impl Into<String>,
        display_name: impl Into<String>,
        is_on_device: bool,
    ) -> EngineInfo {
        EngineInfo {
            id: id.into(),
            display_name: display_name.into(),
            is_on_device,
        }
    }
}

/// Whether a duplicate adjudicator can judge pairs right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdjudicatorAvailability {
    /// The engine can judge pairs now.
    Available(EngineInfo),
    /// The engine cannot run now.
    Unavailable {
        /// Why not, as the platform words it.
        reason: String,
    },
}

/// The fields of one event a model may see. No emails; notes are truncated.
#[derive(Clone, Debug, PartialEq)]
pub struct AdjudicationEvent {
    /// Event title, truncated to [`AdjudicationEvent::MAX_TITLE_LENGTH`] characters.
    pub title: String,
    /// Start of the event.
    pub start: Timestamp,
    /// End of the event.
    pub end: Timestamp,
    /// Location, truncated to [`AdjudicationEvent::MAX_LOCATION_LENGTH`] characters.
    pub location: Option<String>,
    /// Notes, truncated to [`AdjudicationEvent::MAX_NOTES_LENGTH`] characters.
    pub notes: Option<String>,
    /// Names of attendees other than the owner, at most [`AdjudicationEvent::MAX_ATTENDEE_NAMES`]; entries that look
    /// like email addresses are dropped.
    pub attendee_names: Vec<String>,
    /// Title of the event's calendar, truncated to [`AdjudicationEvent::MAX_CALENDAR_LENGTH`] characters.
    pub calendar_title: Option<String>,
}

impl AdjudicationEvent {
    /// Longest title, in characters (grapheme clusters).
    pub const MAX_TITLE_LENGTH: usize = 256;
    /// Longest location, in characters.
    pub const MAX_LOCATION_LENGTH: usize = 512;
    /// Longest calendar title, in characters.
    pub const MAX_CALENDAR_LENGTH: usize = 128;
    /// The most attendee names kept.
    pub const MAX_ATTENDEE_NAMES: usize = 10;
    /// Longest attendee name, in characters.
    pub const MAX_ATTENDEE_NAME_LENGTH: usize = 80;
    /// Longest notes text, in characters.
    pub const MAX_NOTES_LENGTH: usize = 500;

    /// Builds the model's view of `event`: truncated text, attendee names without emails, and the title of `calendar`.
    pub fn new(event: &TimeTugCalendarEvent, calendar: Option<&CalendarInfo>) -> AdjudicationEvent {
        // Some calendar sources put the address in the name field, so drop anything email-shaped.
        let names: Vec<String> = event
            .attendees()
            .into_iter()
            .filter_map(|a| a.name.as_deref())
            .filter(|name| !name.is_empty() && !name.contains('@'))
            .take(Self::MAX_ATTENDEE_NAMES)
            .map(|name| prefix_graphemes(name, Self::MAX_ATTENDEE_NAME_LENGTH))
            .collect();
        AdjudicationEvent {
            title: prefix_graphemes(event.title(), Self::MAX_TITLE_LENGTH),
            start: event.start(),
            end: event.end(),
            location: event
                .location()
                .map(|v| prefix_graphemes(v, Self::MAX_LOCATION_LENGTH)),
            notes: event
                .notes()
                .map(|v| prefix_graphemes(v, Self::MAX_NOTES_LENGTH)),
            attendee_names: names,
            calendar_title: calendar
                .map(|info| prefix_graphemes(&info.title, Self::MAX_CALENDAR_LENGTH)),
        }
    }

    /// A copy with every text field and the attendee names cut to their limits again (for values built by hand).
    pub fn bounded(&self) -> AdjudicationEvent {
        let mut value = self.clone();
        value.title = prefix_graphemes(&self.title, Self::MAX_TITLE_LENGTH);
        value.location = self
            .location
            .as_deref()
            .map(|v| prefix_graphemes(v, Self::MAX_LOCATION_LENGTH));
        value.notes = self
            .notes
            .as_deref()
            .map(|v| prefix_graphemes(v, Self::MAX_NOTES_LENGTH));
        value.calendar_title = self
            .calendar_title
            .as_deref()
            .map(|v| prefix_graphemes(v, Self::MAX_CALENDAR_LENGTH));
        value.attendee_names = self
            .attendee_names
            .iter()
            .filter(|name| !name.is_empty() && !name.contains('@'))
            .take(Self::MAX_ATTENDEE_NAMES)
            .map(|name| prefix_graphemes(name, Self::MAX_ATTENDEE_NAME_LENGTH))
            .collect();
        value
    }

    pub(crate) fn prompt_bounded(&self) -> AdjudicationEvent {
        let mut value = self.bounded();
        value.title = PromptText::bounded(&value.title, 350);
        value.location = value.location.map(|v| PromptText::bounded(&v, 400));
        value.notes = value.notes.map(|v| PromptText::bounded(&v, 400));
        value.calendar_title = value.calendar_title.map(|v| PromptText::bounded(&v, 160));
        value.attendee_names = value
            .attendee_names
            .iter()
            .map(|name| PromptText::bounded(name, 50))
            .collect();
        value
    }

    /// What `JSONEncoder` with `.sortedKeys` and `.millisecondsSince1970` writes for the event: keys in order, absent
    /// optionals omitted, dates as milliseconds since 1970 (not the reference-date numbers of the state files).
    pub(crate) fn canonical_json(&self) -> String {
        let mut out = String::from("{\"attendeeNames\":[");
        out.push_str(
            &self
                .attendee_names
                .iter()
                .map(|name| json_string(name))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push(']');
        if let Some(title) = &self.calendar_title {
            out.push_str(&format!(",\"calendarTitle\":{}", json_string(title)));
        }
        out.push_str(&format!(",\"end\":{}", json_millis(self.end)));
        if let Some(location) = &self.location {
            out.push_str(&format!(",\"location\":{}", json_string(location)));
        }
        if let Some(notes) = &self.notes {
            out.push_str(&format!(",\"notes\":{}", json_string(notes)));
        }
        out.push_str(&format!(",\"start\":{}", json_millis(self.start)));
        out.push_str(&format!(",\"title\":{}}}", json_string(&self.title)));
        out
    }
}

/// A JSON string as Swift's `JSONEncoder` writes it: `"`, `\` and `/` escaped, the C0 controls as `\b \t \n \f \r` or
/// `\u00xx`, everything else (including non-ASCII) as it is.
fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '/' => out.push_str("\\/"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `.millisecondsSince1970` as Foundation computes it: `Date` stores a `Double` of seconds since 2001, and the encoder
/// writes `timeIntervalSince1970 * 1000` as the shortest `Double` text, an integer when it is one. The arithmetic is
/// done in `f64` in the same order (exact `i128` nanoseconds divided as a whole lose digits beyond 2^53 and would turn
/// `...502` ms into `...502.0002`).
pub(crate) fn json_millis(t: Timestamp) -> String {
    let seconds = t.as_second() as f64 + f64::from(t.subsec_nanosecond()) / 1e9;
    let reference = seconds - 978_307_200.0;
    let millis = (reference + 978_307_200.0) * 1000.0;
    if millis.fract() == 0.0 && millis.abs() < 9.0e15 {
        format!("{}", millis as i64)
    } else {
        format!("{millis}")
    }
}

/// Shared escaping and length policy for canonical model input and its rendered prompt.
pub struct PromptText;

impl PromptText {
    /// `value` as a quoted JSON string with `<` and `>` escaped, so it cannot pass for markup in a prompt.
    pub fn quoted(value: &str) -> String {
        json_string(value)
            .replace('<', "\\u003C")
            .replace('>', "\\u003E")
    }

    /// `value` cut with a trailing ellipsis so that its quoted form is at most `quoted_limit` characters.
    pub fn bounded(value: &str, quoted_limit: usize) -> String {
        if grapheme_count(&Self::quoted(value)) <= quoted_limit {
            return value.to_string();
        }
        let mut prefix = String::new();
        for character in graphemes(value) {
            let next = format!("{prefix}{character}");
            if grapheme_count(&Self::quoted(&next)) > quoted_limit - 3 {
                break;
            }
            prefix = next;
        }
        prefix + "…"
    }
}

/// One pair of ambiguous events put to a model.
#[derive(Clone, Debug, PartialEq)]
pub struct AdjudicationRequest {
    /// Fingerprint of both events' relevant content (not their calendars); the cache key.
    pub id: String,
    /// The more detailed event (ties: the earlier one); the other is `second`.
    pub first: AdjudicationEvent,
    /// The other event.
    pub second: AdjudicationEvent,
    /// The user's corrections most relevant to this pair.
    pub lessons: Vec<Lesson>,
    /// Rule-computed facts about the pair, free of display strings. Offsets are `second` minus `first`.
    pub start_offset_minutes: i64,
    /// End of `second` minus end of `first`, in minutes.
    pub end_offset_minutes: i64,
    /// Minutes the two events overlap.
    pub overlap_minutes: i64,
    /// `DuplicateRules::detail_summary` of each event, e.g. "bare" or "location+notes".
    pub first_details: String,
    /// `DuplicateRules::detail_summary` of `second`.
    pub second_details: String,
    /// False for every ambiguous pair by construction; carried so the prompt can say so.
    pub has_conflicting_details: bool,
}

impl AdjudicationRequest {
    /// Swift's `init(id:first:second:lessons:)` with the offsets, overlap and flag at their defaults (0, 0, 0, "bare",
    /// "bare", false); assign the public fields for the rest.
    pub fn new(
        id: impl Into<String>,
        first: AdjudicationEvent,
        second: AdjudicationEvent,
        lessons: Vec<Lesson>,
    ) -> AdjudicationRequest {
        AdjudicationRequest {
            id: id.into(),
            first,
            second,
            lessons,
            start_offset_minutes: 0,
            end_offset_minutes: 0,
            overlap_minutes: 0,
            first_details: "bare".to_string(),
            second_details: "bare".to_string(),
            has_conflicting_details: false,
        }
    }

    /// The bounded input derived from this request.
    pub fn input(&self) -> JudgmentInput {
        JudgmentInput::new(self)
    }
}

/// The exact bounded data supplied to the model and used to identify a verdict. The policy version covers
/// instruction and formatting changes; no volatile lesson timestamp enters the cache key.
#[derive(Clone, Debug, PartialEq)]
pub struct JudgmentInput {
    /// The more detailed event, as the model sees it.
    pub first: AdjudicationEvent,
    /// The other event.
    pub second: AdjudicationEvent,
    /// The corrections included, at most [`LessonBook::PROMPT_LIMIT`].
    pub lessons: Vec<Correction>,
    /// Start of `second` minus start of `first`, in minutes.
    pub start_offset_minutes: i64,
    /// End of `second` minus end of `first`, in minutes.
    pub end_offset_minutes: i64,
    /// Minutes the two events overlap.
    pub overlap_minutes: i64,
    /// Details summary of `first`.
    pub first_details: String,
    /// Details summary of `second`.
    pub second_details: String,
    /// True when the pair has conflicting details.
    pub has_conflicting_details: bool,
}

/// One earlier user decision, reduced to what is put in a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Correction {
    /// Normalized title of the first event.
    pub title_a: String,
    /// Normalized title of the second event.
    pub title_b: String,
    /// Details summary of the first event.
    pub signals_a: String,
    /// Details summary of the second event.
    pub signals_b: String,
    /// What the user decided.
    pub decision: LessonDecision,
}

impl Correction {
    fn canonical_json(&self) -> String {
        format!(
            "{{\"decision\":{},\"signalsA\":{},\"signalsB\":{},\"titleA\":{},\"titleB\":{}}}",
            json_string(match self.decision {
                LessonDecision::Same => "same",
                LessonDecision::Different => "different",
            }),
            json_string(&self.signals_a),
            json_string(&self.signals_b),
            json_string(&self.title_a),
            json_string(&self.title_b)
        )
    }
}

impl JudgmentInput {
    /// The version of the instructions and formatting; it is part of every cache key.
    pub const POLICY_VERSION: i64 = 2;
    /// Longest lesson text taken, in characters.
    pub const MAX_LESSON_LENGTH: usize = 256;

    /// Builds the input from `request`, bounding every text for the prompt and taking at most [`LessonBook::PROMPT_LIMIT`]
    /// lessons.
    pub fn new(request: &AdjudicationRequest) -> JudgmentInput {
        let bounded = |text: &str, limit: usize| {
            PromptText::bounded(&prefix_graphemes(text, Self::MAX_LESSON_LENGTH), limit)
        };
        JudgmentInput {
            first: request.first.prompt_bounded(),
            second: request.second.prompt_bounded(),
            lessons: request
                .lessons
                .iter()
                .take(LessonBook::PROMPT_LIMIT)
                .map(|lesson| Correction {
                    title_a: bounded(&lesson.title_a, 50),
                    title_b: bounded(&lesson.title_b, 50),
                    signals_a: bounded(&lesson.signals_a, 30),
                    signals_b: bounded(&lesson.signals_b, 30),
                    decision: lesson.decision,
                })
                .collect(),
            start_offset_minutes: request.start_offset_minutes,
            end_offset_minutes: request.end_offset_minutes,
            overlap_minutes: request.overlap_minutes,
            first_details: request.first_details.clone(),
            second_details: request.second_details.clone(),
            has_conflicting_details: request.has_conflicting_details,
        }
    }

    /// `cacheKey(engineID:)` with the current policy version.
    pub fn cache_key(&self, engine_id: &str) -> String {
        self.cache_key_with_policy(engine_id, Self::POLICY_VERSION)
    }

    /// The cache key for `engine_id` under the given `policy_version`. Independent of the order of the two events and of
    /// the lessons, and of calendars.
    pub fn cache_key_with_policy(&self, engine_id: &str, policy_version: i64) -> String {
        let side = |event: &AdjudicationEvent, details: &str| {
            format!(
                "{{\"details\":{},\"event\":{}}}",
                json_string(details),
                event.canonical_json()
            )
        };
        let mut sides = [
            side(&self.first, &self.first_details),
            side(&self.second, &self.second_details),
        ];
        sides.sort();
        let mut corrections: Vec<String> = self
            .lessons
            .iter()
            .map(Correction::canonical_json)
            .collect();
        corrections.sort();
        let mut parts = vec![policy_version.to_string(), engine_id.to_string()];
        parts.extend(sides);
        parts.extend(corrections);
        parts.extend([
            self.start_offset_minutes.abs().to_string(),
            self.end_offset_minutes.abs().to_string(),
            self.overlap_minutes.to_string(),
            self.has_conflicting_details.to_string(),
        ]);
        let joined: String = parts
            .iter()
            .map(|part| format!("{}:{}", part.len(), part))
            .collect();
        format!("j{policy_version}-{}", Fingerprint::fnv1a(&joined))
    }
}

/// A model's answer for a pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerdictAnswer {
    /// The events are the same meeting.
    Same,
    /// The events are different meetings.
    Different,
    /// The model cannot tell.
    Unsure,
}

/// A model's answer for one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdjudicationVerdict {
    /// Id of the request this answers.
    pub request_id: String,
    /// The answer.
    pub answer: VerdictAnswer,
}

impl AdjudicationVerdict {
    /// Creates a verdict for the request `request_id`.
    pub fn new(request_id: impl Into<String>, answer: VerdictAnswer) -> AdjudicationVerdict {
        AdjudicationVerdict {
            request_id: request_id.into(),
            answer,
        }
    }
}

/// A platform's on-device model. Implementations live outside Core.
#[async_trait]
pub trait DuplicateAdjudicator: Send + Sync {
    /// Whether the engine can judge pairs now.
    fn availability(&self) -> AdjudicatorAvailability;
    /// Verdicts for the requests it could judge; omit a request on failure so it is retried later.
    async fn judge(&self, requests: &[AdjudicationRequest]) -> Vec<AdjudicationVerdict>;
    /// Like [`judge`](Self::judge), for a caller that keyed `requests` with `keyed`, the engine it read from
    /// [`availability`](Self::availability). An implementation whose availability is read live can use it to judge
    /// only as that very engine, and return nothing if it is no longer the one. The default ignores `keyed`.
    async fn judge_as(
        &self,
        keyed: &EngineInfo,
        requests: &[AdjudicationRequest],
    ) -> Vec<AdjudicationVerdict> {
        let _ = keyed;
        self.judge(requests).await
    }
    /// A counter an implementation moves whenever its live availability changes in a way that could invalidate a
    /// pass in flight, even one that changes back. The store reads it with `availability` when a pass starts and
    /// again, under the same lock, before it records the verdicts; a different value discards them. The default
    /// never changes.
    fn lifecycle_epoch(&self) -> u64 {
        0
    }
    /// Whether `engine` may be sent evidence. The default allows only an on-device engine; an implementation that
    /// holds the user's consent for a remote one says so here.
    fn permits(&self, engine: &EngineInfo) -> bool {
        engine.is_on_device
    }
}

/// One cached verdict (Swift's `VerdictCache.Entry`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerdictEntry {
    /// The answer.
    pub answer: VerdictAnswer,
    /// The engine that gave it.
    pub engine: EngineInfo,
    /// When the verdict was stored.
    #[serde(with = "calendar_core::json::swift_reference_date")]
    pub decided_at: Timestamp,
    /// End of the event pair, as given to [`VerdictCache::store`].
    #[serde(with = "calendar_core::json::swift_reference_date")]
    pub end: Timestamp,
}

/// Model verdicts, kept so each pair is judged once. Entries expire by age (`RETENTION`) and the
/// cap, never by event end: the fetch window includes events that already ended today, and dropping
/// their verdicts would make the pair pending (and judged) again on every pass.
///
/// Persisted (family A): dates are reference-date numbers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictCache {
    entries: BTreeMap<String, VerdictEntry>,
}

impl VerdictCache {
    /// Seconds a verdict is kept (7 days).
    pub const RETENTION: f64 = 7.0 * 24.0 * 60.0 * 60.0;
    /// The most verdicts kept. Beyond it entries are dropped by a per-class quota, see `prune`.
    pub const MAX_ENTRIES: usize = 1000;
    /// Slots protected for legacy entries when the cache overflows; the other `MAX_ENTRIES - LEGACY_PROTECTED_MAX`
    /// (250) are reserved for typed verdicts. Legacy is the larger share because a legacy host judges everything
    /// through it, while typed keys come only from the one typed decision; the typed floor is big enough for the
    /// pairs one fetch window holds (at most 20 are judged per pass), and any value keeps the re-judge loop finite.
    pub const LEGACY_PROTECTED_MAX: usize = 750;

    /// All cached verdicts by request id.
    pub fn entries(&self) -> &BTreeMap<String, VerdictEntry> {
        &self.entries
    }

    /// `entry(for:)`.
    pub fn entry_for(&self, request_id: &str) -> Option<&VerdictEntry> {
        self.entries.get(request_id)
    }

    /// Stores `verdict` as given by `engine` at `now`, with `end` the end of the events concerned.
    pub fn store(
        &mut self,
        verdict: &AdjudicationVerdict,
        engine: &EngineInfo,
        end: Timestamp,
        now: Timestamp,
    ) {
        self.entries.insert(
            verdict.request_id.clone(),
            VerdictEntry {
                answer: verdict.answer,
                engine: engine.clone(),
                decided_at: now,
                end,
            },
        );
    }

    /// Drops every typed verdict whose engine id names `provider_id` (any model, revision or instance tag; the
    /// revision and tag a runtime provider folds in come after `\u{1f}`, which no identifier contains). Legacy
    /// entries and other providers are untouched. Returns whether anything was dropped.
    pub fn forget_typed_provider(&mut self, provider_id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, entry| {
            typed_engine_provider(&entry.engine.id)
                .is_none_or(|provider| provider.split('\u{1f}').next() != Some(provider_id))
        });
        self.entries.len() != before
    }

    /// Drops entries made under another policy version.
    pub fn discard_incompatible(&mut self) {
        let prefix = format!("j{}-", JudgmentInput::POLICY_VERSION);
        self.entries.retain(|key, _| key.starts_with(&prefix));
    }

    /// Merges recovered earlier verdicts into the live cache: live entries win, IDs accepted while the cache was
    /// unreadable are never revived from `earlier`, incompatible entries are dropped, and the combined cache is
    /// pruned at `now` before any resolution uses it.
    pub(crate) fn merge_recovered(
        &mut self,
        mut earlier: VerdictCache,
        changed_ids: &BTreeSet<String>,
        now: Timestamp,
    ) {
        earlier.discard_incompatible();
        earlier
            .entries
            .retain(|key, _| !changed_ids.contains(key) && !self.entries.contains_key(key));
        for (key, entry) in earlier.entries {
            self.entries.entry(key).or_insert(entry);
        }
        self.discard_incompatible();
        self.prune(now);
    }

    /// Drops entries older than `RETENTION` first, then, above `MAX_ENTRIES`, the oldest entries of whichever class
    /// is over its protected share (`LEGACY_PROTECTED_MAX` for legacy, the rest for typed). True if anything was dropped.
    pub fn prune(&mut self, now: Timestamp) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|_, entry| seconds_between(entry.decided_at, now) <= Self::RETENTION);
        if self.entries.len() > Self::MAX_ENTRIES {
            self.evict_overflow();
        }
        self.entries.len() != before
    }

    /// Brings the cache down to `MAX_ENTRIES`, one victim at a time, by a per-class quota: legacy entries are
    /// protected up to `LEGACY_PROTECTED_MAX`, typed entries up to `MAX_ENTRIES - LEGACY_PROTECTED_MAX`. Only a
    /// class over its protected share can lose an entry (both can be over at once), and the victim is the oldest of
    /// those classes' oldest entries, ties broken by key. So neither class can push the other below its share, and
    /// once typed holds its share a new typed verdict is never the one evicted. Within a class (and for an
    /// all-legacy or all-typed cache) the order is the old one: oldest, then key. Needs no stored state.
    fn evict_overflow(&mut self) {
        let mut legacy: Vec<(Timestamp, String)> = Vec::new();
        let mut typed: Vec<(Timestamp, String)> = Vec::new();
        for (key, entry) in &self.entries {
            let class = if is_typed_engine_id(&entry.engine.id) {
                &mut typed
            } else {
                &mut legacy
            };
            class.push((entry.decided_at, key.clone()));
        }
        legacy.sort();
        typed.sort();
        let typed_share = Self::MAX_ENTRIES - Self::LEGACY_PROTECTED_MAX;
        let (mut next_legacy, mut next_typed) = (0, 0);
        while self.entries.len() > Self::MAX_ENTRIES {
            let legacy_over = legacy.len() - next_legacy > Self::LEGACY_PROTECTED_MAX;
            let typed_over = typed.len() - next_typed > typed_share;
            // Total > MAX_ENTRIES = share_legacy + share_typed, so at least one class is over its share.
            let take_legacy = match (legacy_over, typed_over) {
                (true, false) => true,
                (false, true) => false,
                _ => legacy[next_legacy] <= typed[next_typed],
            };
            let key = if take_legacy {
                next_legacy += 1;
                &legacy[next_legacy - 1].1
            } else {
                next_typed += 1;
                &typed[next_typed - 1].1
            };
            self.entries.remove(key);
        }
    }
}

/// True for the engine id a typed adjudicator builds: `typed:` then, each as `<byte length>:<text>` or a tagged
/// token, the decision, `r<revision>`, `f<16 hex digits>`, the provider and the model, with nothing after. A legacy
/// host may name its engine anything, including something starting `typed:`, so only the whole shape counts.
/// Public only so the engine crate, which builds these ids, can test that its format stays recognised; not an API.
#[doc(hidden)]
pub fn is_typed_engine_id(id: &str) -> bool {
    typed_engine_provider(id).is_some()
}

/// The provider part of a typed engine id (the text between the fingerprint and the model), or `None` when `id` does
/// not have the whole typed shape. A runtime provider may fold a revision and an instance tag into it after a control
/// character; the caller decides what that means. Public only for the engine crate; not an API.
#[doc(hidden)]
pub fn typed_engine_provider(id: &str) -> Option<&str> {
    fn prefixed(rest: &str) -> Option<(&str, &str)> {
        let (length, rest) = rest.split_once(':')?;
        if length.is_empty()
            || !length.bytes().all(|b| b.is_ascii_digit())
            || (length.len() > 1 && length.starts_with('0'))
        {
            return None;
        }
        let length: usize = length.parse().ok()?;
        Some((rest.get(..length)?, rest.get(length..)?))
    }
    fn tagged(rest: &str, tag: char, digits: impl Fn(&str) -> bool) -> Option<&str> {
        let rest = rest.strip_prefix(tag)?;
        let (token, rest) = rest.split_once(':')?;
        digits(token).then_some(rest)
    }
    let rest = id.strip_prefix("typed:")?;
    let rest = prefixed(rest)?.1.strip_prefix(':')?;
    let rest = tagged(rest, 'r', |t| {
        !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
    })?;
    let rest = tagged(rest, 'f', |t| {
        t.len() == 16 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })?;
    let (provider, rest) = prefixed(rest)?;
    let rest = rest.strip_prefix(':')?;
    (prefixed(rest)?.1.is_empty()).then_some(provider)
}

pub(crate) struct Fingerprint;

impl Fingerprint {
    /// 64-bit FNV-1a as hex. Deterministic across launches and platforms (unlike `Hasher`).
    pub(crate) fn fnv1a(text: &str) -> String {
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in text.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("{hash:x}")
    }
}
