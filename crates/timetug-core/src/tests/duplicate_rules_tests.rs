//! Port of `TimeTugCoreTests/DuplicateRulesTests.swift`.

use calendar_core::model::{Attendee, UidScope};

use super::dedup_support::{attendee, ev, url};
use crate::dedup::rules::{DuplicateRules, MergeReason, PairDecision, SeparateReason};
use crate::model::event::TimeTugCalendarEvent;

fn decide(a: &TimeTugCalendarEvent, b: &TimeTugCalendarEvent) -> PairDecision {
    DuplicateRules::decide(a, b)
}

const MERGE_EXACT: PairDecision = PairDecision::Merge(MergeReason::ExactMatch);

#[test]
fn exact_match_merges_even_on_one_calendar() {
    assert_eq!(
        decide(
            &ev("1").title("Sync").build(),
            &ev("2").title("sync").cal("other").build()
        ),
        MERGE_EXACT
    );
    assert_eq!(
        decide(
            &ev("1").title("Sync").build(),
            &ev("2").title("Sync").build()
        ),
        MERGE_EXACT
    );
}

#[test]
fn same_calendar_different_titles_stay_separate() {
    assert_eq!(
        decide(
            &ev("1").title("Doctor").build(),
            &ev("2").title("Dance").build()
        ),
        PairDecision::Separate(SeparateReason::SameCalendar)
    );
}

#[test]
fn all_day_events_only_merge_on_exact_match() {
    let a = ev("1").title("Birthday").all_day().build();
    let b = ev("2")
        .title("Kristin birthday")
        .cal("other")
        .all_day()
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Separate(SeparateReason::AllDay)
    );
}

#[test]
fn time_gate_boundaries() {
    let a = ev("1").title("A").minutes(60).build(); // 10:00-11:00
    let b = |start: &str, minutes: i64| {
        ev("2")
            .title("B")
            .start(start)
            .minutes(minutes)
            .cal("o")
            .build()
    };
    assert_eq!(
        decide(&a, &b("2026-09-18T10:30:00Z", 60)),
        PairDecision::Ambiguous
    );
    assert_eq!(
        decide(&a, &b("2026-09-18T10:31:00Z", 60)),
        PairDecision::Separate(SeparateReason::OutsideTimeGate)
    );
    // The end differs by 60 minutes: inside; by 61: outside.
    assert_eq!(
        decide(
            &ev("1").title("A").minutes(30).build(),
            &ev("2").title("B").minutes(90).cal("o").build()
        ),
        PairDecision::Ambiguous
    );
    assert_eq!(
        decide(
            &ev("1").title("A").minutes(30).build(),
            &ev("2").title("B").minutes(91).cal("o").build()
        ),
        PairDecision::Separate(SeparateReason::OutsideTimeGate)
    );
}

#[test]
fn shared_conference_merges_despite_different_titles_and_queries() {
    let a = ev("1")
        .title("Weekly")
        .location("https://acme.zoom.us/j/555?pwd=abc")
        .build();
    let b = ev("2")
        .title("Team sync")
        .cal("o")
        .notes("Join https://acme.zoom.us/j/555/")
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Merge(MergeReason::ConferenceLink)
    );
}

#[test]
fn shared_external_uid_merges() {
    let a = ev("1").title("A").uid("uid-1").build();
    let b = ev("2").title("B").cal("o").uid("uid-1").build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Merge(MergeReason::ExternalUid)
    );
}

#[test]
fn shared_attendee_email_merges_case_insensitively() {
    let a = ev("1")
        .title("A")
        .attendees(vec![attendee("Kristin@x.com")])
        .build();
    let b = ev("2")
        .title("B")
        .cal("o")
        .attendees(vec![attendee("kristin@X.com"), attendee("z@x.com")])
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Merge(MergeReason::SharedAttendee)
    );
}

#[test]
fn shared_attendee_does_not_override_a_conflicting_location() {
    let a = ev("1")
        .title("A")
        .location("Room 101 East")
        .attendees(vec![attendee("k@x.com")])
        .build();
    let b = ev("2")
        .title("B")
        .cal("o")
        .location("Dentist Office")
        .attendees(vec![attendee("k@x.com")])
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Separate(SeparateReason::ConflictingLocation)
    );
}

