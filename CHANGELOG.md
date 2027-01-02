# Changelog

## Changelog

All notable functional and security changes to `timetug-shared` are recorded
here. Release tags mark published versions.

## Unreleased

- Added opt-in telemetry for Swift, Kotlin, the C interface and .NET: facts are kept on the device, and weekly summaries
  and crash reports are sent only with the user's consent. No server address is built in yet, so nothing is sent.

## 3.4.0 - 2026-12-26

- Added runtime provider lifecycle for the typed duplicate decision.
- Added remote decision providers over the C interface and .NET.
- Allowed a consented remote provider to judge duplicates using
  `inference-connectors` 0.2.0.
- Updated `calendar-connectors` to 3.0.2 and UniFFI to 0.33.0.
- Validated the additive Swift decision bridge constructor.
- Split macOS CI work into two jobs and retried unassigned runners.

## 3.3.0 - 2026-12-26

- Updated `calendar-connectors` to 3.0.2.
- Added runtime provider lifecycle and validated the Swift decision bridge.
- Improved CI reliability for macOS runners.

## 3.2.2 - 2026-12-26

- Added typed same-appointment adjudication through `inference-connectors`.
- Updated `calendar-connectors` and UniFFI dependency pins.
- Retried transient Kotlin dependency downloads in CI.

## 3.2.1 - 2026-12-24

- Contained the periodic-refresh takeover edge case with additional coverage.
- Updated `calendar-connectors` and the dependency policy for git-pinned crates.
- Improved CI retry behaviour.

## 3.2.0 - 2026-12-21

- Documented the release path and Rust port history.
- Added coverage for the periodic-refresh takeover instant.
- Adopted `calendar-connectors` 3.0.0 and derived host capability from presence.
- Added typed adjudication support and dependency pin updates.

## 3.1.0 - 2026-12-18

- Made `start()` resolve only after the state cache has caught up.
- Skipped releases for documentation-only pushes.
- Updated release-path documentation, `calendar-connectors` pins and CI checks.

## Earlier releases

- `3.0.x`: adopted `calendar-connectors` 3.0.0, switched the engine to the
  Rust implementation, added the Swift and .NET bindings, and added the
  third-party notice and licence checks.
- `2.0.x` and `2.1.x`: completed the Rust port, added C, Swift and .NET
  bindings, and added CI checks for the public C header and wire protocol.
- `1.x`: original Swift implementation, retained on the `1.x` branch.
