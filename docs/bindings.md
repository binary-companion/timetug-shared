# Generated bindings (Swift and Kotlin)

`timetug-engine-ffi` is the typed front door of the engine for Swift and Kotlin hosts, generated with UniFFI. What UniFFI
can and cannot express is in [`bindings-spike.md`](bindings-spike.md); the plan is phase 5 of the Rust engine program. This
page is the reference for what the bindings expose and how their names relate to the Swift names of the 1.x libraries. The
generated code is committed; CI fails when regenerating changes it.

## The surface list

`docs/bindings-surface.txt` is the list of public types of the 1.x Swift libraries that the Mac app and its packages use
(non-test sources). Regenerate it with

```sh
python3 scripts/dev/list-app-types.py \
  --libraries <calendar-connectors 1.x>/Sources <timetug-shared 1.x>/Sources --app <timetug> --output docs/bindings-surface.txt
```

`scripts/ci/check-bindings-surface.py` (job `architecture`) fails for a name that is none of: a type, host interface or
custom type of the crate with that name; a row of "Names that differ"; a row of "Exposed as functions"; a row of "Not
exposed" (with a reason); or a row of "Planned" (reported, not a failure; the task named in the row removes it).

## Names that differ

Two rules apply to every generated name and are not repeated in the table: a record field or argument whose Swift name ends in `ID`
or `URL` is generated as `...Id` or `...Url` (`eventID` is `eventId`, `joinURL` is `joinUrl`; UniFFI lower-camel-cases acronyms and no
rename can restore them), and a plain enum loses its Swift `rawValue`. The Swift package (Task 6) adds the old spellings as
computed properties and extensions.

| Swift name | Generated name | Shim |
|---|---|---|
| `UIDScope` | `UidScope` | typealias |
| `RecurrenceRule.End` | `RuleEnd` | typealias |
| `DayAgenda.Item` | `DayAgendaItem` | typealias |
| `DayAgenda.Item.State` | `DayAgendaItemState` | typealias |
| `AccountManager.Status` | `AccountStatus` | typealias |
| `EngineDiagnostic.Level` | `EngineDiagnosticLevel` | typealias |
| `ConnectionID` | `ConnectionId` | typealias |
| `EngineHost` | `EngineHostInterfaces` | the host objects are one record; the settings are `EngineConfig` |

## Exposed as functions

The Mac app (mainly its EventKit adapter) calls these pure helpers of the 1.x libraries; they are exported as functions of the
same behaviour.

| Swift name | Functions |
|---|---|
| `AllDay` | `all_day_dates`, `all_day_start_of_day`, `all_day_date_of`, `all_day_end_exclusive_after_last`, `calendar_date_adding_days` |
| `CalendarUserAddress` | `calendar_user_address_email` |
| `ConferenceDetector` | `detect_conferences` |
| `JoinURLPolicy` | `join_url_is_allowed` |
| `WriteValidation` | `require_writable` |
| `PatchMerge` | `patch_merge_conflicts`, `event_patch_diff` |
| `EventDraft.usedFields` | `event_draft_used_fields` |
| `EventPatch.touchedFields` | `event_patch_touched_fields` |
| `EventDraft.validate` | `validate_event_draft` |
| `EventTiming.validate` | `validate_event_timing` |
| `RecurrenceRule.validate` | `validate_recurrence_rule` |

The last five (2.1.0, the write checks the EventKit adapter runs before it touches the store) wrap the `calendar-core` methods
of the same name, so a rule stays in one place. The three `validate_*` functions throw `FfiError.Write` carrying
`WriteError.invalid(reason)` or `.unsupported(fields)`, the same case `require_writable` throws; `event_draft_used_fields` and
`event_patch_touched_fields` return what `require_writable` takes as its first argument. A patch with a base counts the fields that
differ from the base (it is rebuilt from the comparison on the way in), so a field set to the value the base already has is not
touched.

`PatchMerge.apply` (the retry loop around a host write, generic over two host closures) is not exported: the EventKit adapter
keeps the loop (about ten lines) and calls `patch_merge_conflicts` for the field comparison. A patch made with
`event_patch_diff` carries its base event across the boundary (`EventPatch.base`).

## Not exposed

