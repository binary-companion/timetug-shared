//! Replays `vectors/dedup/pair-decisions.json` (640 Swift baseline pairs plus 13 hand-written #197 pairs) and
//! `vectors/dedup/resolutions.json` (310 Swift baseline resolver runs plus five hand-written #197 runs). The
//! exported expectations stay unchanged; intentional #197 changes are pinned in `plain_197_*` revisions below. The
//! event shape is "EventSpec" of `Sources/VectorExporter/EventSpec.swift`.

use calendar_core::Timestamp;
use calendar_core::model::{
    Attendee, AttendeeRole, CalendarEvent, ConferenceInfo, ConferenceOrigin, ConferenceProvider,
    Participation, ResponseStatus, UidScope,
};
use calendar_core::time::Zone;
use calendar_core::url_string::UrlString;
use serde_json::{Map, Value, json};

use crate::dedup::adjudication::{AdjudicationVerdict, EngineInfo, VerdictAnswer, VerdictCache};
use crate::dedup::lesson_book::{LessonBook, LessonDecision};
use crate::dedup::resolver::DuplicateResolver;
use crate::dedup::rules::{DuplicateRules, PairDecision, SeparateReason};
use crate::model::calendar_info::CalendarInfo;
use crate::model::event::TimeTugCalendarEvent;
use crate::model::merge_types::{MergeProvenance, MergedMember};

const PAIR_DECISIONS: &str = include_str!("../../../../vectors/dedup/pair-decisions.json");
const RESOLUTIONS: &str = include_str!("../../../../vectors/dedup/resolutions.json");

fn ms(value: &Value) -> Timestamp {
    Timestamp::from_millisecond(value.as_i64().unwrap()).unwrap()
}

fn ms_value(t: Timestamp) -> Value {
    json!(t.as_millisecond())
}

fn text(j: &Value, key: &str) -> Option<String> {
    j.get(key).and_then(Value::as_str).map(str::to_string)
}

fn spec_attendee(j: &Value) -> Attendee {
    Attendee::new(
        text(j, "name"),
        j.get("email").and_then(Value::as_str),
        text(j, "role")
            .and_then(|r| AttendeeRole::from_raw_value(&r))
            .unwrap_or(AttendeeRole::Required),
        text(j, "response")
            .and_then(|r| ResponseStatus::from_raw_value(&r))
            .unwrap_or(ResponseStatus::NeedsAction),
        j.get("isSelf").and_then(Value::as_bool).unwrap_or(false),
        false,
    )
}