#[test]
fn shared_attendee_does_not_override_different_conference_links() {
    let a = ev("1")
        .title("A")
        .conf("https://acme.zoom.us/j/1")
        .attendees(vec![attendee("k@x.com")])
        .build();
    let b = ev("2")
        .title("B")
        .cal("o")
        .conf("https://acme.zoom.us/j/2")
        .attendees(vec![attendee("k@x.com")])
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Separate(SeparateReason::ConflictingConference)
    );
}

fn organizer(email: &str) -> Attendee {
    Attendee::new(
        None,
        Some(email),
        calendar_core::model::AttendeeRole::Required,
        calendar_core::model::ResponseStatus::NeedsAction,
        false,
        true,
    )
}

#[test]
fn shared_organizer_alone_merges_when_nothing_conflicts() {
    let mut a = ev("1").title("A").build();
    a.event.organizer = Some(organizer("Boss@x.com"));
    let mut b = ev("2").title("B").cal("o").build();
    b.event.organizer = Some(organizer("boss@x.com"));
    assert_eq!(
        decide(&a, &b),
        PairDecision::Merge(MergeReason::SharedAttendee)
    );
}

#[test]
fn shared_attendee_with_same_location_reports_shared_attendee() {
    // Shared attendee is checked before same location, so it supplies the reason.
    let a = ev("1")
        .title("A")
        .location("Room 101 East")
        .attendees(vec![attendee("k@x.com")])
        .build();
    let b = ev("2")
        .title("B")
        .cal("o")
        .location("Room 101 East")
        .attendees(vec![attendee("k@x.com")])
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Merge(MergeReason::SharedAttendee)
    );
}

#[test]
fn same_location_does_not_override_different_conference_links() {
    let a = ev("1")
        .title("A")
        .location("Room 101 East")
        .conf("https://acme.zoom.us/j/1")
        .build();
    let b = ev("2")
        .title("B")
        .cal("o")
        .location("Room 101 East")
        .conf("https://acme.zoom.us/j/2")
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Separate(SeparateReason::ConflictingConference)
    );
}

#[test]
fn same_location_requires_matching_titles_including_containment() {
    let a = ev("1").title("Doctor").location("1234 Main St").build();
    let b = ev("2")
        .title("Intermountain Health")
        .cal("o")
        .location("Intermountain Health, 1234 Main St")
        .build();
    assert_eq!(decide(&a, &b), PairDecision::Manual);
    let same_title = ev("3")
        .title("Doctor")
        .cal("o")
        .location("Intermountain Health, 1234 Main St")
        .minutes(45)
        .build();
    assert_eq!(
        decide(&a, &same_title),
        PairDecision::Merge(MergeReason::SameLocation)
    );
}

#[test]
fn timed_exact_match_respects_location_conflict_unless_a_strong_identity_matches() {
    let first = || ev("1").title("Practice").location("North Park").minutes(60);
    let second = || {
        ev("2")
            .title("Practice")
            .cal("other")
            .location("South Field")
            .minutes(60)
    };
    assert_eq!(
        decide(&first().build(), &second().build()),
        PairDecision::Separate(SeparateReason::ConflictingLocation)
    );
    let uid_a = first().uid("shared-197").scope(UidScope::Global).build();
    let uid_b = second().uid("shared-197").scope(UidScope::Global).build();
    assert_eq!(decide(&uid_a, &uid_b), MERGE_EXACT);
    let conf_a = first().conf("https://acme.zoom.us/j/555").build();
    let conf_b = second().conf("https://acme.zoom.us/j/555").build();
    assert_eq!(decide(&conf_a, &conf_b), MERGE_EXACT);

    // Same-calendar and all-day exact matches keep their existing priority.
    let same_a = first().build();
    let same_b = ev("2")
        .title("Practice")
        .location("South Field")
        .minutes(60)
        .build();
    assert_eq!(decide(&same_a, &same_b), MERGE_EXACT);
    let all_day_a = ev("3")
        .title("Holiday")
        .all_day()
        .location("North Park")
        .build();
    let all_day_b = ev("4")
        .title("Holiday")
        .cal("other")
        .all_day()
        .location("South Field")
        .build();
    assert_eq!(decide(&all_day_a, &all_day_b), MERGE_EXACT);
}