| Swift name | Reason |
|---|---|
| `AccountManager` | Internal to the engine; the app reads `EngineState.accountStatus` and sends account commands. |
| `Attempt` | Only the argument type of `PatchMerge.apply`, which is not exported (above). |
| `CalDAVConnectorKind`, `GoogleConnectorKind`, `ICalSubscriptionKind`, `ICloudConnectorKind`, `MicrosoftConnectorKind` | Hosts do not construct connector kinds; `EngineConfig` (`EngineConfig`) enables them. |
| `GoogleOAuthConfig`, `MicrosoftOAuthConfig` | Replaced by the client fields of `EngineConfig` (`EngineConfig`). |
| `RetentionWindow` | Replaced by `EngineConfig.icalRetention` (`EngineConfig`). |
| `ConnectorKind`, `ConnectorRegistry` | Connector registration is configuration (`EngineConfig`, Task 4). |
| `CalendarSnapshot` | The engine's `EngineState` carries the same data. |
| `CalendarSource`, `SeriesSource`, `WritableCalendarSource`, `ConnectedSource`, `SyncStateStore` | The source seam stays inside the engine; the host implements `SystemCalendarSource`. |
| `SHA256Hashing` | Removed: the engine hashes with `sha2`. |
| `Scheduler` | The engine computes the next takeover: the app reads `EngineState.nextTakeover` (it is `nil` while a takeover is on screen) and, for the menu bar icon, `EngineStateSummary.nextPendingStart`: the start of what `Scheduler.next` over the events, the settings and the ledger returns at the time of the state, whether or not a takeover is out (2.1.0). The icon is "soon" when `nextPendingStart - now <= 10 minutes`. |
| `WidgetTimeline`, `NextUp`, `TodayRow` | App code: widgets do not link the engine (design 6.6); `WidgetSnapshot` is the contract. |
| `DiagnosticLog`, `FanOutDiagnosticLog`, `NullDiagnosticLog`, `RingBufferDiagnosticLog`, `EngineDiagnosticSink` | The engine reports its own lines through `DiagnosticSink.log` and the connectors' structured events (`DiagnosticEvent`, with the private flag of each field) through `DiagnosticSink.record` (2.1.0); the app keeps its own log collection (ring buffer, fan-out, redaction) in Swift. |
| `Value` | The generic parameter of `FieldUpdate<Value>`, not a type; `FieldUpdate` has one mirror per instantiation (`FieldUpdateString`, `FieldUpdateReminders`, `FieldUpdateRecurrenceRule`). |

## Planned

| Swift name | Task |
|---|---|

## The state summary

