//! What the engine records, when it writes and sends, and that nothing private or unasked leaves it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calendar_core::source_types::SourceError;
use calendar_core::time::add_seconds;
use serde_json::Value;
use telemetry_core::{
    AppInfo, Arch, Channel, Consent, Endpoints, HttpsUrl, Persisted, Platform, Telemetry,
};
use telemetry_test_support::{CANARY, ScriptedTransport, TempFolder};
use timetug_telemetry_catalogue::TimeTugCatalogue;

use super::support::engine_harness::{EngineHarness, HarnessOptions, sample};
use crate::clock::EngineClock;
use crate::command::{EngineCommand, SystemEvent};
use crate::telemetry::{TelemetryHost, unix_millis};

const DAY: f64 = 86_400.0;

struct Setup {
    folder: TempFolder,
    transport: Arc<ScriptedTransport>,
    summaries: Consent,
    has_address: bool,
}

impl Setup {
    fn new() -> Setup {
        Setup {
            folder: TempFolder::new().unwrap(),
            transport: Arc::new(ScriptedTransport::new()),
            summaries: Consent::Granted,
            has_address: true,
        }
    }

    fn directory(&self) -> PathBuf {
        self.folder.path().join("telemetry")
    }

    fn host(&self) -> TelemetryHost {
        TelemetryHost {
            directory: self.directory(),
            app: app(),
            summaries: self.summaries,
            crash_reports: Consent::Granted,
            endpoints: self.has_address.then(|| Endpoints {
                summaries: HttpsUrl::new("https://telemetry.example.com/v1/summary").unwrap(),
                crash_reports: HttpsUrl::new("https://telemetry.example.com/v1/crash").unwrap(),
            }),
            transport: self.transport.clone(),
        }
    }

    async fn start(&self, options: HarnessOptions) -> EngineHarness {
        let h = EngineHarness::with(HarnessOptions {
            telemetry: Some(self.host()),
            ..options
        })
        .await;
        h.engine.send(EngineCommand::Start).await;
        h.engine.telemetry_opened().await;
        h.settle().await;
        h
    }

    async fn start_with(&self, starts_in: f64) -> EngineHarness {
        self.start(HarnessOptions {
            events: vec![sample("e1", starts_in)],
            ..HarnessOptions::default()
        })
        .await
    }
}

fn app() -> AppInfo {
    AppInfo::new(
        Platform::Macos,
        "2.3.0",
        "27.3",
        Arch::Arm64,
        Channel::Direct,
    )
    .unwrap()
}

/// The value this week's summary has for a fact, such as `1-5`; empty when it was not recorded.
async fn fact(h: &EngineHarness, kind: &str, name: &str, label: Option<&str>) -> String {
    let text = h
        .engine
        .telemetry_preview()
        .await
        .unwrap()
        .current_week_so_far;
    let week: Value = serde_json::from_str(&text).unwrap();
    find(&week, kind, name, label)
}

fn find(week: &Value, kind: &str, name: &str, label: Option<&str>) -> String {
    let facts = week["report"]["summary"][kind]
        .as_array()
        .cloned()
        .unwrap_or_default();
    facts
        .iter()
        .find(|fact| fact["key"] == name && fact.get("label").and_then(Value::as_str) == label)
        .map(|fact| fact["value"].as_str().unwrap_or("used").to_string())
        .unwrap_or_default()
}

async fn count(h: &EngineHarness, name: &str) -> String {
    fact(h, "counts", name, None).await
}

fn outstanding(h: &EngineHarness) -> String {
    let event = &h.engine.current_state().events[0];
    event.id()
}

async fn present(h: &EngineHarness) -> String {
    let event_id = outstanding(h);
    h.engine
        .send(EngineCommand::TakeoverPresented {
            event_id: event_id.clone(),
            on_screen: true,
        })
        .await;
    event_id
}

/// Starts with one meeting, and moves time to the moment its takeover is due.
async fn with_due_takeover(setup: &Setup) -> EngineHarness {
    let h = setup.start_with(600.0).await;
    let lead_time = h.engine.current_state().settings.takeover.lead_time;
    h.clock.advance(600.0 - lead_time).await;
    h.settle().await;
    assert_eq!(h.takeover_due_ids(), ["e1"]);
    h
}

fn files_in(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder)
        .map(|files| files.map(|file| file.unwrap().path()).collect())
        .unwrap_or_default()
}

