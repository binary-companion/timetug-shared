//! Port of `TimeTugCoreTests/AdjudicationTests.swift`.

use calendar_core::time::add_seconds;

use super::dedup_support::{attendee, ev, named_attendee};
use super::support::date;
use crate::dedup::adjudication::{
    AdjudicationEvent, AdjudicationRequest, AdjudicationVerdict, EngineInfo, Fingerprint,
    VerdictAnswer, VerdictCache,
};
use crate::dedup::lesson_book::{LessonBook, LessonDecision};
use crate::model::calendar_info::CalendarInfo;
use crate::model::merge_types::MergedMember;
use crate::text::grapheme_count;

fn t0() -> calendar_core::Timestamp {
    date("2026-09-18T09:00:00Z")
}

fn engine() -> EngineInfo {
    EngineInfo::new("fake-ai", "Fake AI", true)
}

fn verdict(id: &str, answer: VerdictAnswer) -> AdjudicationVerdict {
    AdjudicationVerdict::new(id, answer)
}

#[test]
fn adjudication_event_truncates_notes_and_drops_emails_by_construction() {
    let event = ev("1")
        .title("Doctor")
        .notes(&"x".repeat(900))
        .attendees(vec![
            named_attendee(Some("Kristin"), Some("k@x.com")),
            named_attendee(None, Some("n@x.com")),
        ])
        .build();
    let mut info = CalendarInfo::new("fake", "cal", "Personal");
    info.account_name = Some("iCloud".to_string());
    let projected = AdjudicationEvent::new(&event, Some(&info));
    assert_eq!(
        projected.notes.as_deref().map(grapheme_count),
        Some(AdjudicationEvent::MAX_NOTES_LENGTH)
    );
    assert_eq!(projected.attendee_names, ["Kristin"]);
    assert_eq!(projected.calendar_title.as_deref(), Some("Personal"));
}

#[test]
fn adjudication_event_drops_attendee_names_that_are_email_addresses() {
    let event = ev("1")
        .title("Doctor")
        .attendees(vec![
            named_attendee(Some("kristin@example.com"), Some("kristin@example.com")),
            named_attendee(Some("Scott <scott@example.com>"), None),
            named_attendee(Some(""), Some("e@x.com")),
            named_attendee(Some("Kristin"), Some("k@x.com")),
        ])
        .build();
    assert_eq!(
        AdjudicationEvent::new(&event, None).attendee_names,
        ["Kristin"]
    );
}

#[test]
fn verdict_cache_keeps_entries_by_age_not_by_event_end() {
    let mut cache = VerdictCache::default();
    cache.store(
        &verdict("a", VerdictAnswer::Same),
        &engine(),
        add_seconds(t0(), 3600.0),
        t0(),
    );
    cache.store(
        &verdict("b", VerdictAnswer::Unsure),
        &engine(),
        add_seconds(t0(), 60.0),
        t0(),
    );
    assert_eq!(
        cache.entry_for("a").map(|e| e.answer),
        Some(VerdictAnswer::Same)
    );
    assert_eq!(
        cache.entry_for("a").map(|e| e.engine.clone()),
        Some(engine())
    );
    let dropped_fresh = cache.prune(add_seconds(t0(), 120.0)); // "b" ended but is still fresh
    assert!(!dropped_fresh);
    assert!(cache.entry_for("b").is_some());
    let dropped_at_limit = cache.prune(add_seconds(t0(), VerdictCache::RETENTION));
    assert!(!dropped_at_limit);
    let dropped_old = cache.prune(add_seconds(t0(), VerdictCache::RETENTION + 1.0));
    assert!(dropped_old);
    assert!(cache.entry_for("a").is_none());
    assert!(cache.entry_for("b").is_none());
}

#[test]
fn verdict_cache_is_capped_oldest_first() {
    let mut cache = VerdictCache::default();
    for i in 0..(VerdictCache::MAX_ENTRIES + 3) {
        cache.store(
            &verdict(&format!("r{i}"), VerdictAnswer::Same),
            &engine(),
            add_seconds(t0(), 86_400.0),
            add_seconds(t0(), i as f64),
        );
    }
    cache.prune(t0());
    assert_eq!(cache.entries().len(), VerdictCache::MAX_ENTRIES);
    assert!(cache.entry_for("r0").is_none());
}

