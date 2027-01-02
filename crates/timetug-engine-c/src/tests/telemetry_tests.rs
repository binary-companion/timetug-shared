//! Telemetry over the C interface: the configuration, the `telemetry.*` commands and their answers. The host here is the
//! test; nothing is sent.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::engine_support::{
    MessageCollector, create_test_engine, poll_sync, send, temporary_directory, test_config,
};
use crate::c_interface::rust_host::{self, Handle};

fn telemetry(directory: &Path) -> Value {
    json!({ "directory": directory.join("telemetry"), "appVersion": "2.3.0", "osVersion": "10.0.26100",
            "channel": "direct", "summariesConsent": "notAsked", "crashConsent": "notAsked" })
}

fn engine(collector: &Arc<MessageCollector>, directory: &Path, telemetry: Value) -> Handle {
    let config = test_config(
        Some(directory.to_path_buf()),
        json!({ "telemetry": telemetry }),
    );
    create_test_engine(collector, &config).expect("an engine")
}

fn command(handle: Handle, id: &str, kind: &str, payload: Value) {
    let envelope = json!({ "v": 1, "type": kind, "id": id, "payload": payload });
    send(handle, &envelope.to_string());
}

fn answer(collector: &MessageCollector, id: &str) -> Value {
    let found = || collector.envelopes().into_iter().find(|e| e["id"] == id);
    poll_sync(id, || found().is_some());
    found().unwrap()
}

fn has_telemetry(collector: &MessageCollector) -> Value {
    poll_sync("ready", || !collector.envelopes().is_empty());
    collector.envelopes()[0]["payload"]["capabilities"]["telemetry"].clone()
}

