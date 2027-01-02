# Engine telemetry implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task by task.

**Goal:** the engine records a fixed list of facts, writes them to a folder the app chose, and sends weekly summaries and crash reports only with the user's consent.

**Architecture:** `telemetry-connectors` stores, summarises and delivers. This repository adds TimeTug's list of facts, records them, owns the schedule, and passes the app's choices through the bindings. Without telemetry options the engine behaves as before.

**Spec:** sections 2 and 3 of the [interface](https://github.com/binary-companion/telemetry-connectors/blob/main/docs/superpowers/specs/2027-01-01-telemetry-interface.md), and [Part C](https://github.com/binary-companion/telemetry-connectors/blob/main/docs/superpowers/plans/2027-01-01-telemetry-connectors.md).

## Global constraints

- Everything is additive; no `semver:major`.
- No title, calendar name, address, account ID or error text reaches telemetry. Only catalogue keys and numbers do.
- The engine reads time from `EngineClock` only, and has no HTTP client: the host's adapter sends.
- The engine lock is never held during file work. File work runs in `spawn_blocking`, and the engine thread never waits for it: a folder or an export that hangs must not stop a takeover. `start` begins to open the folder and goes on.
- Until an address is compiled in, nothing can be sent.
- A release depends on `telemetry-connectors` by tag. Before its first release, a `rev` is used, and this work is not merged.

## Review focus

- Stopping while a request hangs must not hang the app.
- A takeover reported shown twice, or closed without being shown, must not be counted twice or wrongly.
- The test takeover is never counted.
- An offline computer must not produce a failure count every 15 minutes.
- Withdrawing consent while a report is being sent.

## The list of facts, version 1

| Kind | Key | Labels |
|---|---|---|
| count | `takeover_shown`, `takeover_joined`, `takeover_snoozed`, `takeover_dismissed` | |
| count | `takeover_late`: shown more than 10 seconds after it was due | `timer` (the engine was late, which includes a computer that was asleep), `screen` (the app was late) |
| count | `refresh_failures`: times a source changed from working to failing | `<provider>.<kind>` |
| level | `accounts`: connected accounts | `<provider>` |
| flag | `feature` | `inference`, `system_calendar` |
| flag | `ui_menu_opened`, `ui_settings_opened` | |

Providers: `google`, `microsoft`, `icloud`, `caldav`, `icalsub`, `system` (failures only), `other`. Failure kinds: `auth`, `permission`, `network`, `rate_limited`, `server`, `invalid_response`, `other`.

### Task 1: the catalogue crate

**Files:** `crates/timetug-telemetry-catalogue/{Cargo.toml,src/lib.rs,tests/catalogue.rs}`, `fixtures/telemetry/catalogue-1.json`, the workspace manifest, `deny.toml`, the architecture table, the test floors, the notices.

**Produces:** `TimeTugCatalogue: Catalogue` (`PRODUCT = "timetug"`, version 1), the key constants, `Provider::from_kind_id(&str)`, `FailureKind`, `refresh_failure(Provider, FailureKind) -> Key`, `accounts(Provider) -> Key`, `ui_action(&str) -> Option<Key>`.

- [ ] Tests: the lists equal the frozen file exactly; every key is well formed and listed once; an unknown kind ID maps to `other`; `ui_action` refuses `takeover_shown` and free text.
- [ ] Implement, regenerate the notices, commit.

### Task 2: failure kinds in core

**Files:** `crates/timetug-core/src/sources.rs`, `store/calendar_store.rs`.

**Produces:** `SourceFailureKind` with `of(&Failure)`, and `CalendarSnapshot::failure_kinds: BTreeMap<String, SourceFailureKind>`, with an entry exactly for the sources that are not `Ok`.

- [ ] Tests: one per error case; an entry disappears after a good refresh and after the source is removed.

### Task 3: recording

**Files:** `crates/timetug-engine/src/telemetry.rs`, `host.rs`, `engine/{mod,takeover,refresh}.rs`, `tests/engine_telemetry_tests.rs`.

**Produces:** `EngineHost::telemetry: Option<TelemetryHost>`; `TelemetryHost { directory, app, summaries, crash_reports, endpoints: Option<Endpoints>, transport: Arc<dyn PostTransport> }`.

- [ ] Tests, through the harness and `telemetry_preview`: each answer to a takeover; shown twice counts once; the test takeover counts nothing; 11 seconds late counts under the right label and 10 seconds does not; a source that keeps failing counts once, and again after it recovered; account numbers; features; no folder is made without options; a marker title in an event, account name and error text appears in no file.

### Task 4: schedule, delivery and stop

**Produces:** `Engine::{record_ui_action, set_telemetry_consent, telemetry_preview, export_telemetry, delete_telemetry, network_available, note_clean_exit}`.

Crash files are collected at start. The first check is 10 minutes after start, then every 15 minutes; each check writes to the disk and sends what is due. Delivery ends when the engine stops, and the folder is not touched afterwards.

- [ ] Tests: nothing before 10 minutes; a finished week is sent once; nothing without consent or without an address; withdrawing consent during a request; stop during a request that never ends; offline, then `NetworkReturned`; a crash file is sent and deleted; stop marks a clean exit and a dropped engine does not.

### Task 5: Swift and Kotlin

The names in section 2 of the interface. `EngineConfig.telemetry` is appended with a default. The HTTP adapter maps status and `Retry-After`; a redirect is an answer, not followed. Regenerate the bindings. An independent design review comes first, because this is new public API.

### Task 6: wire protocol and .NET

The messages in section 3 of the interface, a golden fixture for each, and `CrashFile.Write`.

### Task 7: symbol files

Keep the symbol files of each release privately. Waits for the symbol test ([telemetry-connectors issue 5](https://github.com/binary-companion/telemetry-connectors/issues/5)).