#[test]
fn verdict_cache_codable_round_trip() {
    let mut cache = VerdictCache::default();
    cache.store(
        &verdict("a", VerdictAnswer::Different),
        &engine(),
        add_seconds(t0(), 60.0),
        t0(),
    );
    let decoded: VerdictCache =
        serde_json::from_str(&serde_json::to_string(&cache).unwrap()).unwrap();
    assert_eq!(decoded, cache);
}

#[test]
fn fingerprint_is_stable_and_sensitive() {
    assert_eq!(Fingerprint::fnv1a("abc"), Fingerprint::fnv1a("abc"));
    assert_ne!(Fingerprint::fnv1a("abc"), Fingerprint::fnv1a("abd"));
}

#[test]
fn fingerprint_matches_known_fnv1a_vectors() {
    assert_eq!(Fingerprint::fnv1a(""), "cbf29ce484222325");
    assert_eq!(Fingerprint::fnv1a("a"), "af63dc4c8601ec8c");
}

#[test]
fn canonical_input_bounds_unicode_without_splitting_characters() {
    let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
    let event = ev("1")
        .title(&family.repeat(300))
        .location(&family.repeat(600))
        .notes(&family.repeat(600))
        .attendees(
            (0..20)
                .map(|_| named_attendee(Some(&family.repeat(90)), None))
                .collect(),
        )
        .build();
    let info = CalendarInfo::new("fake", "cal", family.repeat(200));
    let projected = AdjudicationEvent::new(&event, Some(&info));
    assert_eq!(grapheme_count(&projected.title), 256);
    assert_eq!(projected.location.as_deref().map(grapheme_count), Some(512));
    assert_eq!(projected.notes.as_deref().map(grapheme_count), Some(500));
    assert_eq!(
        projected.calendar_title.as_deref().map(grapheme_count),
        Some(128)
    );
    assert_eq!(projected.attendee_names.len(), 10);
    assert!(
        projected
            .attendee_names
            .iter()
            .all(|name| grapheme_count(name) == 80 && !name.contains('\u{FFFD}'))
    );
}

#[test]
fn canonical_cache_identity_includes_presented_data_and_policy() {
    let a = AdjudicationEvent::new(&ev("1").title("Doctor").build(), None);
    let mut b = AdjudicationEvent::new(&ev("2").title("Clinic").build(), None);
    let request =
        |b: &AdjudicationEvent| AdjudicationRequest::new("", a.clone(), b.clone(), vec![]);
    let base = request(&b);
    let key = base.input().cache_key_with_policy("apple", 2);
    assert_eq!(base.input().cache_key_with_policy("apple", 2), key);
    assert_ne!(base.input().cache_key_with_policy("other", 2), key);
    assert_ne!(base.input().cache_key_with_policy("apple", 3), key);
    b.calendar_title = Some("Kristin".to_string());
    assert_ne!(request(&b).input().cache_key_with_policy("apple", 2), key);
    b.calendar_title = None;
    b.attendee_names = vec!["Kristin".to_string()];
    assert_ne!(request(&b).input().cache_key_with_policy("apple", 2), key);
}

#[test]
fn cache_key_ignores_text_beyond_rendered_prompt_budget() {
    let mut a = AdjudicationEvent::new(&ev("1").title(&"\\\n".repeat(256)).build(), None);
    let b = AdjudicationEvent::new(&ev("2").title("Clinic").build(), None);
    let first = AdjudicationRequest::new("", a.clone(), b.clone(), vec![])
        .input()
        .cache_key("apple");
    a.title.pop();
    a.title.push('Z');
    let second = AdjudicationRequest::new("", a, b, vec![])
        .input()
        .cache_key("apple");
    assert_eq!(first, second);
}