#[test]
fn exact_match_at_shared_venue_lets_strong_identities_and_shared_attendee_override() {
    let venue = "Dentist Office";
    let base = || {
        ev("1")
            .title("Weekly sync")
            .location(venue)
            .attendees(vec![attendee("a@x.com")])
    };
    let other = || {
        ev("2")
            .title("Weekly sync")
            .cal("o")
            .location("Building 2, Dentist Office, floor 3")
            .attendees(vec![attendee("b@x.com")])
    };
    assert_eq!(
        decide(&base().build(), &other().build()),
        PairDecision::Separate(SeparateReason::ConflictingAttendees)
    );

    let uid_a = base().uid("shared-197").scope(UidScope::Global).build();
    let uid_b = other().uid("shared-197").scope(UidScope::Global).build();
    assert_eq!(decide(&uid_a, &uid_b), MERGE_EXACT);

    let conference_a = base().conf("https://acme.zoom.us/j/555").build();
    let conference_b = other().conf("https://acme.zoom.us/j/555").build();
    assert_eq!(decide(&conference_a, &conference_b), MERGE_EXACT);

    let shared_a = base().attendees(vec![attendee("k@x.com")]).build();
    let shared_b = other().attendees(vec![attendee("k@x.com")]).build();
    assert_eq!(decide(&shared_a, &shared_b), MERGE_EXACT);
    let shared_extra_a = base()
        .attendees(vec![attendee("k@x.com"), attendee("a@x.com")])
        .build();
    let shared_extra_b = other()
        .attendees(vec![attendee("k@x.com"), attendee("b@x.com")])
        .build();
    assert_eq!(decide(&shared_extra_a, &shared_extra_b), MERGE_EXACT);

    let scoped_uid_a = base().uid("shared-197").scope(UidScope::Global).build();
    let scoped_uid_b = other()
        .uid("shared-197")
        .scope(UidScope::Provider)
        .service("eventkit")
        .provider("microsoft")
        .build();
    assert_eq!(
        decide(&scoped_uid_a, &scoped_uid_b),
        PairDecision::Separate(SeparateReason::ConflictingAttendees)
    );

    let blank_a = ev("3").title("").location(venue).build();
    let blank_b = ev("4").title("").cal("o").location(venue).build();
    assert_eq!(decide(&blank_a, &blank_b), PairDecision::Manual);
    let blank_uid_a = ev("5")
        .title("")
        .location(venue)
        .uid("shared-197")
        .scope(UidScope::Global)
        .build();
    let blank_uid_b = ev("6")
        .title("")
        .cal("o")
        .location(venue)
        .uid("shared-197")
        .scope(UidScope::Global)
        .build();
    assert_eq!(decide(&blank_uid_a, &blank_uid_b), MERGE_EXACT);
    let blank_conf_a = ev("7")
        .title("")
        .location(venue)
        .conf("https://acme.zoom.us/j/555")
        .build();
    let blank_conf_b = ev("8")
        .title("")
        .cal("o")
        .location(venue)
        .conf("https://acme.zoom.us/j/555")
        .build();
    assert_eq!(decide(&blank_conf_a, &blank_conf_b), MERGE_EXACT);
    let blank_shared_a = ev("9")
        .title("")
        .location(venue)
        .attendees(vec![attendee("k@x.com")])
        .build();
    let blank_shared_b = ev("10")
        .title("")
        .cal("o")
        .location(venue)
        .attendees(vec![attendee("k@x.com")])
        .build();
    assert_eq!(decide(&blank_shared_a, &blank_shared_b), MERGE_EXACT);
    let blank_disjoint_a = ev("11")
        .title("")
        .location(venue)
        .attendees(vec![attendee("a@x.com")])
        .build();
    let blank_disjoint_b = ev("12")
        .title("")
        .cal("o")
        .location(venue)
        .attendees(vec![attendee("b@x.com")])
        .build();
    assert_eq!(
        decide(&blank_disjoint_a, &blank_disjoint_b),
        PairDecision::Separate(SeparateReason::ConflictingAttendees)
    );
    let mut organizer_a = ev("13")
        .title("")
        .location(venue)
        .attendees(vec![attendee("a@x.com")])
        .build();
    organizer_a.event.organizer = Some(organizer("k@x.com"));
    let mut organizer_b = ev("14")
        .title("")
        .cal("o")
        .location(venue)
        .attendees(vec![attendee("b@x.com")])
        .build();
    organizer_b.event.organizer = Some(organizer("k@x.com"));
    assert_eq!(decide(&organizer_a, &organizer_b), MERGE_EXACT);
}