// MARK: Recording

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_takeover_reported_twice_counts_once() {
    let setup = Setup::new();
    let h = with_due_takeover(&setup).await;
    present(&h).await;
    for _ in 0..8 {
        present(&h).await;
    }
    assert_eq!(count(&h, "takeover_shown").await, "1-5");
    assert_eq!(fact(&h, "counts", "takeover_late", Some("timer")).await, "");
    assert_eq!(
        fact(&h, "counts", "takeover_late", Some("screen")).await,
        ""
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn each_answer_has_its_own_count() {
    for answer in ["takeover_joined", "takeover_snoozed", "takeover_dismissed"] {
        let setup = Setup::new();
        let h = with_due_takeover(&setup).await;
        let event_id = present(&h).await;
        let command = || match answer {
            "takeover_joined" => EngineCommand::Join {
                event_id: event_id.clone(),
            },
            "takeover_snoozed" => EngineCommand::Snooze {
                event_id: event_id.clone(),
                seconds: 60.0,
            },
            _ => EngineCommand::Dismiss {
                event_id: event_id.clone(),
            },
        };
        for _ in 0..8 {
            h.engine.send(command()).await; // only the first one answers a takeover
        }
        for other in ["takeover_joined", "takeover_snoozed", "takeover_dismissed"] {
            let expected = if other == answer { "1-5" } else { "" };
            assert_eq!(count(&h, other).await, expected, "{answer}: {other}");
        }
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_test_takeover_is_not_counted() {
    let setup = Setup::new();
    let h = setup.start(HarnessOptions::default()).await;
    h.engine
        .send(EngineCommand::TestTug {
            title: "Test".to_string(),
            calendar_title: "Test".to_string(),
        })
        .await;
    h.settle().await;
    let event_id = h.emitted.mutate(|list| {
        list.iter()
            .find_map(|event| match event {
                crate::event::EngineEvent::TakeoverDue { request, .. } => Some(request.event.id()),
                _ => None,
            })
            .unwrap()
    });
    h.engine
        .send(EngineCommand::TakeoverPresented {
            event_id: event_id.clone(),
            on_screen: true,
        })
        .await;
    h.engine.send(EngineCommand::Join { event_id }).await;
    assert_eq!(count(&h, "takeover_shown").await, "");
    assert_eq!(count(&h, "takeover_joined").await, "");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_takeover_shown_more_than_10_seconds_after_the_engine_asked_is_late_on_screen() {
    for (seconds, expected) in [(10.0, ""), (11.0, "1-5")] {
        let setup = Setup::new();
        let h = with_due_takeover(&setup).await;
        h.clock.advance(seconds).await;
        present(&h).await;
        let screen = fact(&h, "counts", "takeover_late", Some("screen")).await;
        assert_eq!(screen, expected, "{seconds}");
        assert_eq!(fact(&h, "counts", "takeover_late", Some("timer")).await, "");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_takeover_the_engine_asked_for_too_late_is_late_by_timer() {
    let setup = Setup::new();
    let h = setup.start_with(600.0).await;
    let lead_time = h.engine.current_state().settings.takeover.lead_time;
    h.clock.advance(600.0 - lead_time + 11.0).await;
    h.settle().await;
    present(&h).await;
    assert_eq!(count(&h, "takeover_shown").await, "1-5");
    assert_eq!(
        fact(&h, "counts", "takeover_late", Some("timer")).await,
        "1-5"
    );
    assert_eq!(
        fact(&h, "counts", "takeover_late", Some("screen")).await,
        ""
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_source_that_keeps_failing_counts_once_until_it_recovers() {
    let setup = Setup::new();
    let h = setup.start_with(3_600.0).await;
    let failures = || fact(&h, "counts", "refresh_failures", Some("other.server"));
    assert_eq!(failures().await, "");
    for round in 1..=6 {
        h.c1()
            .set_failure(Some(SourceError::Server { status: 503 }));
        for _ in 0..6 {
            h.engine.send(EngineCommand::Refresh).await;
        }
        assert_eq!(
            failures().await,
            if round == 6 { "6-10" } else { "1-5" },
            "{round}"
        );
        h.c1().set_failure(None);
        h.engine.send(EngineCommand::Refresh).await;
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_week_has_the_accounts_and_features_in_use() {
    let setup = Setup::new();
    let h = setup
        .start(HarnessOptions {
            accounts: [("c2".to_string(), Vec::new())].into(),
            ..HarnessOptions::default()
        })
        .await;
    assert_eq!(fact(&h, "levels", "accounts", Some("other")).await, "2+");
    assert_eq!(fact(&h, "levels", "accounts", Some("google")).await, "0");
    assert_eq!(fact(&h, "flags", "feature", Some("inference")).await, "");

    h.engine
        .send(EngineCommand::ApplySettings(Box::new(|settings| {
            settings.inference_enabled = true;
        })))
        .await;
    assert_eq!(
        fact(&h, "flags", "feature", Some("inference")).await,
        "used"
    );
    assert_eq!(
        fact(&h, "flags", "feature", Some("system_calendar")).await,
        ""
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_app_can_report_only_listed_actions() {
    let setup = Setup::new();
    let h = setup.start(HarnessOptions::default()).await;
    assert!(h.engine.record_ui_action("ui_menu_opened"));
    assert!(!h.engine.record_ui_action("takeover_shown"));
    assert!(!h.engine.record_ui_action(CANARY));
    assert_eq!(fact(&h, "flags", "ui_menu_opened", None).await, "used");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn no_private_text_reaches_the_folder_or_the_server() {
    let setup = Setup::new();
    let mut event = sample(CANARY, 600.0);
    event.title = CANARY.to_string();
    let h = setup
        .start(HarnessOptions {
            accounts: [(CANARY.to_string(), vec![event])].into(),
            ..HarnessOptions::default()
        })
        .await;
    h.source(CANARY)
        .set_failure(Some(SourceError::Network(CANARY.to_string())));
    h.engine.send(EngineCommand::Refresh).await;
    h.clock.advance(600.0).await;
    h.settle().await;
    present(&h).await;
    h.engine.record_ui_action(CANARY);
    for _ in 0..3 {
        h.clock.advance(7.0 * DAY).await;
        h.settle().await;
    }
    h.engine.send(EngineCommand::Stop).await;
    assert!(!setup.transport.posts().is_empty());
    let sent = setup.transport.posts().into_iter().map(|(_, body)| body);
    let sent = String::from_utf8(sent.flatten().collect()).unwrap();
    for text in [setup.folder.all_text(), sent] {
        assert!(text.contains("takeover_shown"));
        assert!(!text.contains(CANARY) && !text.contains("x.test"));
    }
}

// MARK: Schedule

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn without_options_nothing_is_recorded_and_no_folder_is_made() {
    let h = EngineHarness::new(vec![sample("e1", 600.0)]).await;
    h.engine.send(EngineCommand::Start).await;
    h.settle().await;
    assert!(h.engine.telemetry_preview().await.is_none());
    assert_eq!(
        h.engine
            .set_telemetry_consent(Consent::Granted, Consent::Granted)
            .await,
        Persisted::Unavailable
    );
    h.engine.network_available();
    h.engine.note_clean_exit();
    h.engine.send(EngineCommand::Stop).await;
    let names: Vec<_> = files_in(&h.directory);
    assert!(
        names
            .iter()
            .all(|name| !name.to_string_lossy().contains("telemetry"))
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_first_check_is_10_minutes_after_start() {
    let setup = Setup::new();
    let h = setup.start(HarnessOptions::default()).await;
    h.clock.advance(599.0).await;
    h.settle().await;
    assert!(!setup.folder.all_text().contains("accounts"));
    h.clock.advance(1.0).await;
    h.settle().await;
    assert!(setup.folder.all_text().contains("accounts"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_finished_week_is_sent_once() {
    let setup = Setup::new();
    let h = setup.start(HarnessOptions::default()).await;
    h.clock.advance(600.0).await;
    h.settle().await;
    assert!(setup.transport.posts().is_empty());
    h.clock.advance(7.0 * DAY).await; // the week ends
    h.settle().await;
    for _ in 0..4 {
        h.clock.advance(DAY / 2.0).await; // longer than the random delay of up to 48 hours
        h.settle().await;
    }
    let posts = setup.transport.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].0, "https://telemetry.example.com/v1/summary");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn nothing_is_sent_without_consent_or_without_an_address() {
    for (summaries, has_address) in [
        (Consent::NotAsked, true),
        (Consent::Denied, true),
        (Consent::Granted, false),
    ] {
        let setup = Setup {
            summaries,
            has_address,
            ..Setup::new()
        };
        let h = setup.start(HarnessOptions::default()).await;
        for _ in 0..12 {
            h.clock.advance(DAY).await;
            h.settle().await;
        }
        assert!(setup.transport.posts().is_empty());
    }
}

/// Starts an engine whose first summary hangs in the transport.
async fn with_hanging_request(setup: &Setup) -> EngineHarness {
    let h = setup.start(HarnessOptions::default()).await;
    h.clock.advance(600.0).await;
    h.settle().await;
    setup.transport.hold(true);
    h.clock.advance(5.0 * DAY).await;
    // Not `wait_until`: it falls back to a tokio sleep, and paused time stands still while the request's thread runs.
    let gives_up = Instant::now() + Duration::from_secs(30);
    while setup.transport.posts().is_empty() {
        assert!(Instant::now() < gives_up, "no request {}", h.dump());
        h.clock.advance_now(3_600.0);
        std::thread::sleep(Duration::from_millis(1));
        tokio::task::yield_now().await;
    }
    h
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn withdrawing_consent_ends_a_request() {
    let setup = Setup::new();
    let h = with_hanging_request(&setup).await;
    let saved = h
        .engine
        .set_telemetry_consent(Consent::Denied, Consent::Denied)
        .await;
    assert_eq!(saved, Persisted::Durable);
    h.settle().await; // the check ended although the transport never answered
    assert!(
        h.engine
            .telemetry_preview()
            .await
            .unwrap()
            .waiting
            .is_empty()
    );
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn stopping_does_not_wait_for_a_request() {
    let setup = Setup::new();
    let h = with_hanging_request(&setup).await;
    h.engine.send(EngineCommand::Stop).await;
    assert!(h.engine.telemetry_preview().await.is_none());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn dropping_the_engine_ends_a_request() {
    let setup = Setup::new();
    let h = with_hanging_request(&setup).await;
    let engine = Arc::downgrade(&h.engine);
    drop(h);
    assert!(engine.upgrade().is_none());
    // The runtime waits for its blocking threads when the test ends, so a request left running would hang here.
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_report_that_reached_no_server_is_sent_when_the_network_returns() {
    for by_event in [true, false] {
        // After three failures the next attempt is more than 15 minutes away.
        let offline = (0..3).fold(ScriptedTransport::new(), |t, _| t.then_offline());
        let setup = Setup {
            transport: Arc::new(offline),
            ..Setup::new()
        };
        let h = setup.start(HarnessOptions::default()).await;
        h.clock.advance(600.0).await;
        h.settle().await;
        h.clock.advance(5.0 * DAY).await;
        for _ in 0..2_000 {
            if setup.transport.posts().len() == 3 {
                break;
            }
            h.clock.advance(900.0).await;
            h.settle().await;
        }
        h.clock.advance(900.0).await;
        h.settle().await;
        assert_eq!(setup.transport.posts().len(), 3);
        if by_event {
            h.engine
                .send(EngineCommand::System(SystemEvent::NetworkReturned))
                .await;
        } else {
            h.engine.network_available();
        }
        // At once: the next check is minutes away.
        h.wait_until("the report", || setup.transport.posts().len() == 4)
            .await;
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_crash_of_an_earlier_run_is_sent_at_the_first_check_and_its_file_is_deleted() {
    let setup = Setup::new();
    let crash = r#"{"version":1,"source":"rust_panic","crash":{
        "app_at_crash":{"platform":"macos","version":"2.2.0","os":"27.3","arch":"arm64","channel":"direct"},
        "earliest":1792062000000,"latest":1792062000000,"kind":"panic","frames":[]}}"#;
    let name = "crash-0123456789abcdef0123456789abcdef.json";
    std::fs::create_dir_all(setup.directory()).unwrap();
    std::fs::write(setup.directory().join(name), crash).unwrap();
    let h = setup.start(HarnessOptions::default()).await;
    assert!(!setup.directory().join(name).exists());
    h.clock.advance(600.0).await;
    h.settle().await;
    let posts = setup.transport.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].0, "https://telemetry.example.com/v1/crash");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn stop_is_a_clean_exit_and_frees_the_folder() {
    let setup = Setup::new();
    let h = setup.start(HarnessOptions::default()).await;
    h.engine.send(EngineCommand::Stop).await;
    assert!(setup.folder.all_text().contains("accounts")); // written although no check ran
    let now = unix_millis(add_seconds(h.clock.now(), 60.0));
    // The stopped engine still exists.
    let next = Telemetry::<TimeTugCatalogue>::open(
        setup.directory(),
        app(),
        Consent::Granted,
        Consent::Granted,
        now,
    );
    assert_eq!(next.flush(now), Persisted::Durable);
    let week: Value = serde_json::from_str(&next.preview(now).current_week_so_far).unwrap();
    assert_eq!(week["report"]["summary"]["unexpected_exits"], "0");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_answer_given_before_the_folder_is_open_is_kept() {
    let setup = Setup::new();
    let h = EngineHarness::with(HarnessOptions {
        telemetry: Some(setup.host()),
        ..HarnessOptions::default()
    })
    .await;
    let saved = h
        .engine
        .set_telemetry_consent(Consent::Denied, Consent::Denied)
        .await;
    assert_eq!(saved, Persisted::Unavailable);
    h.engine.send(EngineCommand::Start).await;
    for _ in 0..12 {
        h.clock.advance(DAY).await;
        h.settle().await;
    }
    assert!(setup.transport.posts().is_empty());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_user_can_export_and_delete() {
    let setup = Setup::new();
    let h = setup.start_with(600.0).await;
    h.engine.record_ui_action("ui_menu_opened");
    let file = setup.folder.path().join("export.json");
    h.engine.export_telemetry(file.clone()).await.unwrap();
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("ui_menu_opened")
    );
    std::fs::remove_file(&file).unwrap();
    assert_eq!(h.engine.delete_telemetry().await, Persisted::Durable);
    assert!(!setup.folder.all_text().contains("ui_menu_opened"));
}

/// A file that hangs when it is opened, as on a server that went away. Opening it for reading lets the writer go on.
#[cfg(unix)]
fn hanging_file(path: &Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.unwrap().success());
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_hanging_export_does_not_stop_the_engine() {
    let setup = Setup::new();
    let h = setup.start_with(600.0).await;
    let file = setup.folder.path().join("export");
    hanging_file(&file);
    let (engine, path) = (h.engine.clone(), file.clone());
    let export = tokio::spawn(async move { engine.export_telemetry(path).await });
    for _ in 0..50 {
        tokio::task::yield_now().await;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // Were these to wait, the test would hang: only what follows lets the export go on.
    h.engine
        .send(EngineCommand::System(SystemEvent::NetworkReturned))
        .await;
    h.engine.network_available();
    h.engine.record_ui_action("ui_menu_opened");
    let lead_time = h.engine.current_state().settings.takeover.lead_time;
    h.clock.advance(600.0 - lead_time).await;
    h.settle().await;
    assert_eq!(h.takeover_due_ids(), ["e1"]);
    let text = tokio::task::spawn_blocking(move || std::fs::read_to_string(file).unwrap())
        .await
        .unwrap();
    assert!(text.contains("days_since_1970"));
    export.await.unwrap().unwrap();
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_latest_answer_wins() {
    let setup = Setup::new();
    let h = setup.start(HarnessOptions::default()).await;
    for _ in 0..300 {
        h.clock.advance_now(DAY); // a day stays out of the summary once it had a fact under `Denied`
        let answer = |consent| {
            let engine = h.engine.clone();
            tokio::spawn(async move { engine.set_telemetry_consent(consent, consent).await })
        };
        let (first, second) = (answer(Consent::Granted), answer(Consent::Denied));
        let _ = first.await.unwrap();
        assert_eq!(second.await.unwrap(), Persisted::Durable);
        // Facts that were recorded under `Denied` are never summarised, which tells the store's answer.
        h.engine.record_ui_action("ui_menu_opened");
        let shown = fact(&h, "flags", "ui_menu_opened", None).await;
        assert_eq!(shown, "");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn what_happens_while_the_folder_opens_is_recorded() {
    let setup = Setup::new();
    let h = EngineHarness::with(HarnessOptions {
        telemetry: Some(setup.host()),
        ..HarnessOptions::default()
    })
    .await;
    h.engine.send(EngineCommand::Start).await;
    h.engine.record_ui_action("ui_menu_opened");
    let week = h.engine.telemetry_preview().await.unwrap();
    assert!(week.current_week_so_far.contains("ui_menu_opened"));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_second_engine_leaves_the_folder_of_the_first_alone() {
    let setup = Setup::new();
    let _first = setup.start(HarnessOptions::default()).await;
    let being_written = setup
        .directory()
        .join("crash-0123456789abcdef0123456789abcdef.json.tmp");
    std::fs::write(&being_written, "{").unwrap();
    let second = setup.start(HarnessOptions::default()).await;
    assert!(second.engine.telemetry_preview().await.is_none());
    assert!(being_written.exists());
}