#[test]
fn equivalent_swapped_pair_and_lesson_usage_keep_cache_identity() {
    let first_event = ev("1").title("Doctor").build();
    let second_event = ev("2").title("Clinic").build();
    let a = AdjudicationEvent::new(&first_event, None);
    let b = AdjudicationEvent::new(&second_event, None);
    let mut book = LessonBook::default();
    book.record(
        &MergedMember::from_event(&first_event),
        &MergedMember::from_event(&second_event),
        LessonDecision::Same,
        t0(),
    );
    let mut forward = AdjudicationRequest::new("", a.clone(), b.clone(), book.lessons().to_vec());
    forward.start_offset_minutes = 10;
    forward.end_offset_minutes = -5;
    forward.first_details = "location".to_string();
    forward.second_details = "bare".to_string();
    let mut touched = book.lessons().to_vec();
    touched[0].last_used = add_seconds(t0(), 100.0);
    let reverse_with = |lessons: Vec<_>| {
        let mut request = AdjudicationRequest::new("", b.clone(), a.clone(), lessons);
        request.start_offset_minutes = -10;
        request.end_offset_minutes = 5;
        request.first_details = "bare".to_string();
        request.second_details = "location".to_string();
        request
    };
    assert_eq!(
        forward.input().cache_key("apple"),
        reverse_with(touched.clone()).input().cache_key("apple")
    );
    touched[0].decision = LessonDecision::Different;
    assert_ne!(
        forward.input().cache_key("apple"),
        reverse_with(touched).input().cache_key("apple")
    );
}

#[test]
fn attendees_without_names_are_not_listed() {
    // `attendee(..)` builds `Attendee(email:)`; adjudication projections never expose the address.
    let event = ev("1").attendees(vec![attendee("k@x.com")]).build();
    assert!(
        AdjudicationEvent::new(&event, None)
            .attendee_names
            .is_empty()
    );
}

const TYPED_ENGINE_ID: &str = "typed:27:timetug.same_appointment.v1:r1:fe6c6f978dfd960cd:1:p:1:m";

#[test]
fn typed_pressure_preserves_existing_legacy_entries() {
    let mut c = VerdictCache::default();
    c.store(
        &verdict("legacy", VerdictAnswer::Different),
        &engine(),
        t0(),
        t0(),
    );
    let typed = EngineInfo::new(TYPED_ENGINE_ID, "m", true);
    for n in 0..VerdictCache::MAX_ENTRIES {
        c.store(
            &verdict(&format!("t{n}"), VerdictAnswer::Same),
            &typed,
            t0(),
            add_seconds(t0(), 1.0),
        );
    }
    assert!(c.prune(add_seconds(t0(), 2.0)));
    assert!(c.entry_for("legacy").is_some());
    assert_eq!(c.entries().len(), VerdictCache::MAX_ENTRIES);
    assert!(c.prune(add_seconds(t0(), VerdictCache::RETENTION + 2.0)));
    assert!(c.entries().is_empty());
}

#[test]
fn typed_pressure_expiry_runs_before_the_cap_even_when_the_cap_would_pick_another_entry() {
    // The expired entry is legacy, a class the cap protects, and 1000 typed entries are live. If the cap ran first it
    // would drop the oldest typed entry (and keep the expired legacy one); expiry first leaves exactly 1000 and
    // evicts nothing live.
    let mut c = VerdictCache::default();
    c.store(
        &verdict("expired-legacy", VerdictAnswer::Same),
        &engine(),
        t0(),
        t0(),
    );
    let start = add_seconds(t0(), VerdictCache::RETENTION);
    for n in 0..VerdictCache::MAX_ENTRIES {
        c.store(
            &verdict(&format!("t{n:04}"), VerdictAnswer::Same),
            &typed_info(),
            t0(),
            add_seconds(start, n as f64),
        );
    }
    let now = add_seconds(start, VerdictCache::MAX_ENTRIES as f64);
    assert!(c.prune(now));
    assert!(c.entry_for("expired-legacy").is_none());
    assert!(
        c.entry_for("t0000").is_some(),
        "no live entry is evicted for the expired one"
    );
    assert_eq!(c.entries().len(), VerdictCache::MAX_ENTRIES);
}