#[test]
fn exact_match_separates_on_conflicting_conference_links() {
    let venue = "Dentist Office";
    let link = |id: &str| format!("https://acme.zoom.us/j/{id}");
    let a = ev("1")
        .title("Weekly sync")
        .location(venue)
        .conf(&link("555"))
        .build();
    let b = ev("2")
        .title("Weekly sync")
        .cal("o")
        .location(venue)
        .conf(&link("556"))
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Separate(SeparateReason::ConflictingConference)
    );

    let shared_a = ev("3")
        .title("Weekly sync")
        .location(venue)
        .conf(&link("555"))
        .attendees(vec![attendee("k@x.com")])
        .build();
    let shared_b = ev("4")
        .title("Weekly sync")
        .cal("o")
        .location(venue)
        .conf(&link("556"))
        .attendees(vec![attendee("k@x.com")])
        .build();
    assert_eq!(
        decide(&shared_a, &shared_b),
        PairDecision::Separate(SeparateReason::ConflictingConference)
    );

    let bare_a = ev("5").title("Weekly sync").conf(&link("555")).build();
    let bare_b = ev("6")
        .title("Weekly sync")
        .cal("o")
        .conf(&link("556"))
        .build();
    assert_eq!(
        decide(&bare_a, &bare_b),
        PairDecision::Separate(SeparateReason::ConflictingConference)
    );
    let same_b = ev("7")
        .title("Weekly sync")
        .cal("o")
        .conf(&link("555"))
        .build();
    assert_eq!(decide(&bare_a, &same_b), MERGE_EXACT);
}

#[test]
fn shared_venue_merges_only_with_matching_nonempty_titles_and_no_disjoint_contacts() {
    let venue = "Riverside Hall";
    let ballet = ev("1").title("Ballet").location(venue).minutes(60).build();
    let tap = ev("2")
        .title("Tap")
        .cal("o")
        .location(venue)
        .minutes(60)
        .build();
    assert_eq!(decide(&ballet, &tap), PairDecision::Manual);

    let same_title = ev("3")
        .title("BALLET!")
        .cal("o")
        .location(venue)
        .minutes(60)
        .build();
    assert_eq!(
        decide(&ballet, &same_title),
        PairDecision::Merge(MergeReason::SameLocation)
    );
    let contained = ev("4")
        .title("Ballet")
        .cal("o")
        .location("Building 2, Riverside Hall, floor 3")
        .minutes(45)
        .build();
    assert_eq!(
        decide(&ballet, &contained),
        PairDecision::Merge(MergeReason::SameLocation)
    );
    let copy = ev("5")
        .title("Ballet (copy)")
        .cal("o")
        .location(venue)
        .minutes(60)
        .build();
    assert_eq!(decide(&ballet, &copy), PairDecision::Manual);

    let blank_a = ev("6").title("").location(venue).minutes(60).build();
    let blank_b = ev("7")
        .title("")
        .cal("o")
        .location(venue)
        .minutes(45)
        .build();
    assert_eq!(decide(&blank_a, &blank_b), PairDecision::Manual);

    let with_guest = ev("8")
        .title("Ballet")
        .cal("a")
        .location(venue)
        .attendees(vec![attendee("a@x.com")])
        .minutes(60)
        .build();
    let other_guest = ev("9")
        .title("Ballet")
        .cal("b")
        .location(venue)
        .attendees(vec![attendee("b@x.com")])
        .minutes(45)
        .build();
    assert_eq!(
        decide(&with_guest, &other_guest),
        PairDecision::Separate(SeparateReason::ConflictingAttendees)
    );
    let mut with_organizer = ev("10")
        .title("Ballet")
        .cal("b")
        .location(venue)
        .minutes(45)
        .build();
    with_organizer.event.organizer = Some(organizer("b@x.com"));
    assert_eq!(
        decide(&with_guest, &with_organizer),
        PairDecision::Separate(SeparateReason::ConflictingAttendees)
    );
    let without_guest = ev("11")
        .title("Ballet")
        .cal("c")
        .location(venue)
        .minutes(45)
        .build();
    assert_eq!(
        decide(&with_guest, &without_guest),
        PairDecision::Merge(MergeReason::SameLocation)
    );

    // Exact content at a shared venue still respects disjoint contacts and the title rule.
    let exact_disjoint_a = ev("12")
        .title("Weekly sync")
        .cal("a")
        .location("Dentist Office")
        .attendees(vec![attendee("a@x.com")])
        .build();
    let exact_disjoint_b = ev("13")
        .title("Weekly sync")
        .cal("b")
        .location("Building 2, Dentist Office, floor 3")
        .attendees(vec![attendee("b@x.com")])
        .build();
    assert_eq!(
        decide(&exact_disjoint_a, &exact_disjoint_b),
        PairDecision::Separate(SeparateReason::ConflictingAttendees)
    );
    let exact_blank_a = ev("14").title("").location(venue).build();
    let exact_blank_b = ev("15").title("").cal("o").location(venue).build();
    assert_eq!(decide(&exact_blank_a, &exact_blank_b), PairDecision::Manual);
    let exact_shared_a = ev("16")
        .title("Weekly sync")
        .cal("a")
        .location("Dentist Office")
        .attendees(vec![attendee("k@x.com")])
        .build();
    let exact_shared_b = ev("17")
        .title("Weekly sync")
        .cal("b")
        .location("Building 2, Dentist Office, floor 3")
        .attendees(vec![attendee("k@x.com")])
        .build();
    assert_eq!(decide(&exact_shared_a, &exact_shared_b), MERGE_EXACT);
}