`EngineStateSummary` carries `nextPendingStart` (2.1.0, additive): the start of the next meeting that still qualifies for a takeover,
computed as `Scheduler.next` over the events, the settings and the ledger each time the engine publishes a state. It is not part of the
wire contract of the C interface. See "Not exposed" (`Scheduler`) for how the Mac app uses it. A host that builds an `EngineState` by hand
(the Swift package's `ObservedEngine` does) passes it.

## Mirrors that differ from the engine type

- `TakeoverLedger` is a read-only view (`keyCount`): the engine owns the ledger and its file.
- `EventPatch` has one concrete `FieldUpdate` mirror per field type, and a `base`.
- `Platform` is one platform (`macos`, `ios`, `linux`, `windows`), not the engine's option set; `android` arrives with the
  connector library change that adds the flag (`EngineConfig`).
- `BTreeSet` and `BTreeMap` fields cross as `Set` and `Dictionary`; `Date` fields cross as milliseconds since 1970.

## Host interfaces

The app implements these (foreign UniFFI traits; every method of every one is required, see "Foreign traits and the rules for later changes"). Every method may be called from the engine thread concurrently with the
others, so an implementor is thread-safe (`Sendable`), does not block for long, and hops to its own actor or queue inside the
method when it touches main-actor or EventKit state. A call that never returns is cancelled when the engine drops it (the
Swift `Task` is cancelled; a cooperative implementation stops).

| Interface | Methods | Notes |
|---|---|---|
| `CredentialStore` | `secrets`, `setSecrets`, `removeSecrets`, `credentialSnapshot`, `updateRefreshToken` | async; arguments are labelled `connectionId:` (Swift today: `for:`) |
| `AuthorizationInteraction` | `beginOauthRedirect`, `promptCredentials` | async; `beginOauthRedirect` returns `OAuthRedirectHandle` (a record holding the session: UniFFI cannot return a foreign object from an async foreign method) |
| `OAuthRedirectSession` | `redirectUri` (sync), `authorize`, `release` | async except the address |
| `SignInPrompting` | `prepare`, `lastNonSecretValues` | async |
| `SettingsStorage` | `load`, `save` | **synchronous**, like the engine's seam; return quickly |
| `HttpTransport` | `send` | async; do not follow redirects; throw `HostError.Network` for a transport failure |
| `TextGenerator` | `availability`, `generate` | async; the legacy route to a model |
| `LocalDecisionProvider` | `decide` | async; not an `EngineHostInterfaces` slot: passed to `Engine.newWithLocalDecisionProvider` with a registration (see "The local decision provider") |
| `ExternalTokenSource` | `accessToken`, `signIn` | async |
| `SystemCalendarSource` | `id`, `displayName`, `capabilities` (sync); `requestAccess`, `calendars`, `eventsIn(start:end:)`, `series`, `create`, `update`, `delete`, `respond`, `setChangeHandler` | async; errors are `FfiError` (`.Source(.needsPermission)`, `.Write(.forbidden(nil))`); the engine calls `setChangeHandler` once, before the first read, and the host calls `eventsChanged`, `calendarsChanged` or `sourceFailed` on the handler it was given |
| `EngineObserver` | `stateChanged`, `event` | **synchronous**, called from the delivery thread one call at a time, in order; states are coalesced newest-wins, events are never dropped; nothing after `shutdown()` returns |
| `DiagnosticSink` | `log`, `record` | synchronous; `record(event:)` (2.1.0) gets each structured event of a connector (today the iCalendar subscription's), with its privacy flags and the engine clock's time, in order; an engine without a sink drops them. every sink implements both methods, for Swift and Kotlin alike (a sink that only wants engine lines implements `record` as an empty body); see "Foreign traits" |

What a callback throws: `HostError` (`Network(detail)`, `Cancelled`, `NotFound`, `Denied`, `Failed(detail)`); any other
Swift error arrives as `Failed` with its description. The engine converts it as the C interface's reply errors are converted
(general services: `Failure.Host`; HTTP: `SourceError.Network`; external tokens: fixed texts; a cancelled reply is a
cancellation everywhere).

## Configuration

`EngineConfig` (a record): `dataDirectory`, `platform` (`macos`, `ios`, `android`, `linux`, `windows`), `googleClient`
(`id` and `secret`), `microsoftClient` (`id`), `timeZone`
(identifier), `icalDaysBack` (3) and `icalDaysAhead` (7). The plan's single `icalRetention` field is two flat fields
here, so each has a default in Swift. `platform` decides the account kinds offered; `android` offers none until the
connector library gains the flag (`Platform::ANDROID`, a `calendar-connectors` change). An invalid configuration is
`FfiError.InvalidConfig(reason:)` from `Engine(config:...)` (empty data directory, unknown time zone, a client with an empty
id or secret, a retention above 3650 days).

`telemetry` (optional, default `nil`: nothing is recorded, written or sent) takes `TelemetryOptions`; the members, and what
is recorded and sent, are in [`api.md`](api.md#telemetry). Options that are not valid turn telemetry off with a diagnostic
and never stop the engine. Call the function `installCrashHook(directory:appVersion:osVersion:channel:)` once at launch,
before the first engine, with the same folder. On `Engine`: `recordUiAction(key:)`,
`setTelemetryConsent(summaries:crashReports:)`, `telemetryPreview()`, `exportTelemetry(path:)`, `deleteTelemetry()`,
`networkAvailable()` and `noteCleanExit()`. Before `start()` they have no effect, or answer `unavailable`.

## The `Engine` object

```swift
public final class Engine {
    public init(config: EngineConfig, host: EngineHostInterfaces, observer: EngineObserver) throws   // FfiError.InvalidConfig
    public func start() async
    public func send(_ command: EngineCommand) async          // returns when the engine finished the command
    public func currentSummary() -> EngineStateSummary
    public func currentState() -> EngineState                 // full: summary plus events, agenda, candidates
    public func currentEvents() -> [TimeTugCalendarEvent]
    public func currentAgenda() -> DayAgenda
    public func currentCandidates() -> [String: [TimeTugCalendarEvent]]
    public func setTimeZone(_ identifier: String) throws      // then send(.system(.timeZoneChanged))
    public func shutdown()                                    // idempotent
}
```

- **State arrives as a summary.** `EngineObserver.stateChanged` gets an `EngineStateSummary`: the state without its three large
  parts (events, agenda, merge candidates), which carry a revision each (`eventsRevision`, `agendaRevision`,
  `candidatesRevision`: the revision of the state in which that part last changed). A host that renders events fetches
  `currentEvents()` only when `eventsRevision` changed. The reason is measured: delivering 500 full events to a Swift observer
  took 24 ms (budget 5 ms; `bindings-spike.md`). The Swift package (Task 6) offers `engine.states` as a stream of full
  `EngineState`s built the same way.
- **Delivery**: the first observer call after `start()` is a state; summaries coalesce (newest wins), events are never
  dropped, calls are serialised and ordered, nothing is delivered after `shutdown()` returns; `shutdown()` inside an observer
  call returns at once.
- **Commands**: those of one kind of work (accounts, settings, takeovers, ...) run one after another in send order; kinds do
  not wait for each other, so a sign-in waiting for a person never holds up a takeover. `send` returns when the engine
  finished the command, and at once after `shutdown()`.
- **Diagnostics** go to `EngineHostInterfaces.diagnostics` when the host gave one (`log` for the engine's lines, `record` for the
  connectors' events), otherwise the engine's lines arrive as `EngineEvent.diagnostic` and the connectors' events are dropped.
- The engine uses the optional `textGenerator`, `externalTokens` and `systemCalendar` adapters when supplied. Presence
  does not imply model readiness, successful sign-in or calendar permission. The brokered Microsoft kind requires both
  `externalTokens` and a Microsoft client ID; browser Microsoft sign-in does not require `externalTokens`.
  **Breaking change in the planned 3.0:** Swift and Kotlin hosts remove the three matching `EngineConfig` flags when
  adopting 3.0. Hosts on 2.x keep supplying the flags as required by their version. Rebuild the generated bindings and
  native library from the same revision; do not mix 2.x and 3.0 artifacts because the record layout changed. The separate
  C and JSON wire contracts are unchanged by this migration; use their existing configuration and capability fields.
- Tests of the host can build the library with the cargo feature `test-clock`, which adds `Engine.newForTesting(config:host:observer:clockStart:)`
  and `advanceClock(seconds:)`; it is off in every release build.

## How to regenerate and build

```sh
scripts/dev/generate-bindings.sh      # Swift into swift/TimeTugKit/Sources/TimeTugKitGenerated, Kotlin into kotlin/generated
scripts/dev/build-xcframework.sh --release   # build/TimeTugEngineFFI.xcframework: macOS (arm64 + x86_64), iOS, iOS simulator (arm64 only)
swift build --package-path swift/TimeTugKit
scripts/dev/swift-test.sh --release   # the Swift tests, on a copy of the package built with the `test-clock` feature
scripts/dev/swift-test.sh --ios-sim-link   # the same tests built for the iOS simulator, which links the library
```

`generate-bindings.sh` needs the `bindgen` cargo feature (it builds the two generator binaries) and
`uniffi/cargo-metadata` (without it `uniffi.toml` is silently ignored). The output does not depend on the profile or the
target. The tests need `Engine.newForTesting` and `advanceClock`, which the shipped library does not have (`test-clock` is off
in every release build), so `swift-test.sh` regenerates the Swift into a temporary copy of the package with the feature on.

## The Swift package `TimeTugKit`

Three targets, because the generated file does not compile in Swift 6 language mode (two `Task {}` closures of the async
foreign-trait glue; `docs/bindings-spike.md`): `TimeTugEngineFFI` (the binary XCFramework), `TimeTugKitGenerated` (the
generated Swift, built in Swift 5 mode) and `TimeTugKit` (the hand-written layer below, Swift 6 mode, `@_exported import
TimeTugKitGenerated`). An app depends on the product `TimeTugKit`. Platforms: macOS 14, iOS 17.

Shims (`Sources/TimeTugKit`, each with a test in `Tests/TimeTugKitTests/ShimTests.swift`):

| Shim | What it restores |
|---|---|
| `Names.swift` | the name differences above as typealiases, and the nested `RecurrenceRule.Frequency`, `.Weekday` and `.WeekdayOccurrence` (2.1.0); `eventID`, `calendarID`, `sourceID`, `kindID`, `connectionID`, `seriesID`, `joinURL` as computed properties over the generated `...Id` and `...Url` fields (the `ID` and `URL` acronyms UniFFI cannot spell) |
| `Conformances.swift` | `Identifiable` on `CalendarEvent` (`calendarId/eventId`), `Comparable` on `CalendarDate`, `seriesID`, `originalStart`, `conference`, `myResponse`, `Reminder.minutesBefore`, `accessRole`, `Error` on `SourceError` and `WriteError`; (2.1.0) on `TimeTugCalendarEvent` `init(event:sourceID:)` with the 1.x derived fields, the forwarded accessors (`title`, `start`, `end`, `isAllDay`, `timeZone`, `location`, `notes`, `url`, `calendarID`), `conferenceURL`, `shownStart`, `Identifiable` with `id` (`sourceId/eventId/<start seconds>`, the engine's formula), `contentKey`, `calendarKey`, `allCalendarKeys`; on `CalendarInfo` `init(sourceID:calendarID:title:...)` with defaults, `key`, `id`, `key(sourceID:calendarID:)`; on `Connection` `init(kindID:connectionID:displayName:config:)`, `sourceID` (`kindId-connectionId`) and `id`; `RawRepresentable` and the static values of `CalendarService` (`eventKit`, `google`, `microsoft`, `calDAV`, `iCalSubscription`) and `CalendarProvider` (`iCloud`, `google`, `microsoft`, `local`, `subscription`, `calDAV`), with the 1.x raw strings; the empty default of `DiagnosticSink.record` |
| `TakeoverSettings.swift` | (2.1.0) `TakeoverSettings()` with the 1.x defaults (60 s, all-day events skipped, enabled), `Codable` with the 1.x lenient decoder and encoder (the JSON the Mac app keeps in UserDefaults, including the keys of earlier versions `disabled` and `skipSoloEvents`), `isShownInList`, `setTakeover(_:forCalendar:)` and `(_:forCalendars:)`, `setShownInList(_:forCalendar:)`, `removeCalendars(...)` |
| `Initializers.swift` | (2.1.0) the convenience initialisers with the 1.x defaults and labels: `CalendarEvent(eventID:calendarID:title:start:end:...)`, `CalendarDescriptor(id:title:service:...)` (the colour is normalised), `CalendarPermissions`, `SourceCapabilities`, `Reminder(trigger:type:...)` and `Reminder.before(minutes:)` (the field is `kind`, with a `type` alias), `Attendee` (the address is trimmed and lowercased), `ConferenceInfo(url:provider:)`, `WeekdayOccurrence(_:ordinal:)`. Where the 1.x labels equal the generated ones the initialiser has a last unlabelled `_: Void = ()` parameter (a same-signature initialiser would shadow the generated one and call itself); naming every field reaches the generated initialiser, which does not normalise an `Attendee`'s address |
| `FieldUpdate.swift` | `FieldUpdate<Value>` as a generic enum with conversions to and from the concrete mirrors |
| `SettingsPatch.swift` | `SettingsPatch(from:to:)` and `EngineCommand.applySettings(from:_:)`, the closure spelling that diffs into a patch |
| `ObservedEngine.swift` | `states: AsyncStream<EngineState>` (full states assembled from the summaries, fetching a large part only when its revision changed) and `events: AsyncStream<EngineEvent>`, built on an internal observer, with `start`, `send(_:)`, `applySettings { }` and `shutdown` |

Not restored by a shim (the app changes with the cutover, phase 6): argument labels of the host interfaces (`secrets(connectionId:)`
instead of `secrets(for:)`), the labels of enum payloads that end in `ID` (`.occurrence(seriesId:originalStart:)`), the cases
of `FfiError`, `HostError` and the other UniFFI error enums, which are upper camel (`.Source`, `.Denied`).

## Runtime providers (TimeTug #263)

Additive, on top of the local decision provider: `Engine.newWithRuntimeProviders(config:host:observer:)` and the methods
`registerRuntimeProvider`, `replaceRuntimeProvider`, `removeRuntimeProvider`, `flushRuntimeProviderPurge`, `updateRuntimeModelAvailability`,
`selectRuntimeModel`, `clearRuntimeSelection` and `runtimeProviderSnapshot`, with the records `RuntimeProviderRegistration`,
`RuntimeModelRegistration`, `RuntimeSelection`, `RuntimeProviderSnapshot`, the enum `RuntimeProviderChange` (`durable`, `purgePending`;
what `replace`, `remove` and `flush` return) and the error enum `RuntimeProviderError`. The
callback is the existing `LocalDecisionProvider`. Usage, semantics and limits are in [`api.md`](api.md) (section 7) and the
design record [`runtime-provider-lifecycle.md`](runtime-provider-lifecycle.md). The methods are synchronous and may be called from
any thread; each returns after the engine has re-evaluated eligibility and never waits for the provider.

### Remote providers (TimeTug #169)

`registerRemoteProvider(provider:transport:)`, `setRemoteProviderConsent(providerId:granted:)` and the async
`testRemoteProvider(providerId:)`, with `RemoteProviderRegistration`, `RemoteProtocol`, the callback `RemoteTransport`
(`RemoteRequest` in, `RemoteReply` out) and `RemoteTestOutcome`. Nothing is sent without consent; the transport
attaches the API key.

## The local decision provider (Shared #150)

An opt-in route for the engine's duplicate decision ("are these two events the same appointment?") to a model the host runs
on the device. It is additive: no existing signature, record or persisted format changed.

```swift
// Generated (UniFFI); the app imports TimeTugKit.
public static func newWithLocalDecisionProvider(
    config: EngineConfig, host: EngineHostInterfaces, observer: EngineObserver,
    registration: LocalDecisionRegistration, provider: LocalDecisionProvider) throws -> Engine

public struct LocalDecisionRegistration {   // providerId, modelId, available, onDevice, supported
    public var providerId: String; public var modelId: String
    public var available: Bool; public var onDevice: Bool; public var supported: [String]
}
public protocol LocalDecisionProvider: AnyObject, Sendable {
    /// A choice id, or nil on failure or cancellation. Catch errors locally; nil is never an abstention (`unsure` is a choice).
    func decide(request: LocalDecisionRequest) async -> String?
}
public struct LocalDecisionRequest { decisionId: String; question: String; choices: [LocalDecisionChoice]
                                      evidence: [String]; remainingMillis: UInt64 }   // LocalDecisionChoice: id, description
```

- **Opt-in and legacy split.** `Engine(config:host:observer:)` is the legacy engine and behaves as before: it uses the optional
  `TextGenerator`, and only that. `newWithLocalDecisionProvider` builds an engine whose duplicate decisions go to the
  provider and never to a `TextGenerator`, even one in `EngineHostInterfaces` (it is not called). Typed and legacy verdicts
  are cached under different identities (below), so neither answers the other. `Engine.newWithTypedAdjudicator(...)` with a
  `TypedAdjudicator` is the earlier construction-only probe and stays **inert**: it retains the object, never calls it and
  routes nothing (`inferenceStatus` is `.noEngine`). It is not the way to get decisions.
- **Availability is a snapshot, not live.** `LocalDecisionRegistration` is read once, at construction, and kept for the
  engine's life. Nothing refreshes it: if the provider, model, locality or availability changes (the model goes away, a
  different one is selected), shut this engine down and build another with a new registration. The engine routes only when
  the registration is `available`, `onDevice`, has valid identifiers (opaque, at most 128 bytes) and its `supported` list is
  empty or contains `timetug.same_appointment.v1` (a list with any invalid entry makes the registration ineligible, it is
  not dropped). Otherwise the engine is rules-only and sends nothing. The user's inference setting stays live: with
  inference off nothing is sent and an in-flight request is cancelled.
- **Decision and evidence schema.** One decision, `timetug.same_appointment.v1`. `choices` are, in order, `same`,
  `different`, `unsure`, each with a non-empty description. `question` tells the model to treat the evidence as data.
  `evidence` has exactly one item, a JSON object with exactly the keys `titleA`, `titleB`, `startOffsetMinutes`,
  `endOffsetMinutes`, `overlapMinutes` (titles cut to 256 bytes at a character boundary; offsets and overlap are whole
  minutes). No notes, locations, calendar names, accounts, URLs, attendees, absolute dates or identifiers are included. A
  request is refused without a call when it is not exactly that shape. The answer must be exactly one of the choice ids;
  anything else (different case, trailing space, empty, unknown, `nil`) is no vote and is not persisted.
  `remainingMillis` is the time left of one 30 s budget that covers a whole pass of at most 20 pairs (whole milliseconds,
  at least 1, at most 30000; a spent budget is refused without a call).
- **Trust assumption: on-device only.** The engine cannot verify where a model runs: the host asserts `onDevice`. If it
  asserts that for a provider that sends data elsewhere, the two event titles go wherever that provider sends them. The
  engine itself never contacts a model service and has **no credentials and no fallback**: no key, token or account is
  passed, a provider that is unavailable, remote, unsupported or that fails produces no decision (never a retry against
  another provider, never the legacy generator), and the events stay as the rules left them. Titles and the evidence are not
  written to diagnostics (`DiagnosticSink` and the diagnostic events), tested with canary strings.
- **Executor and cancellation obligations.** `decide` is `async` and is called from the engine, never on the main actor, so
  do not require it (a main-actor-isolated implementation is allowed but the engine does not wait for the main thread).
  Do not block a thread for long: a synchronous body occupies one Swift pool thread and one outstanding request per engine
  (tested to leave the engine responsive). Check cancellation: the engine cancels the Swift `Task` when inference is
  switched off, the engine shuts down or is dropped, or the 30 s budget ends, and a cooperative provider stops and returns
  `nil`. A provider that ignores cancellation is not waited for (`shutdown()` returns at once and a late answer is
  discarded), but it keeps its own task and objects until it returns: that cost is the host's. Work that was queued
  before generation starts must re-check `Task.isCancelled` after it is released and not generate. After `shutdown()` no new
  request starts.
- **Identity, revision and cache policy.** A typed verdict is cached under an identity made of the decision id and version,
  a revision, the exact `providerId` and `modelId` (never a display name) and a fingerprint of the question, choices and
  evidence field names. Changing the model, provider, question, choices or evidence keys therefore misses the cache and asks
  again; the same identity reuses a stored verdict. The revision is bumped by hand only for a change those bytes cannot see
  (what a value means). The persisted dedup file format is unchanged. Typed and legacy verdicts share the 1000-entry,
  7-day cache under a per-class quota (legacy 750, typed 250); a typed working set beyond about 250 pairs re-asks, so size
  it before relying on the route (open follow-up of #150).
- **No device support is implied.** This library only offers the route. Which devices or OS versions can run an on-device
  model, how a host builds its provider (for example over a system model) and whether the user may enable it are the host's
  decisions; nothing here checks or promises support.
- **How it is tested.** `scripts/ci/swift-decision-smoke.sh` builds a clean package from the tracked sources plus only the
  three fixture files against the release XCFramework, with no test clock, and runs it serialized (`--no-parallel`); it
  first requires a build that lacks the constructor to fail, and it is where the process-global foreign-future handle count
  is asserted (a count that other parallel tests would disturb). The `swift-bindings` CI job runs it after the production build.

## Threading rules for host implementors

Every host interface is called from the engine's own thread, concurrently with the others and with the observer.

- Implementations are thread-safe (`Sendable`). A class that needs main-actor or EventKit state hops to its actor or queue
  inside the method (`await MainActor.run { }`); a main-actor-isolated `async` method may implement an `async` requirement.
  A host interface implemented on the main actor does not deadlock while the main actor awaits `engine.send`: the engine
  never waits for the main thread, and `send` suspends instead of blocking (tested).
- Do not block the engine thread for long. `SettingsStorage`, `OAuthRedirectSession.redirectUri`, `DiagnosticSink`,
  `EngineObserver` and the capability getters of `SystemCalendarSource` are synchronous and run on the engine or delivery
  thread: return quickly. Every other method is `async`: suspend, do not block.
- A call the engine no longer needs is cancelled: the Swift `Task` running it is cancelled, so a cooperative implementation
  (`Task.sleep`, `URLSession`) stops.
- Throw `HostError` for failures the engine should treat specially (`Network`, `Cancelled`, `NotFound`, `Denied`, `Failed`);
  any other error becomes `Failed` with its description. `SystemCalendarSource` throws `FfiError`.
- After `Engine.shutdown()` returns, no host method starts. A call that was running may still finish.

## Foreign traits and the rules for later changes

These stability rules apply from the first bindings release (2.1.0). Minor and patch releases preserve the existing
contract; removing fields or changing their requiredness is reserved for a major release.

**Design for growth.** A foreign trait (host-implemented) is small and single-purpose, and each optional capability is its own
trait in its own optional slot with a record-field default (`#[uniffi(default = None)]`): the four optional slots are on
`EngineHostInterfaces` (`diagnostics`, `textGenerator`, `externalTokens`, `systemCalendar`; the engine skips a capability whose
slot is empty). `EngineConfig` holds engine settings, and its optional fields all have defaults. A host builds
both from the required values alone (`kotlin/checks/OptionalSlots.kt`, compiled by `kotlin/compile-check.sh`, and the Swift
`Host.interfaces` in the tests do exactly that). Required capabilities (credentials, authorization, sign-in, settings, HTTP) stay
out of the optional set. A new capability is a new small trait plus a new defaulted slot; a new `EngineConfig` or
`EngineHostInterfaces` field has a default and never becomes required in a minor release. `DiagnosticSink` is an optional slot
(none: the engine's lines arrive as `EngineEvent.diagnostic`, connector events are dropped) and both of its methods are required
once a sink is given. The existing traits were checked for growth (gaps M11 to M13 of the Mac migration map are app-side and
the Android adapters implement the same methods), so none was split.

**At a major-version upgrade, consolidate.** A major version is the one time breaking the host contract is allowed, so before
cutting one, consider merging related small foreign traits and optional slots, making slots that every host fills required,
and dropping deprecated ones.

**Foreign traits have no default methods** (UniFFI 0.32.2, the version pinned here; re-read its changelog when upgrading, a
newer version may change this, and this rule then relaxes only by a decision record). UniFFI cannot give a method of a foreign trait (an interface the host implements) a
default, so every method is required for every host, Swift and Kotlin alike, and the Swift package adds no empty defaults or shims
that hide a method (`DiagnosticSink.record` was the last one; it is required now, and a sink that only wants engine lines
implements it as an empty body). Consequences:

- Adding a method to a foreign trait breaks every implementor, so it is a major-version change (`semver:major`). Do not do it.
  Add a **new** foreign trait instead, passed as a new optional field of `EngineHostInterfaces` (`#[uniffi(default = None)]`,
  so existing hosts compile unchanged), with a flag in `EngineConfig` when the engine must know before it starts.
- Changing a method's arguments, return type or error type is major for the same reason.

**Records** (structs). A new field is additive only when it is appended and carries `#[uniffi(default = ...)]`: Kotlin gets a
default parameter and Swift a default argument. A new field without a default breaks every host that constructs the record
(`EngineConfig`, `EngineHostInterfaces`, and every record a host returns from a callback: `CalendarDescriptor`,
`SourceCapabilities`, `HttpResponse`, `EngineSettings`, the events and series). Removing, renaming or retyping a field is major.
The Swift API check (`scripts/ci/compat/swift-api.sh`, AGENTS.md check 6) reports an appended defaulted field as the old
initializer being removed from the generated module; that is accepted as additive, with the exact diagnostic line added
to `scripts/ci/compat/swift-api-allowlist.txt` in the same pull request (a reviewer checks that only the appended defaulted
parameter changed). Code that stores an initializer such as `EngineConfig.init` as a function value does break; normal calls
still compile.

**Enums, sealed classes and error enums.** UniFFI's Swift and Kotlin generators ignore `#[non_exhaustive]`, so these are
closed in the host language. A variant the host *passes in* (`EngineCommand`, `ProvidedField`, `HostError`, `CalendarChange`, the
types of write arguments) can be added without breaking a host. A variant the engine *produces* (`EngineEvent`, `FfiError`,
`SourceError`, `WriteError`, `SourceStatus`, `InferenceStatus`, `EventField`) breaks a host whose `switch` or `when` has no
default arm. Rule for hosts: every `switch` over a type the engine produces has a `default`, and every Kotlin `when` over one has
an `else`. Rule for this crate: adding such a variant is minor only because of that rule; the release notes name it.

**Kotlin settings fixed now** (`uniffi.toml`): the package is `com.binarycompanion.timetug.engine` (the UniFFI default
`uniffi.timetug_engine_ffi` would have to change later, which breaks every import), and records are immutable (`val`; changing
`var` to `val` later breaks code that assigns a field). Swift records keep `var` because the Swift package's 1.x-style mutators
and the app's code rely on it. `android = true` (the Android cleaner) is not set: it changes no name and no signature, so a later
Android build can switch it without a break; it would need `android.jar` to compile, which the JVM compile check lacks.

**Names that differ by host, found by the audit and left as they are.**

| Item | Why it stays |
|---|---|
| Kotlin errors are `FfiException` and `HostException` (Swift `FfiError`, `HostError`) | UniFFI appends `Exception` to every error enum for Kotlin; there is no setting. |
| `FfiError.Source(v1)`, `FfiError.Write(v1)`, and the other tuple variants have fields `v1`, `v2` in Kotlin and no labels in Swift | Naming them would add labels to the Swift call sites, which the 1.x Swift spellings and the Mac migration map (`.Source(.needsPermission)`, `.merge(a, b)`) do not have. Adding a field to a variant is a breaking change either way, so `v1` buys nothing to fix now. |
| `DiagnosticFieldValue` has cases `Int`, `Double`, `Bool`, `String` | Legal in Kotlin (the generated code writes `kotlin.String`); they keep the 1.x Swift spellings `.int`, `.double`, `.bool`, `.string` that the app's log code uses. A Kotlin host should refer to them as `DiagnosticFieldValue.String`. |
| Kotlin enum entries are `SCREAMING_SNAKE`, Swift cases are `lowerCamel` | UniFFI's convention for each language. |
| `SystemCalendarSource` is the largest foreign trait (12 methods) | Android's calendar adapter needs the same methods; if it needs more, the rule above applies (a new trait). |

Checked and clean: no record field, method or error variant is named `message`, `cause`, `close`, `finalize`, `toString`,
`hashCode`, `equals` or `destroy` where it would clash (`name` and `ordinal` appear only as fields of data classes, which is
legal); Kotlin keywords are escaped by the generator; no type clashes with a Kotlin or `java.lang` stdlib name that would be
confusing inside the package. Gaps M11 to M13 of the Mac migration map need no shared change. `Platform.android` exists; the
connector flag it needs is a `calendar-connectors` change that touches no signature here.

## Kotlin and Android

`kotlin/generated/` (package `com.binarycompanion.timetug.engine`) holds the generated Kotlin (`uniffi-bindgen generate --library`, regenerated by
`scripts/dev/generate-bindings.sh`; CI fails when it differs). It uses JNA and kotlinx-coroutines; the custom types map to
`java.time.Instant` and `java.util.UUID`. `kotlin/compile-check.sh` compiles it with a pinned `kotlinc`, JNA and
kotlinx-coroutines, each downloaded into `build/kotlin-tools` and verified against a checksum in the script. The
`kotlin-bindings` CI job runs it and builds `libtimetug_engine_ffi.so` for `arm64-v8a` with a pinned `cargo-ndk` and the NDK of the
runner image. Not covered: running the Kotlin against the library (no emulator in CI), and a Gradle or Android Studio project.

Time zones on Android: the workspace enables `jiff` features `tzdb-concatenated` and `tzdb-bundle-platform`. By the `jiff`
documentation, Android reads the platform's concatenated zoneinfo file located through `ANDROID_ROOT` or `ANDROID_DATA`, and the
bundled database is used on Windows only. This is documentation reading, not a test on a device; a unit test on an emulator is an
open item.

Names that exist only because of Kotlin (found by `kotlin/compile-check.sh`, 2026-11-14): the generated Kotlin makes every error enum a `Throwable` and every foreign-trait object `AutoCloseable`. So no error-enum variant has a field named `message` (`FfiError.Host`, `HostError.Network` and `HostError.Failed` use `detail`), and no foreign trait has a method named `close` (`OAuthRedirectSession.release`). Rule for new items: do not name an error field `message` or `cause`, and a trait method `close`, `finalize` or `toString`.