/// `EventSpec.event`.
pub(super) fn event_from_spec(j: &Value) -> TimeTugCalendarEvent {
    let zone = Zone::named(j.get("timeZone").and_then(Value::as_str).unwrap_or("UTC")).unwrap();
    let conferences: Vec<ConferenceInfo> = j
        .get("conferences")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|c| {
                    ConferenceInfo::new(
                        UrlString::parse(c["url"].as_str().unwrap()).unwrap(),
                        ConferenceProvider::from_raw_value(c["provider"].as_str().unwrap())
                            .unwrap(),
                        ConferenceOrigin::from_raw_value(
                            c.get("origin")
                                .and_then(Value::as_str)
                                .unwrap_or("structured"),
                        )
                        .unwrap(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    let mut base = CalendarEvent::new(
        j["eventID"].as_str().unwrap(),
        j["calendarID"].as_str().unwrap(),
        j["title"].as_str().unwrap(),
        ms(&j["start"]),
        ms(&j["end"]),
    );
    base.uid = text(j, "uid");
    base.uid_scope = text(j, "uidScope").and_then(|s| UidScope::from_raw_value(&s));
    base.notes = text(j, "notes");
    base.location = text(j, "location");
    base.time_zone = zone;
    base.is_all_day = j.get("isAllDay").and_then(Value::as_bool).unwrap_or(false);
    base.attendees = j
        .get("attendees")
        .and_then(Value::as_array)
        .map(|list| list.iter().map(spec_attendee).collect())
        .unwrap_or_default();
    base.organizer = j
        .get("organizer")
        .filter(|o| o.is_object())
        .map(spec_attendee);
    base.conferences = conferences;
    base.url = text(j, "url").and_then(|u| UrlString::parse(&u));
    base.participation = text(j, "myResponse")
        .and_then(|r| ResponseStatus::from_raw_value(&r))
        .map(Participation::Invited);
    let mut event = TimeTugCalendarEvent::new(base, j["sourceID"].as_str().unwrap());
    event.calendar_service = text(j, "calendarService");
    event.calendar_provider = text(j, "calendarProvider");
    if let Some(count) = j.get("otherAttendeeCount").and_then(Value::as_i64) {
        event.other_attendee_count = count;
    }
    if j.get("responseStatus").is_some() {
        event.response_status =
            text(j, "responseStatus").and_then(|s| ResponseStatus::from_raw_value(&s));
    }
    if let Some(keys) = j.get("additionalCalendarKeys").and_then(Value::as_array) {
        event.additional_calendar_keys = keys
            .iter()
            .map(|k| k.as_str().unwrap().to_string())
            .collect();
    }
    if let Some(shown) = j.get("displayStart").filter(|v| v.is_number()) {
        event.display_start = Some(ms(shown));
    }
    event.merged_members = j
        .get("mergedMembers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|m| {
                    MergedMember::new(
                        m["title"].as_str().unwrap(),
                        m["calendarKey"].as_str().unwrap(),
                        m["contentKey"].as_str().unwrap(),
                        m["details"].as_str().unwrap(),
                        ms(&m["start"]),
                        ms(&m["end"]),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    event
}

/// `EventSpec.summary`.
fn summary(e: &TimeTugCalendarEvent) -> Value {
    let provenance = match &e.merge_provenance {
        None => Value::Null,
        Some(MergeProvenance::Rule) => json!("rule"),
        Some(MergeProvenance::UserConfirmed) => json!("userConfirmed"),
        Some(MergeProvenance::Inference {
            engine_id,
            engine_name,
        }) => json!({"inference": {"engineID": engine_id, "engineName": engine_name}}),
    };
    json!({
        "id": e.id(), "sourceID": e.source_id, "eventID": e.source_event_id(), "calendarKey": e.calendar_key(),
        "title": e.title(), "start": ms_value(e.start()), "end": ms_value(e.end()), "isAllDay": e.is_all_day(),
        "contentKey": e.content_key(),
        "conferenceURLs": e.conferences.iter().map(|c| c.url.as_str()).collect::<Vec<_>>(),
        "otherAttendeeCount": e.other_attendee_count,
        "additionalCalendarKeys": e.additional_calendar_keys.iter().collect::<Vec<_>>(),
        "mergedMembers": e.merged_members.iter().map(|m| json!({
            "title": m.title, "calendarKey": m.calendar_key, "contentKey": m.content_key, "details": m.details,
            "start": ms_value(m.start), "end": ms_value(m.end),
        })).collect::<Vec<_>>(),
        "responseStatus": e.response_status.map_or(Value::Null, |r| json!(r.as_str())),
        "displayStart": e.display_start.map_or(Value::Null, ms_value),
        "location": e.location().map_or(Value::Null, |v| json!(v)),
        "notes": e.notes().map_or(Value::Null, |v| json!(v)),
        "url": e.url().map_or(Value::Null, |v| json!(v.as_str())),
        "mergeProvenance": provenance,
    })
}

fn decision_json(decision: &PairDecision) -> Value {
    match decision {
        PairDecision::Merge(reason) => json!({"kind": "merge", "reason": reason.as_str()}),
        PairDecision::Separate(reason) => json!({"kind": "separate", "reason": reason.as_str()}),
        PairDecision::Manual => json!({"kind": "manual"}),
        PairDecision::Ambiguous => json!({"kind": "ambiguous"}),
    }
}

fn report(area: &str, total: usize, failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{area}: {} of {total} cases failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Exported baseline pair decisions that #197 intentionally changes. The original JSON expectation stays untouched;
/// these revisions pin the new decision and the unchanged detail fields. Hand-written cases added for #197 exercise
/// the same rules independently.
fn plain_197_pair_revision(name: &str) -> Option<PairDecision> {
    Some(match name {
        "hand-same-location"
        | "hand-contained-location"
        | "generated-0006"
        | "generated-0033"
        | "generated-0067"
        | "generated-0125"
        | "generated-0170"
        | "generated-0280"
        | "generated-0289"
        | "generated-0319"
        | "generated-0320"
        | "generated-0482" => PairDecision::Manual,
        "generated-0111" | "generated-0152" | "generated-0459" | "generated-0538" => {
            PairDecision::Separate(SeparateReason::ConflictingAttendees)
        }
        "hand-same-title-vetoed-by-location" | "generated-0341" => {
            PairDecision::Separate(SeparateReason::ConflictingLocation)
        }
        "generated-0330" => PairDecision::Separate(SeparateReason::ConflictingConference),
        _ => return None,
    })
}

#[test]
fn pair_decisions_vector() {
    let file: Value = serde_json::from_str(PAIR_DECISIONS).unwrap();
    assert_eq!(file["area"], "dedup/pair-decisions");
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 654);
    let mut failures = Vec::new();
    let mut revised = 0;
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let a = event_from_spec(&case["input"]["a"]);
        let b = event_from_spec(&case["input"]["b"]);
        let actual = json!({
            "isCandidate": DuplicateRules::is_candidate(&a, &b),
            "isManualCandidate": DuplicateRules::is_manual_candidate(&a, &b),
            "withinTimeGate": DuplicateRules::within_time_gate(&a, &b),
            "decide": decision_json(&DuplicateRules::decide(&a, &b)),
            "detailScoreA": DuplicateRules::detail_score(&a),
            "detailScoreB": DuplicateRules::detail_score(&b),
            "detailSummaryA": DuplicateRules::detail_summary(&a),
            "detailSummaryB": DuplicateRules::detail_summary(&b),
        });
        let mut expected = case["expected"].clone();
        if let Some(decision) = plain_197_pair_revision(name) {
            expected["decide"] = decision_json(&decision);
            revised += 1;
        }
        if actual != expected {
            failures.push(format!("{name}: expected {expected}, got {actual}"));
        }
    }
    assert_eq!(revised, 19);
    report("dedup/pair-decisions", cases.len(), failures);
}

/// Runs one `resolutions.json` input and returns the same JSON shape the exporter wrote as `expected`.
pub(super) fn resolve_input(input: &Value) -> Value {
    let events: Vec<TimeTugCalendarEvent> = input["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(event_from_spec)
        .collect();
    let calendars: Vec<CalendarInfo> = input["calendars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            CalendarInfo::new(
                c["sourceID"].as_str().unwrap(),
                c["calendarID"].as_str().unwrap(),
                c["title"].as_str().unwrap(),
            )
        })
        .collect();
    let mut book = LessonBook::default();
    for lesson in input["lessons"].as_array().unwrap() {
        book.record(
            &MergedMember::from_event(&events[lesson["a"].as_u64().unwrap() as usize]),
            &MergedMember::from_event(&events[lesson["b"].as_u64().unwrap() as usize]),
            match lesson["decision"].as_str().unwrap() {
                "same" => LessonDecision::Same,
                _ => LessonDecision::Different,
            },
            ms(&lesson["now"]),
        );
    }
    let cache = input["verdicts"].as_array().map(|list| {
        let mut filled = VerdictCache::default();
        for v in list {
            let e = &v["engine"];
            filled.store(
                &AdjudicationVerdict::new(
                    v["requestID"].as_str().unwrap(),
                    match v["answer"].as_str().unwrap() {
                        "same" => VerdictAnswer::Same,
                        "different" => VerdictAnswer::Different,
                        _ => VerdictAnswer::Unsure,
                    },
                ),
                &EngineInfo::new(
                    e["id"].as_str().unwrap(),
                    e["displayName"].as_str().unwrap(),
                    e["isOnDevice"].as_bool().unwrap(),
                ),
                ms(&v["end"]),
                ms(&v["now"]),
            );
        }
        filled
    });
    let result = DuplicateResolver::resolve_with_engine(
        &events,
        &calendars,
        &book,
        cache.as_ref(),
        input["engineID"].as_str().unwrap(),
    );
    let mut candidates = Map::new();
    for (id, list) in &result.candidates {
        candidates.insert(
            id.clone(),
            json!(list.iter().map(|e| e.id()).collect::<Vec<_>>()),
        );
    }
    json!({
        "events": result.events.iter().map(summary).collect::<Vec<_>>(),
        "pending": result.pending.iter().map(|r| json!({
            "id": r.id, "firstTitle": r.first.title, "secondTitle": r.second.title,
            "startOffsetMinutes": r.start_offset_minutes, "endOffsetMinutes": r.end_offset_minutes,
            "overlapMinutes": r.overlap_minutes, "firstDetails": r.first_details, "secondDetails": r.second_details,
            "hasConflictingDetails": r.has_conflicting_details,
        })).collect::<Vec<_>>(),
        "candidates": candidates,
        "usedLessonKeys": result.used_lesson_keys.iter().collect::<Vec<_>>(),
    })
}

struct ResolutionRevision {
    cards: usize,
    candidate_pairs: usize,
    pending: usize,
}

/// Exported baseline resolver runs that #197 intentionally changes, pinned by their new card, reciprocal candidate
/// pair and pending request counts. Lesson usage must stay identical to the baseline run. All other exported runs
/// must still match the Swift baseline byte for byte in the replayed JSON shape.
fn plain_197_resolution_revision(name: &str) -> Option<ResolutionRevision> {
    let revision = |cards, candidate_pairs, pending| ResolutionRevision {
        cards,
        candidate_pairs,
        pending,
    };
    Some(match name {
        "generated-0010" => revision(4, 6, 1),
        "generated-0011" => revision(15, 20, 0),
        "generated-0018" => revision(9, 13, 0),
        "generated-0036" => revision(8, 7, 0),
        "generated-0040" => revision(23, 90, 0),
        "generated-0048" => revision(7, 8, 0),
        "generated-0049" => revision(19, 41, 3),
        "generated-0050" => revision(4, 1, 0),
        "generated-0060" => revision(5, 3, 0),
        "generated-0081" => revision(18, 49, 0),
        "generated-0091" => revision(21, 43, 0),
        "generated-0096" => revision(20, 26, 1),
        "generated-0109" => revision(21, 48, 0),
        "generated-0119" => revision(21, 41, 0),
        "generated-0146" => revision(15, 15, 0),
        "generated-0167" => revision(10, 9, 0),
        "generated-0183" => revision(11, 12, 0),
        "generated-0189" => revision(13, 42, 1),
        "generated-0192" => revision(24, 52, 1),
        "generated-0198" => revision(24, 42, 1),
        "generated-0201" => revision(8, 4, 0),
        "generated-0214" => revision(9, 12, 0),
        "generated-0249" => revision(14, 34, 0),
        "generated-0286" => revision(20, 76, 1),
        "generated-0290" => revision(6, 3, 0),
        "generated-0291" => revision(6, 5, 0),
        "generated-0299" => revision(17, 45, 0),
        _ => return None,
    })
}

fn candidate_pairs(value: &Value) -> usize {
    let entries: usize = value["candidates"]
        .as_object()
        .unwrap()
        .values()
        .map(|list| list.as_array().unwrap().len())
        .sum();
    assert_eq!(entries % 2, 0, "candidates must be reciprocal");
    entries / 2
}

#[test]
fn resolutions_vector() {
    let file: Value = serde_json::from_str(RESOLUTIONS).unwrap();
    assert_eq!(file["area"], "dedup/resolutions");
    let cases = file["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 315);
    let mut failures = Vec::new();
    let mut revised = 0;
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let actual = resolve_input(&case["input"]);
        if let Some(revision) = plain_197_resolution_revision(name) {
            assert_ne!(
                actual, case["expected"],
                "{name}: listed as revised but still matches the baseline"
            );
            assert_eq!(
                actual["events"].as_array().unwrap().len(),
                revision.cards,
                "{name}: card count"
            );
            assert_eq!(
                candidate_pairs(&actual),
                revision.candidate_pairs,
                "{name}: reciprocal candidate pairs"
            );
            assert_eq!(
                actual["pending"].as_array().unwrap().len(),
                revision.pending,
                "{name}: pending request count"
            );
            assert_eq!(
                actual["usedLessonKeys"], case["expected"]["usedLessonKeys"],
                "{name}: used lesson keys"
            );
            revised += 1;
        } else if actual != case["expected"] {
            failures.push(format!(
                "{name}: resolver output differs from the Swift baseline"
            ));
        }
    }
    assert_eq!(revised, 27);
    report("dedup/resolutions", cases.len(), failures);
}
