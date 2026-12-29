# Architecture

`timetug-shared` is the platform-neutral logic of TimeTug. It is a Rust workspace on top of `calendar-connectors`: pure rules and the calendar store in `timetug-core`, an adapter in `timetug-bridge`, the stateful engine and JSON protocol in `timetug-engine` and `timetug-engine-protocol`, and C, Swift and .NET bindings in `timetug-engine-c` and `timetug-engine-ffi`. Front ends own the UI, OS integration, network transport and secret storage.

## Components and actors

- **User.** Adds and removes calendar accounts, grants consent, changes takeover and duplicate settings, joins, snoozes or dismisses takeovers, merges or unmerges duplicates, and reports security issues.
- **Host application / front end.** The Mac Swift app (`TimeTugKit`), Windows `.NET` app (`TimeTug.Engine`), C hosts or another embedder. It owns HTTP, the sign-in window, the operating-system credential store, push notifications, display, user input and optional on-device text generation.
- **`timetug-core`.** Pure domain logic: the event model, agenda, takeover scheduling and ledger, duplicate resolution, the shared `CalendarStore`, widget snapshot and takeover policy. Functions take the current time as an argument.
- **`timetug-bridge`.** Adapts `calendar-connectors` sources to Core's source trait and forwards change notifications.
- **`timetug-engine`.** Owns accounts, settings, persistence, takeover timing and the command/event state machine. The host supplies its runtime and services through `EngineHost`.
- **`timetug-engine-protocol`.** Defines the versioned JSON contract (`v: 1`) for commands, events, configuration, wire types and service messages. Golden fixtures and conformance scenarios pin the contract.
- **`timetug-engine-c`.** The small C interface (`tt_engine_create`, `tt_engine_send`, `tt_engine_reply`, `tt_engine_destroy`) that speaks JSON and creates its own runtime and threads.
- **`timetug-engine-ffi`.** UniFFI bindings behind the Swift package `TimeTugKit` and the generated Kotlin bindings; it exposes typed engine calls and host interfaces.
- **`calendar-connectors`.** Supplies calendar provider connectors over host seams. Provider responses are untrusted input.
- **Host OS and external services.** The OS provides credential storage, sign-in/broker integration, network access and timers. Google, Microsoft and CalDAV servers answer through the host transport; the host may answer optional text-generation and external-token service requests.
- **Maintainer and release owner.** Reviews and merges changes, manages access, approves release environments and publishes security advisories.
- **Contributor.** Opens issues and pull requests, signs off commits and adds tests and documentation.
- **CI.** Runs workspace tests, bindings builds, compatibility checks, SCA, SAST, SBOM checks and signed release generation.

## Flow

1. A front end constructs the engine with host services and starts it through the protocol or binding API. Configuration names the data directory, platform, OAuth clients, time zone and optional host capabilities.
2. Commands such as `account.add`, `settings.apply`, `refresh`, `takeover.*` and `dedup.*` enter the engine. Commands in a group are ordered; independent groups do not block each other.
3. The engine signs in through host services, obtains calendar sources from the connector library, stores synchronized state and secrets through the host, and publishes state snapshots and events.
4. `timetug-core` computes agenda, takeover timing and duplicate decisions. A takeover arms only for calendars the user enables; the ledger stops duplicate firing.
5. The host displays state and takeovers and returns user actions. Host answers to `service.text.*` and `service.token.*` are optional and validated by the engine.

## Trust boundaries and design rules

- **Host to engine:** the host controls the data directory, credentials, network, sign-in UI, clock and optional services. Account secrets go to `CredentialStore`; persisted connections and protocol messages exclude raw tokens.
- **Engine to providers:** calendar and provider data are untrusted. Parsers return errors rather than panicking, endpoint and response-size rules apply, and a failing source reports an error without discarding the last good events.
- **Engine to front end:** protocol payloads and FFI values are validated at the boundary. The C interface confines unsafe code to two files with documented `SAFETY` comments; all other crates forbid unsafe code.
- **CI and release:** pull requests run without secrets and with read-only tokens. Release jobs use least-privilege permissions, exact-pinned dependencies, a protected environment, pinned actions or checksum-verified tools, signed manifests and SBOMs.

`cargo doc` documents every public item. The protocol version, C header exports, persisted formats and C# API compatibility are pinned by tests; `AGENTS.md` describes the compatibility rules.