#[test]
fn typed_pressure_equal_timestamps_are_dropped_by_key() {
    let mut c = VerdictCache::default();
    // 1002 typed entries, all stored at the same instant, inserted in reverse key order.
    for n in (0..(VerdictCache::MAX_ENTRIES + 2)).rev() {
        c.store(
            &verdict(&format!("t{n:04}"), VerdictAnswer::Same),
            &typed_info(),
            t0(),
            add_seconds(t0(), 1.0),
        );
    }
    assert!(c.prune(add_seconds(t0(), 2.0)));
    assert!(c.entry_for("t0000").is_none());
    assert!(c.entry_for("t0001").is_none());
    assert!(c.entry_for("t0002").is_some());
    assert_eq!(c.entries().len(), VerdictCache::MAX_ENTRIES);
}

#[test]
fn typed_pressure_equal_timestamps_across_classes_are_dropped_by_key() {
    // Legacy and typed both over their share at the same timestamp: the smaller key goes first.
    let mut c = VerdictCache::default();
    let at = add_seconds(t0(), 1.0);
    for n in 0..(VerdictCache::LEGACY_PROTECTED_MAX + 1) {
        c.store(
            &verdict(&format!("l{n:04}"), VerdictAnswer::Same),
            &engine(),
            t0(),
            at,
        );
    }
    let typed_share = VerdictCache::MAX_ENTRIES - VerdictCache::LEGACY_PROTECTED_MAX;
    for n in 0..(typed_share + 1) {
        c.store(
            &verdict(&format!("t{n:04}"), VerdictAnswer::Same),
            &typed_info(),
            t0(),
            at,
        );
    }
    assert!(c.prune(add_seconds(t0(), 2.0)));
    // Total 1002: both over by one, the two smallest-key heads ("l0000" < "t0000") are dropped.
    assert!(c.entry_for("l0000").is_none());
    assert!(c.entry_for("t0000").is_none());
    assert!(c.entry_for("l0001").is_some() && c.entry_for("t0001").is_some());
    assert_eq!(c.entries().len(), VerdictCache::MAX_ENTRIES);
}

#[test]
fn a_legacy_engine_named_like_a_typed_prefix_is_still_legacy() {
    let mut c = VerdictCache::default();
    for (index, id) in [
        "typed:custom",
        "typed:27:short",
        "typed:27:timetug.same_appointment.v1:r1",
    ]
    .into_iter()
    .enumerate()
    {
        c.store(
            &verdict(&format!("legacy{index}"), VerdictAnswer::Same),
            &EngineInfo::new(id, "Custom", true),
            t0(),
            t0(),
        );
    }
    let typed = EngineInfo::new(TYPED_ENGINE_ID, "m", true);
    for n in 0..VerdictCache::MAX_ENTRIES {
        c.store(
            &verdict(&format!("t{n}"), VerdictAnswer::Same),
            &typed,
            t0(),
            add_seconds(t0(), 1.0),
        );
    }
    assert!(c.prune(add_seconds(t0(), 2.0)));
    for index in 0..3 {
        assert!(
            c.entry_for(&format!("legacy{index}")).is_some(),
            "legacy{index}"
        );
    }
    assert_eq!(c.entries().len(), VerdictCache::MAX_ENTRIES);
}

#[test]
fn all_legacy_overflow_still_drops_oldest_first_with_typed_like_ids() {
    let mut c = VerdictCache::default();
    for i in 0..(VerdictCache::MAX_ENTRIES + 3) {
        c.store(
            &verdict(&format!("r{i}"), VerdictAnswer::Same),
            &EngineInfo::new("typed:custom", "Custom", true),
            add_seconds(t0(), 86_400.0),
            add_seconds(t0(), i as f64),
        );
    }
    c.prune(t0());
    assert_eq!(c.entries().len(), VerdictCache::MAX_ENTRIES);
    assert!(c.entry_for("r0").is_none());
    assert!(c.entry_for("r3").is_some());
}

fn typed_info() -> EngineInfo {
    EngineInfo::new(TYPED_ENGINE_ID, "m", true)
}

fn count_typed(c: &VerdictCache) -> usize {
    c.entries()
        .values()
        .filter(|entry| entry.engine.id == TYPED_ENGINE_ID)
        .count()
}