#[test]
fn shared_venue_strong_identifiers_precede_manual() {
    let venue = "Maple Studio";
    let uid_a = ev("1")
        .title("Ballet")
        .location(venue)
        .uid("shared-197")
        .scope(UidScope::Global)
        .build();
    let uid_b = ev("2")
        .title("Tap")
        .cal("o")
        .location(venue)
        .uid("shared-197")
        .scope(UidScope::Global)
        .build();
    assert_eq!(
        decide(&uid_a, &uid_b),
        PairDecision::Merge(MergeReason::ExternalUid)
    );
    let conference_a = ev("3")
        .title("Ballet")
        .location(venue)
        .conf("https://acme.zoom.us/j/555")
        .build();
    let conference_b = ev("4")
        .title("Tap")
        .cal("o")
        .location(venue)
        .conf("https://acme.zoom.us/j/555")
        .build();
    assert_eq!(
        decide(&conference_a, &conference_b),
        PairDecision::Merge(MergeReason::ConferenceLink)
    );
}

#[test]
fn shared_venue_does_not_accept_copy_markers_or_expanded_addresses() {
    let standup = ev("1").title("Standup").location("Main St").build();
    let copy = ev("2")
        .title("Standup (copy)")
        .cal("o")
        .location("Main St")
        .build();
    assert_eq!(decide(&standup, &copy), PairDecision::Manual);
    let repairs = ev("3").title("Repairs").location("93 Market Road").build();
    let hearth = ev("4")
        .title("Hearth Works")
        .cal("o")
        .location("Hearth Works, 93 Market Road")
        .build();
    assert_eq!(decide(&repairs, &hearth), PairDecision::Manual);
}

#[test]
fn venue_address_and_clinic_conflicts_keep_the_location_veto_in_both_orders() {
    let pairs = [
        // Venue name and street address, with and without a corroborating mention.
        (
            ev("1")
                .title("Checkup")
                .location("Azure Clinic")
                .minutes(60)
                .build(),
            ev("2")
                .title("Annual visit")
                .cal("o")
                .location("17 Oak Lane")
                .notes("At Azure Clinic")
                .minutes(60)
                .build(),
        ),
        (
            ev("1")
                .title("Eye exam")
                .location("Elm Optics")
                .minutes(60)
                .build(),
            ev("2")
                .title("Vision visit")
                .cal("o")
                .location("42 Pine Way")
                .minutes(60)
                .build(),
        ),
        // Conflicting rooms, clinics and an unrelated note mention.
        (
            ev("1").title("Piano").location("Room 101").build(),
            ev("2")
                .title("Guitar")
                .cal("o")
                .location("Room 202")
                .build(),
        ),
        (
            ev("1").title("Consult").location("Azure Clinic").build(),
            ev("2")
                .title("Exam")
                .cal("o")
                .location("Elm Optics")
                .notes("After Azure Clinic")
                .build(),
        ),
        (
            ev("1").title("Checkup").location("Azure Clinic").build(),
            ev("2")
                .title("Checkup")
                .cal("o")
                .location("Summit Imaging")
                .build(),
        ),
    ];
    for (a, b) in pairs {
        for (x, y) in [(&a, &b), (&b, &a)] {
            assert_eq!(
                decide(x, y),
                PairDecision::Separate(SeparateReason::ConflictingLocation),
                "{} / {}",
                a.title(),
                b.title()
            );
        }
    }
}

