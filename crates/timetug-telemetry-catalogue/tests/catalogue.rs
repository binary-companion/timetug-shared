//! The list of facts is public and add-only, so it is compared with a frozen file.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use serde_json::{Value, json};
use telemetry_core::{Catalogue, Key};
use timetug_telemetry_catalogue::{
    FailureKind, Provider, TimeTugCatalogue, accounts, refresh_failure, ui_action,
};

fn as_json(keys: &[Key]) -> Value {
    keys.iter()
        .map(|key| json!({ "name": key.name, "label": key.label }))
        .collect()
}

fn all_keys() -> Vec<Key> {
    [
        TimeTugCatalogue::counts(),
        TimeTugCatalogue::flags(),
        TimeTugCatalogue::levels(),
    ]
    .concat()
}

#[test]
fn version_1_is_frozen() {
    let frozen: Value =
        serde_json::from_str(include_str!("../../../fixtures/telemetry/catalogue-1.json")).unwrap();
    let current = json!({
        "product": TimeTugCatalogue::PRODUCT,
        "catalogue_version": TimeTugCatalogue::CATALOGUE_VERSION,
        "counts": as_json(TimeTugCatalogue::counts()),
        "flags": as_json(TimeTugCatalogue::flags()),
        "levels": as_json(TimeTugCatalogue::levels()),
    });
    assert_eq!(current, frozen);
}

#[test]
fn every_key_is_well_formed_and_listed_once() {
    let is_valid = |text: &str| {
        (1..=64).contains(&text.len())
            && text
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
    };
    let keys = all_keys();
    for key in &keys {
        assert!(is_valid(key.name), "{key:?}");
        assert!(key.label.is_none_or(is_valid), "{key:?}");
    }
    assert_eq!(keys.iter().collect::<BTreeSet<_>>().len(), keys.len());
}

#[test]
fn every_failure_and_account_key_is_listed() {
    for provider in Provider::ALL {
        for kind in FailureKind::ALL {
            let key = refresh_failure(provider, kind);
            assert!(TimeTugCatalogue::counts().contains(&key), "{key:?}");
        }
        if provider != Provider::System {
            assert!(TimeTugCatalogue::levels().contains(&accounts(provider)));
        }
    }
}

#[test]
fn a_failure_key_names_its_provider_and_kind() {
    let key = refresh_failure(Provider::Icloud, FailureKind::RateLimited);
    assert_eq!(key.label, Some("icloud.rate_limited"));
}

#[test]
fn a_kind_id_names_its_provider_and_an_unknown_one_is_never_kept() {
    for (kind_id, provider) in [
        ("google", Provider::Google),
        ("microsoft", Provider::Microsoft),
        ("microsoft-brokered", Provider::Microsoft),
        ("icloud", Provider::Icloud),
        ("caldav", Provider::Caldav),
        ("icalsub", Provider::IcalSubscription),
        ("eventkit", Provider::System),
        ("Lunch with Dana", Provider::Other),
    ] {
        assert_eq!(Provider::from_kind_id(kind_id), provider, "{kind_id}");
    }
}

#[test]
fn an_app_can_report_only_listed_actions() {
    assert_eq!(ui_action("ui_menu_opened").unwrap().name, "ui_menu_opened");
    assert!(ui_action("ui_settings_opened").is_some());
    for refused in ["takeover_shown", "feature", "Lunch with Dana", ""] {
        assert!(ui_action(refused).is_none(), "{refused}");
    }
}