#[test]
fn typed_pressure_a_full_legacy_cache_cannot_evict_a_new_typed_verdict() {
    let mut c = VerdictCache::default();
    for n in 0..VerdictCache::MAX_ENTRIES {
        c.store(
            &verdict(&format!("l{n:04}"), VerdictAnswer::Same),
            &engine(),
            t0(),
            add_seconds(t0(), n as f64),
        );
    }
    c.store(
        &verdict("typed-new", VerdictAnswer::Same),
        &typed_info(),
        t0(),
        add_seconds(t0(), 5_000.0),
    );
    assert!(c.prune(add_seconds(t0(), 5_001.0)));
    assert!(
        c.entry_for("typed-new").is_some(),
        "the new typed verdict survives"
    );
    assert!(
        c.entry_for("l0000").is_none(),
        "the oldest legacy entry goes instead"
    );
    assert!(c.entry_for("l0001").is_some());
    assert_eq!(c.entries().len(), VerdictCache::MAX_ENTRIES);
}

#[test]
fn typed_pressure_the_re_judge_loop_terminates_and_legacy_settles_at_its_cap() {
    // Each pass judges and stores one typed verdict, then prunes. Once the typed floor is filled, nothing typed is
    // evicted any more, so no pair is judged twice.
    let mut c = VerdictCache::default();
    for n in 0..VerdictCache::MAX_ENTRIES {
        c.store(
            &verdict(&format!("l{n:04}"), VerdictAnswer::Same),
            &engine(),
            t0(),
            add_seconds(t0(), n as f64),
        );
    }
    let floor = VerdictCache::MAX_ENTRIES - VerdictCache::LEGACY_PROTECTED_MAX;
    for n in 0..floor {
        let now = add_seconds(t0(), 10_000.0 + n as f64);
        c.store(
            &verdict(&format!("t{n:04}"), VerdictAnswer::Same),
            &typed_info(),
            t0(),
            now,
        );
        c.prune(now);
        assert_eq!(
            count_typed(&c),
            n + 1,
            "no typed verdict is evicted (pass {n})"
        );
    }
    assert_eq!(
        c.entries().len() - count_typed(&c),
        VerdictCache::LEGACY_PROTECTED_MAX
    );
}

#[test]
fn typed_pressure_a_typed_flood_still_cannot_evict_legacy_below_its_protection() {
    let mut c = VerdictCache::default();
    for n in 0..VerdictCache::LEGACY_PROTECTED_MAX {
        c.store(
            &verdict(&format!("l{n:04}"), VerdictAnswer::Same),
            &engine(),
            t0(),
            t0(),
        );
    }
    for n in 0..(2 * VerdictCache::MAX_ENTRIES) {
        c.store(
            &verdict(&format!("t{n:05}"), VerdictAnswer::Same),
            &typed_info(),
            t0(),
            add_seconds(t0(), 1.0 + n as f64),
        );
    }
    assert!(c.prune(add_seconds(t0(), 10_000.0)));
    assert_eq!(c.entries().len(), VerdictCache::MAX_ENTRIES);
    assert_eq!(
        c.entries().len() - count_typed(&c),
        VerdictCache::LEGACY_PROTECTED_MAX
    );
    assert!(
        c.entry_for("t00000").is_none(),
        "typed overflow drops its own oldest"
    );
}

mod typed_engine_id_parser {
    use crate::dedup::adjudication::is_typed_engine_id;

    const VALID: &str = "typed:27:timetug.same_appointment.v1:r1:fe6c6f978dfd960cd:1:p:1:m";

    #[test]
    fn the_valid_shape_is_typed() {
        assert!(is_typed_engine_id(VALID));
    }

    #[test]
    fn empty_provider_and_model_are_typed() {
        assert!(is_typed_engine_id("typed:3:abc:r1:f0123456789abcdef:0::0:"));
    }

    #[test]
    fn non_ascii_provider_and_model_are_skipped_by_byte_length() {
        // "é" is 2 bytes, "日本" is 6.
        assert!(is_typed_engine_id(
            "typed:1:d:r1:f0123456789abcdef:2:é:6:日本"
        ));
        assert!(!is_typed_engine_id(
            "typed:1:d:r1:f0123456789abcdef:1:é:6:日本"
        ));
        assert!(!is_typed_engine_id(
            "typed:1:日:r1:f0123456789abcdef:1:p:1:m"
        ));
    }