#[test]
fn shared_venue_conflicts_keep_their_vetoes_in_both_orders() {
    let venue = "Maple Studio";
    let ballet = ev("1").title("Ballet").location(venue).minutes(60).build();
    let tap = ev("2")
        .title("Tap")
        .cal("o")
        .location(venue)
        .minutes(60)
        .build();
    let with_guest = ev("3")
        .title("Ballet")
        .location(venue)
        .attendees(vec![attendee("a@x.com")])
        .minutes(60)
        .build();
    let other_guest = ev("4")
        .title("Ballet")
        .cal("o")
        .location(venue)
        .attendees(vec![attendee("b@x.com")])
        .minutes(60)
        .build();
    let zoom_a = ev("5")
        .title("Ballet")
        .location(venue)
        .conf("https://acme.zoom.us/j/1")
        .minutes(60)
        .build();
    let zoom_b = ev("6")
        .title("Ballet")
        .cal("o")
        .location(venue)
        .conf("https://acme.zoom.us/j/2")
        .minutes(60)
        .build();
    for (a, b, expected) in [
        (&ballet, &tap, PairDecision::Manual),
        (
            &with_guest,
            &other_guest,
            PairDecision::Separate(SeparateReason::ConflictingAttendees),
        ),
        (
            &zoom_a,
            &zoom_b,
            PairDecision::Separate(SeparateReason::ConflictingConference),
        ),
    ] {
        assert_eq!(decide(a, b), expected);
        assert_eq!(decide(b, a), expected);
    }
}

#[test]
fn short_venue_codes_remain_conflicting_locations() {
    let a = ev("1")
        .title("Boarding")
        .location("PDX")
        .minutes(60)
        .build();
    let b = ev("2")
        .title("Boarding")
        .cal("o")
        .location("Terminal C, PDX")
        .minutes(45)
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Separate(SeparateReason::ConflictingLocation)
    );
}

#[test]
fn vetoes_fire_only_when_both_sides_have_the_field() {
    let loc1 = ev("1").title("A").location("Room 101 East").build();
    let loc2 = ev("2")
        .title("B")
        .cal("o")
        .location("Dentist Office")
        .build();
    assert_eq!(
        decide(&loc1, &loc2),
        PairDecision::Separate(SeparateReason::ConflictingLocation)
    );

    let z1 = ev("1").title("A").conf("https://acme.zoom.us/j/1").build();
    let z2 = ev("2")
        .title("B")
        .cal("o")
        .conf("https://acme.zoom.us/j/2")
        .build();
    assert_eq!(
        decide(&z1, &z2),
        PairDecision::Separate(SeparateReason::ConflictingConference)
    );

    let p1 = ev("1")
        .title("A")
        .attendees(vec![attendee("a@x.com")])
        .build();
    let p2 = ev("2")
        .title("B")
        .cal("o")
        .attendees(vec![attendee("b@x.com")])
        .build();
    assert_eq!(
        decide(&p1, &p2),
        PairDecision::Separate(SeparateReason::ConflictingAttendees)
    );

    // Absent on one side is not a veto.
    assert_eq!(
        decide(&loc1, &ev("2").title("B").cal("o").build()),
        PairDecision::Ambiguous
    );
    assert_eq!(
        decide(
            &ev("1").title("Scott: Doctor").build(),
            &ev("2").title("Intermountain Health").cal("o").build()
        ),
        PairDecision::Ambiguous
    );
}