#[test]
fn commands_sent_with_start_are_answered_in_order() {
    let directory = temporary_directory();
    let collector = MessageCollector::new();
    let handle = engine(&collector, &directory, telemetry(&directory));
    send(handle, r#"{"v":1,"type":"start"}"#);
    command(
        handle,
        "action",
        "telemetry.uiAction",
        json!({ "key": "ui_menu_opened" }),
    );
    command(handle, "before", "telemetry.preview", json!({}));
    let file = directory.join("export.json");
    command(
        handle,
        "export",
        "telemetry.export",
        json!({ "path": file }),
    );
    command(
        handle,
        "refused",
        "telemetry.export",
        json!({ "path": directory }),
    );
    command(
        handle,
        "consent",
        "telemetry.consent",
        json!({ "summaries": "granted", "crashReports": "denied" }),
    );
    command(handle, "delete", "telemetry.delete", json!({}));
    command(handle, "after", "telemetry.preview", json!({}));
    command(handle, "network", "telemetry.network", json!({}));
    command(handle, "exit", "telemetry.cleanExit", json!({}));

    let result = answer(&collector, "exit");
    assert_eq!(result["type"], "event.telemetryResult");
    assert_eq!(result["payload"], json!({}));
    assert_eq!(has_telemetry(&collector), json!(true));
    let week = |id| {
        let preview = answer(&collector, id);
        assert_eq!(preview["type"], "event.telemetryPreview");
        assert_eq!(preview["payload"]["waiting"], json!([]));
        assert_eq!(preview["payload"]["error"], Value::Null);
        preview["payload"]["currentWeekSoFar"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(week("before").contains("ui_menu_opened"));
    assert!(!week("after").contains("ui_menu_opened"));
    for id in ["export", "consent", "delete"] {
        assert_eq!(answer(&collector, id)["payload"], json!({}), "{id}");
    }
    assert_eq!(
        answer(&collector, "refused")["payload"],
        json!({ "error": "failed" })
    );
    assert!(
        std::fs::read_to_string(file)
            .unwrap()
            .contains("ui_menu_opened")
    );
    rust_host::destroy(handle);
}

/// Opening a pipe hangs until someone reads it, like a file on a server that went away.
#[cfg(unix)]
#[test]
fn a_withdrawal_does_not_wait_for_a_hanging_export() {
    let directory = temporary_directory();
    let collector = MessageCollector::new();
    let handle = engine(&collector, &directory, telemetry(&directory));
    let pipe = directory.join("export.json");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    send(handle, r#"{"v":1,"type":"start"}"#);
    let path = json!({ "path": pipe });
    command(handle, "export", "telemetry.export", path);
    let no = json!({ "summaries": "denied", "crashReports": "denied" });
    command(handle, "consent", "telemetry.consent", no);
    assert_eq!(answer(&collector, "consent")["payload"], json!({}));
    assert!(collector.envelopes().iter().all(|e| e["id"] != "export"));
    let exported = std::fs::read_to_string(&pipe).unwrap();
    assert!(exported.contains("days_since_1970"));
    assert_eq!(answer(&collector, "export")["payload"], json!({}));
    rust_host::destroy(handle);
}

#[test]
fn an_unknown_action_is_refused_without_repeating_it() {
    let directory = temporary_directory();
    let collector = MessageCollector::new();
    let handle = engine(&collector, &directory, telemetry(&directory));
    send(handle, r#"{"v":1,"type":"start"}"#);
    command(
        handle,
        "action",
        "telemetry.uiAction",
        json!({ "key": "Lunch with Dana" }),
    );
    let refused = answer(&collector, "action");
    assert_eq!(refused["type"], "event.diagnostic");
    assert_eq!(refused["payload"]["message"], "unknown telemetry action");
    rust_host::destroy(handle);
}

#[test]
fn without_telemetry_the_commands_are_answered_as_unavailable() {
    let directory = temporary_directory();
    let mut bad_version = telemetry(&directory);
    bad_version["appVersion"] = json!("not a version");
    for config in [Value::Null, bad_version] {
        let collector = MessageCollector::new();
        let handle = engine(&collector, &directory, config.clone());
        send(handle, r#"{"v":1,"type":"start"}"#);
        command(handle, "preview", "telemetry.preview", json!({}));
        command(handle, "delete", "telemetry.delete", json!({}));
        assert_eq!(
            answer(&collector, "delete")["payload"],
            json!({ "error": "unavailable" })
        );
        assert_eq!(
            answer(&collector, "preview")["payload"],
            json!({ "waiting": [], "currentWeekSoFar": "{}", "error": "unavailable" })
        );
        assert_eq!(has_telemetry(&collector), Value::Null);
        let says_so = collector
            .envelopes()
            .iter()
            .any(|e| e["payload"]["category"] == "telemetry");
        assert_eq!(says_so, !config.is_null());
        rust_host::destroy(handle);
    }
    assert!(!directory.join("telemetry").exists());
}

const CRASH_FOLDER: &str = "TT_TEST_CRASH_FOLDER";

/// Runs itself in another process, which makes an engine and panics.
#[test]
fn a_panic_leaves_a_crash_file_for_the_next_engine() {
    if let Some(directory) = std::env::var_os(CRASH_FOLDER) {
        let directory = std::path::PathBuf::from(directory);
        let _ = engine(&MessageCollector::new(), &directory, telemetry(&directory));
        panic!("Lunch with Dana");
    }
    let directory = temporary_directory();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::telemetry_tests::a_panic_leaves_a_crash_file_for_the_next_engine",
        ])
        .env(CRASH_FOLDER, &directory)
        .output()
        .unwrap();
    assert!(!output.status.success());

    let collector = MessageCollector::new();
    let handle = engine(&collector, &directory, telemetry(&directory));
    send(handle, r#"{"v":1,"type":"start"}"#);
    command(handle, "preview", "telemetry.preview", json!({}));
    let preview = answer(&collector, "preview");
    let waiting = preview["payload"]["waiting"].as_array().unwrap();
    assert_eq!(waiting.len(), 1);
    let report = waiting[0].as_str().unwrap();
    assert!(report.contains("rust_panic") && report.contains("telemetry_tests.rs"));
    assert!(!report.contains("Dana"));
    rust_host::destroy(handle);
}

#[test]
fn an_unreadable_telemetry_member_refuses_the_configuration() {
    let directory = temporary_directory();
    let mut unknown = telemetry(&directory);
    unknown["channel"] = json!("carrierPigeon");
    let config = test_config(Some(directory), json!({ "telemetry": unknown }));
    assert!(create_test_engine(&MessageCollector::new(), &config).is_none());
}
