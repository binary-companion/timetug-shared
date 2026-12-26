# Runtime provider lifecycle (the Apple Local provider work in TimeTug, Shared-first)

Status: implementation plan and design record for the additive runtime provider interface. It builds on the typed
same-appointment route of Shared #150 / #139 and the published 3.2.0 surface. No Mac code, remote adapter, credential
handling or release is part of it.

## Problem

3.2.0 registers one immutable `LocalDecisionRegistration` at construction, and `LocalDecisionRegistration::descriptor`
rejects `available == false`. A provider that is supported but temporarily unavailable at launch cannot be registered,
and nothing can be added, changed or removed while the engine runs. Registration, per-model availability, explicit
selection and user opt-in (consent) must be four separate facts.

## Options compared

1. **Reuse `inference_connectors::Registry`.** It is append-only (`register` errors on a duplicate id; there is no remove,
   replace, selection or availability setter), it reads `descriptor()` at dispatch and has no notion of an epoch, so a
   late answer cannot be told from a current one after a flap. Using it as the lifecycle owner would need a library
   change (a new inference-connectors release) and still would not give selection or cache identity.
2. **A Shared-owned lifecycle wrapper (chosen).** `ProviderRegistry` (`crates/timetug-engine/src/inference/provider_registry.rs`)
   owns providers, their models, their availability, the one explicit selection and an epoch. The library `Registry`
   is still used for what it is good at: for each request the adjudicator builds a one-entry `SendRegistry` over an
   immutable snapshot of the selected provider, so the library's preflight, cancellation race, deadline and answer
   validation (`checked`) apply unchanged.

The legacy constructors (`Engine::new`, `new_for_typed_probe`, `new_with_local_decision_provider`, the C ABI, the
`TextGenerator` route) are untouched. A host that never uses the new constructor sees no change.

## Design

- **Constructor.** `Engine::new_with_runtime_providers(host)` (Swift `Engine.newWithRuntimeProviders`) builds an engine
  in typed mode with an empty registry. Nothing is selected, so it is rules-only until the host registers and selects.
  It never uses the host's text generator.
- **Registration records** hold opaque ids only: `provider_id`, a `revision`, `on_device`, and per model `model_id`,
  `available`, `supported`. No credentials, URLs, hostnames or display names. Identifiers use the existing validation
  (`valid_identifier`, at most 128 bytes, no control characters).
- **Operations** (all synchronous, none calls the host, none builds evidence):
  `register_provider` (duplicate id is an error), `replace_provider` (the provider must exist and the new `revision` must
  be strictly greater: an incompatible model or configuration change is a new revision), `remove_provider`,
  `update_model_availability` (the cheap path: a bool, no evidence, no revision change), `select_model` / `clear_selection`
  (explicit; independent of consent) and `snapshot`.
- **Eligibility** of the selected model for a request is all of: selected, provider still registered, model present, model
  available, provider on device, model supports `timetug.same_appointment.v1` (or lists nothing). Consent is the
  engine's existing live inference switch, read separately by the store and the adjudicator. Selecting a model never
  enables inference; enabling inference never selects a model.
- **Unavailable is not unregistered.** A supported model that is unavailable stays registered and selectable. When the
  host pushes `available = true` it becomes eligible with no engine reconstruction and the engine re-snapshots and
  restarts resolution. While unavailable the store has no active engine, so it sends nothing and reads no cache.
- **Remote.** A provider registered with `on_device = false` can be managed (listed, updated, removed) but is never
  eligible and cannot be selected (`RemoteNotSupported`). Remote judging goes through `registerRemoteProvider` and
  consent (see "Remote providers").
- **No fallback.** There is no fallback order, no default selection and no legacy generator in this mode. Removing or
  deselecting the selected provider leaves the engine rules-only.
- **Epoch and cancellation.** The registry keeps the identity of the currently eligible selection. Any change of that
  identity (selection change, removal, replacement, availability loss or recovery, a revision change) bumps an epoch and
  cancels a `CancelToken`. The adjudicator captures the epoch when a pass starts; its request `Control` completes when
  that token cancels (so a cooperative host is told to stop), and after every await it compares the epoch, so a late
  answer after a change, including a flap that returns to the same identity, is discarded. Changes to a provider that
  is not the eligible selection do not cancel in-flight work.
- **Cache identity.** The typed engine id already hashes decision name and version, definition fingerprint, provider id
  and model id. A provider `revision` greater than zero is folded into the provider part with a control character
  separator (impossible in a valid id), so a replacement with a new revision misses the old verdicts, and revision zero
  gives exactly the 3.2.0 id. Two providers, or two models of one provider, never share a verdict. The persisted format
  is unchanged.
- **Remove then register.** The first registration of a provider id in an engine's lifetime keeps the published identity
  above (this is the intended 3.2.0 compatibility: a host that registers the same configuration after a restart reads
  its persisted verdicts). Registering an id that was registered before in this lifetime and removed since creates a new
  instance, whose engine id also carries an unguessable per-process tag plus a counter. Removal therefore never lets the
  re-registered instance (even with the same provider id, model id and revision) read the old instance's verdicts in
  memory, and (see "Durable purge" below) not from disk once the removal was `Durable`. Because the tag is random per
  process, a counter that restarts with the engine cannot alias a verdict a previous lifetime persisted. A `replace` keeps its instance. Past 1024 distinct provider ids in one lifetime
  every further new id is treated as a re-registration (safe: it only costs cache reuse). Host responsibility: a changed
  configuration or backend that keeps its ids across an engine restart must bump `revision`; the engine cannot tell
  that apart from the same configuration.