#[test]
fn detail_score_and_summary() {
    assert_eq!(
        DuplicateRules::detail_summary(&ev("e1").others(0).build()),
        "bare"
    );
    let rich = ev("e1")
        .others(2)
        .location("1 Main St")
        .notes("Bring card")
        .build();
    assert_eq!(
        DuplicateRules::detail_summary(&rich),
        "location+attendees+notes"
    );
    assert_eq!(DuplicateRules::detail_score(&rich), 3);
}

#[test]
fn participants_are_the_event_itself_when_never_merged() {
    let event = ev("1").title("Doctor").build();
    let titles: Vec<String> = event.participants().into_iter().map(|m| m.title).collect();
    assert_eq!(titles, ["Doctor"]);
    assert_eq!(event.participants()[0].calendar_key, "fake/cal");
}

#[test]
fn webex_links_are_identified_by_their_meeting_id_in_the_query() {
    let a = ev("1")
        .title("Weekly")
        .cal("a")
        .conf("https://acme.webex.com/acme/j.php?MTID=m111")
        .build();
    let same_meeting = ev("2")
        .title("Team sync")
        .cal("b")
        .conf("https://acme.webex.com/acme/j.php?MTID=M111&x=1")
        .build();
    let other = ev("3")
        .title("Team sync")
        .cal("b")
        .conf("https://acme.webex.com/acme/j.php?MTID=m222")
        .build();
    assert_eq!(
        decide(&a, &same_meeting),
        PairDecision::Merge(MergeReason::ConferenceLink)
    );
    assert_ne!(
        decide(&a, &other),
        PairDecision::Merge(MergeReason::ConferenceLink)
    );
}

#[test]
fn a_plain_website_in_the_url_field_is_not_a_conference_identity() {
    let page = "https://example.com/event/42";
    let a = ev("1").title("Weekly").cal("a").url(page).build();
    let b = ev("2").title("Team sync").cal("b").url(page).build();
    assert!(DuplicateRules::conference_identities(&a).is_empty());
    assert_ne!(
        decide(&a, &b),
        PairDecision::Merge(MergeReason::ConferenceLink)
    );
}

#[test]
fn unlisted_providers_still_veto_when_the_source_supplies_the_link() {
    let mail = || vec![attendee("k@x.com")];
    let a = ev("1")
        .title("A")
        .conf("https://chime.aws/111")
        .attendees(mail())
        .build();
    let b = ev("2")
        .title("B")
        .cal("o")
        .conf("https://chime.aws/222")
        .attendees(mail())
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Separate(SeparateReason::ConflictingConference)
    );
    let c = ev("3")
        .title("C")
        .cal("o")
        .conf("https://chime.aws/111")
        .attendees(mail())
        .build();
    assert_eq!(
        decide(&a, &c),
        PairDecision::Merge(MergeReason::ConferenceLink)
    );
}

#[test]
fn a_detected_generic_url_is_not_a_conference_identity() {
    let a = ev("1").title("A").url("https://example.com/x").build();
    assert!(DuplicateRules::conference_identities(&a).is_empty());
}

#[test]
fn same_title_inside_the_time_gate_merges_even_when_the_ends_differ() {
    let a = ev("1")
        .title("Dance Party")
        .start("2026-09-18T19:15:00Z")
        .minutes(45)
        .cal("shared")
        .build();
    let b = ev("2")
        .title("Dance Party")
        .start("2026-09-18T19:15:00Z")
        .minutes(60)
        .cal("blackout")
        .build();
    assert_eq!(decide(&a, &b), PairDecision::Merge(MergeReason::SameTitle));
    let later = ev("3")
        .title("dance  party!")
        .start("2026-09-18T19:30:00Z")
        .minutes(45)
        .cal("blackout")
        .build();
    // Punctuation, case and spacing do not matter; a 15 min start gap is inside the gate.
    assert_eq!(
        decide(&a, &later),
        PairDecision::Merge(MergeReason::SameTitle)
    );
}

#[test]
fn same_title_still_needs_the_time_gate_and_a_different_calendar() {
    let a = ev("1").title("Dance Party").minutes(60).build();
    assert_eq!(
        decide(
            &a,
            &ev("2")
                .title("Dance Party")
                .start("2026-09-18T10:31:00Z")
                .minutes(60)
                .cal("o")
                .build()
        ),
        PairDecision::Separate(SeparateReason::OutsideTimeGate)
    );
    assert_eq!(
        decide(&a, &ev("3").title("Dance Party").minutes(90).build()),
        PairDecision::Separate(SeparateReason::SameCalendar)
    );
}