    #[test]
    fn a_length_that_splits_a_multibyte_character_is_legacy_and_does_not_panic() {
        // 1 byte into "é"; and a decision length ending inside "日".
        assert!(!is_typed_engine_id(
            "typed:1:é:r1:f0123456789abcdef:1:p:1:m"
        ));
        assert!(!is_typed_engine_id(
            "typed:2:日:r1:f0123456789abcdef:1:p:1:m"
        ));
        assert!(!is_typed_engine_id(
            "typed:1:d:r1:f0123456789abcdef:1:p:1:日"
        ));
    }

    #[test]
    fn uppercase_hex_is_legacy() {
        assert!(!is_typed_engine_id(
            "typed:1:d:r1:f0123456789ABCDEF:1:p:1:m"
        ));
        assert!(is_typed_engine_id("typed:1:d:r1:f0123456789abcdef:1:p:1:m"));
    }

    #[test]
    fn fingerprint_of_the_wrong_width_is_legacy() {
        assert!(!is_typed_engine_id("typed:1:d:r1:f0123456789abcde:1:p:1:m"));
        assert!(!is_typed_engine_id(
            "typed:1:d:r1:f0123456789abcdef0:1:p:1:m"
        ));
    }

    #[test]
    fn a_leading_zero_length_is_legacy() {
        assert!(!is_typed_engine_id(
            "typed:01:d:r1:f0123456789abcdef:1:p:1:m"
        ));
        assert!(!is_typed_engine_id(
            "typed:1:d:r1:f0123456789abcdef:01:p:1:m"
        ));
    }

    #[test]
    fn trailing_garbage_is_legacy() {
        assert!(!is_typed_engine_id(
            "typed:1:d:r1:f0123456789abcdef:1:p:1:mx"
        ));
        assert!(!is_typed_engine_id(
            "typed:1:d:r1:f0123456789abcdef:1:p:1:m:"
        ));
        assert!(!is_typed_engine_id(
            "typed:1:d:r1:f0123456789abcdef:1:p:1:m "
        ));
    }

    #[test]
    fn huge_or_overflowing_lengths_are_legacy_and_do_not_panic() {
        for length in [
            "18446744073709551615",
            "18446744073709551616",
            "99999999999999999999999999999999",
            "4294967296",
        ] {
            assert!(!is_typed_engine_id(&format!(
                "typed:{length}:d:r1:f0123456789abcdef:1:p:1:m"
            )));
            assert!(!is_typed_engine_id(&format!(
                "typed:1:d:r1:f0123456789abcdef:{length}:p:1:m"
            )));
        }
    }

    #[test]
    fn malformed_prefixes_and_tags_are_legacy() {
        for id in [
            "",
            "typed:",
            "typed",
            "typed::d:r1:f0123456789abcdef:1:p:1:m",
            "typed:-1:d:r1:f0123456789abcdef:1:p:1:m",
            "typed:+1:d:r1:f0123456789abcdef:1:p:1:m",
            "typed:1:d:r:f0123456789abcdef:1:p:1:m",
            "typed:1:d:rx:f0123456789abcdef:1:p:1:m",
            "typed:1:d:r1:g0123456789abcdef:1:p:1:m",
            "Typed:1:d:r1:f0123456789abcdef:1:p:1:m",
            "typed:1:d:r1:f0123456789abcdef",
        ] {
            assert!(!is_typed_engine_id(id), "{id:?}");
        }
    }

    #[test]
    fn a_very_large_id_is_classified_without_panicking() {
        let big = "x".repeat(200_000);
        assert!(!is_typed_engine_id(&big));
        assert!(!is_typed_engine_id(&format!("typed:{big}")));
        let provider = "p".repeat(100_000);
        let id = format!(
            "typed:1:d:r1:f0123456789abcdef:{}:{provider}:1:m",
            provider.len()
        );
        assert!(is_typed_engine_id(&id));
        assert!(!is_typed_engine_id(&format!("{id}{big}")));
        let multibyte = "日".repeat(30_000);
        let id = format!(
            "typed:1:d:r1:f0123456789abcdef:{}:{multibyte}:1:m",
            multibyte.len()
        );
        assert!(is_typed_engine_id(&id));
    }
}