- **Durable purge on removal.** `remove_runtime_provider` and `replace_runtime_provider` also drop the cached typed
  verdicts of that provider id from the store, for every model, revision and instance tag, and save the smaller state at
  once. Only that provider's typed entries go: other providers and legacy entries stay. The operation takes the engine
  lock before it changes the registry, then the store's lock inside the purge (the registry's leaf mutex is never held
  across either): a pass that answered under the removed instance is either refused by the epoch check under the store's
  lock or recorded before the purge and dropped by it. The persisted format is unchanged (entries are only deleted).
  Whether the disk caught up is reported, not assumed: both return `RuntimeProviderChange`. `Durable` means the persisted
  dedup state was written, or already equalled the purged state, so a restart cannot replay the removed instance's
  verdicts. `PurgePending` means the registry change is complete and the in-memory cache purged but the disk may still
  hold the old verdicts: the write failed, or the engine has not started (a removal before `Start` is remembered and
  `Start` applies it after loading, then writes). `Err` still means nothing changed. `flush_runtime_provider_purge`
  retries the write and answers from the actual saved state (`Durable` only when saved equals purged; before `Start`
  it is `PurgePending` while a removal is remembered). Any later successful dedup save also catches the disk up, and
  `Stop` makes one last attempt. After `Stop` the engine never writes again (it must not overwrite what a newer engine
  saved), so `remove_runtime_provider` and `replace_runtime_provider` are refused with `Stopped` and change nothing, and
  a flush only reports whether the earlier writes covered the purge. Host handling: on `PurgePending`, flush with backoff
  and before quitting; if a flush after `Stop` is still `PurgePending`, the next process must register that provider
  with a `revision` greater than any it used before, from a counter the host keeps durably (revision 0 is the published
  identity; a higher revision is a different cache identity). A removed and re-registered unchanged configuration is
  judged again once (safe, not a regression of the never-removed case).
- **Final write.** The adjudicator re-checks the epoch after every await, but the store records verdicts later, under
  its own lock. `DuplicateAdjudicator::lifecycle_epoch` (additive, default 0) lets the store read the epoch under that
  same lock, in the existing order (store lock, then the registry's leaf mutex, no `.await` held), when the pass starts
  and again immediately before the write; a different value, even one that moved and returned to the same model,
  discards the verdicts (they are asked again on the next snapshot).
- **Clearing the selection.** Deselecting is always safe: `clear_runtime_selection` (and removing or replacing the
  selected provider so that its model no longer qualifies) returns the engine to rules-only, cancels in-flight work and
  discards its late answer, and sends nothing else. A replacement that drops the selected model or turns `on_device`
  off clears the selection and returns `Ok(())`; the host learns the outcome from `runtime_provider_snapshot`.
- **`on_device` is host-asserted.** The engine cannot verify where a backend runs. A host that labels a remote backend
  `on_device = true` defeats the no-remote guard; telling the truth about `on_device` is the host's responsibility.
  Host-callback providers that are not on device stay managed-only.
- **Engine reaction.** After a change that affects the selection's eligibility the engine, outside every lock the
  registry holds, re-snapshots through the store (pending requests are re-keyed to the new engine id), republishes the
  inference status and, when inference is on, schedules resolution.
- **Lock order.** The engine lock, then `CalendarStore`'s state lock, then the registry's leaf mutex (the engine takes the
  registry's leaf mutex directly only for a call that returns at once, never across a store call or a host callback).
  `remove_runtime_provider` and `replace_runtime_provider` hold the engine lock across the registry change, the purge and
  the re-resolution, so `Stop` cannot slip in between.
  Within the store the order is unchanged: its state lock, then the registry's leaf mutex. The registry never calls the store, the
  engine or a host callback while holding its mutex.

## Remote providers (TimeTug #169)

`registerRemoteProvider` adds an OpenAI, Anthropic or Jev provider with one model, using the
`inference-connectors` adapters over the host's `RemoteTransport`. The host's transport attaches the credential; no
key, header secret or display name crosses into the engine. It is eligible only while `setRemoteProviderConsent` has
recorded consent for that instance. Consent is not persisted by the engine and does not survive removal or
replacement. Withdrawing it moves the epoch, so work in flight is cancelled and its answer discarded. A host-callback
provider with `on_device = false` still cannot be selected. `testRemoteProvider` sends one made-up question (no
calendar data) to a consented provider. A remote provider gets the same allowlisted evidence as a local one (the two
titles, the start and end offsets and the overlap), and its engine reports `isOnDevice = false`. Raise `revision`
when the endpoint or protocol changes: the verdict cache identity includes the revision, not the endpoint.

## Compatibility

Additive only: new Rust items, new UniFFI records and one new outcome enum (`RuntimeProviderChange`), one new error enum, one constructor and the new object methods.
`include/timetug_engine.h` and the `tt_engine_*` C ABI are untouched. The `compat`, `compat-swift` and `compat-dotnet`
jobs are the gate; the generated Swift and Kotlin sources are regenerated and committed.

## Test plan (fail first, synthetic providers only)

Engine crate (`tests/runtime_provider_tests.rs`): initially unavailable then available without recreating the engine;
no sends or cache hits while ineligible or before opt-in; selection independent of consent; unavailable while a request is
in flight cancels it and discards a late answer (also across a flap); removal, replacement and deselection do the same;
two synthetic providers on one engine with separate cache identity, late result and availability-update races;
update of a non-selected provider does not cancel; remote registration is manageable but never selectable; stale or
duplicate registrations are rejected; legacy constructors unchanged. FFI crate: the records, errors and methods through
the UniFFI object. Swift: a fake provider round trip in release mode (`scripts/ci/swift-decision-smoke.sh`).

## Limitations

Only the one typed decision exists. Production clock and credential handling for remote providers, the Mac adapter and
settings, and any `semver` release remain separate. The Swift decision smoke needs the XCFramework built for macOS.