#[test]
fn same_title_does_not_override_a_conflicting_place_or_people() {
    let a = ev("1")
        .title("Standup")
        .location("Room A")
        .attendees(vec![attendee("x@acme.com")])
        .build();
    let other_room = ev("2")
        .title("Standup")
        .minutes(45)
        .cal("o")
        .location("Room B")
        .build();
    assert_eq!(
        decide(&a, &other_room),
        PairDecision::Separate(SeparateReason::ConflictingLocation)
    );
    let other_people = ev("3")
        .title("Standup")
        .minutes(45)
        .cal("o")
        .attendees(vec![attendee("y@acme.com")])
        .build();
    assert_eq!(
        decide(&a, &other_people),
        PairDecision::Separate(SeparateReason::ConflictingAttendees)
    );
}

// UID scope (Issue 9).

#[test]
fn uid_match_key_depends_on_the_scope() {
    assert_eq!(
        ev("1")
            .uid("u")
            .scope(UidScope::Global)
            .build()
            .uid_match_key(),
        Some("u".to_string())
    );
    assert_eq!(
        ev("1")
            .uid("u")
            .scope(UidScope::Provider)
            .service("eventkit")
            .provider("microsoft")
            .build()
            .uid_match_key(),
        Some("eventkit|microsoft|u".to_string())
    );
    assert_eq!(
        ev("1").uid("u").service("eventkit").build().uid_match_key(),
        Some("eventkit|?|u".to_string())
    );
    assert_eq!(
        ev("1").uid("u").build().uid_match_key(),
        Some("?|?|u".to_string())
    );
    assert_eq!(ev("1").build().uid_match_key(), None);
}

#[test]
fn exchange_copies_inside_one_store_still_merge_on_their_id() {
    let exchange = |id: &str, title: &str, cal: &str| {
        ev(id)
            .title(title)
            .cal(cal)
            .uid("exch-1")
            .scope(UidScope::Provider)
            .service("eventkit")
            .provider("microsoft")
            .build()
    };
    assert_eq!(
        decide(&exchange("1", "A", "cal"), &exchange("2", "B", "o")),
        PairDecision::Merge(MergeReason::ExternalUid)
    );
}

#[test]
fn an_exchange_id_never_matches_another_services_uid() {
    let exchange = ev("1")
        .title("A")
        .uid("same")
        .scope(UidScope::Provider)
        .service("eventkit")
        .provider("microsoft")
        .build();
    let google = ev("2")
        .title("B")
        .cal("o")
        .uid("same")
        .scope(UidScope::Global)
        .service("google")
        .provider("google")
        .build();
    assert_ne!(
        decide(&exchange, &google),
        PairDecision::Merge(MergeReason::ExternalUid)
    );
}

#[test]
fn global_uids_match_across_services() {
    let a = ev("1")
        .title("A")
        .uid("same")
        .scope(UidScope::Global)
        .service("eventkit")
        .provider("icloud")
        .build();
    let b = ev("2")
        .title("B")
        .cal("o")
        .uid("same")
        .scope(UidScope::Global)
        .service("google")
        .provider("google")
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Merge(MergeReason::ExternalUid)
    );
}

#[test]
fn copies_whose_attendee_is_an_email_on_each_side_merge_on_the_shared_attendee() {
    // One copy's attendee came from a mailto address, the other's was resolved from Contacts: both are just emails.
    let a = ev("1")
        .title("Review")
        .attendees(vec![attendee("bo@x.test")])
        .build();
    let b = ev("2")
        .title("Design review")
        .cal("o")
        .attendees(vec![attendee("Bo@X.test")])
        .build();
    assert_eq!(
        decide(&a, &b),
        PairDecision::Merge(MergeReason::SharedAttendee)
    );
}

// The URL helper is exercised through `ev(..).url(..)`; keep the import used for clarity of the Swift `URL(string:)`.
#[test]
fn url_helper_keeps_original_text() {
    assert_eq!(
        url("https://acme.zoom.us/j/1").as_str(),
        "https://acme.zoom.us/j/1"
    );
}
