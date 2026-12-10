# timetug-shared agent guide

## What this is

The portable logic shared by every TimeTug front end: `TimeTugCore` and `CalendarBridge` (and, in later phases, the engine and its C interface). It imports only Foundation, `CalendarCore` (from `calendar-connectors`) and its own modules, and builds on macOS, Linux and Windows. UI, Apple frameworks and platform adapters never live here.

## Repositories

- `calendar-connectors`: the connector library. This repository depends on it by version range and commits `Package.resolved`.
- `timetug-shared` (this repository): the `1.x` Swift line, retired; released as `X.Y.Z` tags, the last ones by a confirmed dispatch (Release flow below).
- `timetug`: the Mac app; used to pin this repository exactly in `Apps/macOS/project.yml` (key `TimeTugShared`). It no longer follows this branch; bump pull requests here are made by hand.
- `timetug-windows` (later): the WinUI app.

Dependency direction: `calendar-connectors` <- `timetug-shared` <- the apps.

## Rules

- Core never reads the clock (`now: Date` is passed in); the architecture check enforces it. Test each behaviour with Swift Testing, failing test first.
- Allowed imports: Core `Foundation CalendarCore TimeTugCore Testing`; Bridge adds nothing else; Engine `Foundation CalendarCore TimeTugCore CalendarBridge TimeTugEngine Testing` (portable, no AppKit/Combine/OSLog). `scripts/ci/check-architecture.sh` enforces it.
- `Package.resolved` is changed only by `scripts/ci/bump-resolved.py` (the bump workflow) or by `swift package update` in a reviewed pull request.

## Backward compatibility

Owner rule (2026-10-16): within a major version, a release of this library must drop into an existing front end with no change to that front end; front ends are not released when the library is, and their releases stay owner-initiated. Additions are allowed. Removing, renaming or retyping anything, or changing a value or a meaning, needs the pull request label `semver:major` (which also makes the release a major version).

"Additive" has one exact meaning for JSON here: the new value is a superset of the baseline's. Every member of a baseline object is present with an equal value (recursively); objects may gain members; arrays keep their length and compare element by element under the same rule; any other value is equal and of the same JSON type (a number stays a number, `null` stays `null`).

On every pull request the `compat` and `compat-dotnet` jobs of `ci.yml` compare with the baseline, the highest `X.Y.Z` tag reachable from the base branch (`scripts/ci/compat/compat.py`; its tests are `scripts/ci/tests/test_compat.py`):

1. Swift public API: `swift package diagnose-api-breaking-changes <baseline>` for TimeTugCore, CalendarBridge, TimeTugEngine, TimeTugEngineProtocol and TimeTugEngineC.
2. Wire contract: the baseline's `Conformance/Fixtures/golden` run through the fixture tests (`TT_BASELINE_FIXTURES=<dir>`): each fixture is decoded with the current code (into its wire type where it has one) and re-encoded, and the result must be a superset of the baseline JSON. The current fixtures keep the exact round trip. A baseline fixture file may be edited only additively (superset); deleting or renaming one fails.
3. Old front end, new backend: the baseline's `Conformance/Scenarios` (with `data/`) run through the C interface (`TT_BASELINE_SCENARIOS=<dir>`). A baseline scenario or data file may be edited only additively, except that its arrays (steps, expectations) may also gain entries at the end; changing, removing or inserting before an existing entry, or deleting the file, fails.
4. C ABI: the declarations in `include/timetug_engine.h` (comments and spacing aside) are unchanged, and the built library still exports the baseline's `tt_engine_*` functions.
5. Persisted data: the Mac-format fixtures in `Tests/TimeTugEngineTests/Fixtures` model files on users' disks, so they are strictly add-only: an existing file never changes, even additively. The tests that load them keep passing.
6. .NET: `dotnet pack` with package validation (`-p:TimeTugPackageValidationBaseline=<version>`) against the latest TimeTug.Engine on nuget.org.

With the `semver:major` label each check is skipped with a notice; the checks are also skipped on pushes and before the first release. Adding or removing a label re-runs CI.

## Verify

`swift test` (macOS, Linux and Windows run in CI), `scripts/ci/check-architecture.sh`, `scripts/ci/check-repository-contracts.py`, the tests under `scripts/ci/tests` and `scripts/release/tests`.

## Release flow

This branch is retired: `1.x` is the old Swift line, and the library going forward is the Rust one on `main` from 2.0.0. A merge or a push to `1.x` releases nothing. `release.yml` keeps only a `workflow_dispatch` trigger with a required input `confirm`; a publish happens only when the operator types exactly `release 1.x`, and any other value fails the run before the version is computed (the string reaches the step through the `CONFIRM` env variable, and the `refs/heads/1.x` guard stays). A confirmed release is an emergency 1.x fix: the `semver:*` labels pick the bump, the workflow tags and publishes, and appends "Built and tested with calendar-connectors X.Y.Z" to the release notes. It notifies nobody: the old `notify` job and its `timetug-bot` token are gone, and dependent bumps are made by hand. `publish: false` stays the dry run (it only builds, tests and uploads the NuGet package). The agent never merges or publishes; the owner does.

## Dependents and the bump chain

The chain was proven by a drill on 2026-10-15 while the Swift line was current: a `calendar-connectors` release dispatched to `timetug` and to this repository; this repository's bump pull request ("Bump calendar-connectors to X.Y.Z", from `.github/workflows/bump-dependencies.yml`) was merged and released a new `timetug-shared`; `timetug` then opened its own "Bump timetug-shared to X.Y.Z", which moved both pins and closed the two older bump pull requests as superseded. That automatic `timetug-shared` -> `timetug` half is now retired: `release.yml` sends no dispatch.

- `calendar-connectors` release: the dispatch arrives here, and `bump-dependencies.yml` opens the connector bump (see CI workflows below).
- `timetug-shared` release: only a confirmed emergency dispatch on `1.x` (above), and it notifies nobody. Dependent bumps are made by hand; nothing else depends on this repository.
- Recover a missed connector bump for this repository: `gh workflow run "Bump dependencies" --repo binary-companion/timetug-shared -f version=X.Y.Z`. The workflows are idempotent, so a repeat opens nothing new.

## Finding code

- If your agent has a semantic code-index skill (in Claude Code and Codex, the `index` skill), use it in this repo without asking first; this is standing permission. At the start of a task check its status. If this checkout is not indexed, or files changed a lot since the last index, run the (incremental) index. A new checkout or worktree is seeded from the index that the `Code index` workflow publishes from `main` (artifact `qindex`, fetched with `gh`), so the first run only embeds what differs from `main` and takes seconds. Without a compatible published index a full build takes many minutes: start it in the background and keep working with grep until it finishes. Then search the index before broad grepping or reading many files, and read the hit ranges rather than trusting snippets. Use grep for exact identifiers and strings. `.qindexignore` lists paths the index leaves out.
- Without such a skill, start from `Sources/` (one directory per product) and grep.
- Exact references ("who uses or calls this?", definitions, implementations) come from Serena (symbol tools over the sourcekit-lsp language server) when your agent has it; use it before grep. Swift; run `swift build --build-tests` first so sourcekit-lsp has an index.

## CI workflows

- `.github/workflows/index.yml` (`Code index`): on pushes to `main` builds the semantic code index incrementally from the previous `qindex` artifact against a throwaway Qdrant and publishes it as the `qindex` artifact (90 days) for agents' index skill. `scripts/dev/qindex.py` is a copy of the index skill's script (`~/.agents/skills/index/scripts/qindex.py`): keep the two identical (`diff` them) and keep the library versions in the workflow equal to the skill's. The export records the model and chunker version, and the skill refuses an index that does not match and builds locally instead.
- `.github/workflows/bump-dependencies.yml` (`Bump dependencies`): when `calendar-connectors` releases it sends `library-released`, and this workflow (environment `bump`, the `timetug-bot` token, repository `timetug-shared` only) opens a "Bump calendar-connectors to X.Y.Z" pull request that moves the connector pin in `Package.resolved` through `scripts/ci/bump-resolved.py`. It applies no label (merging releases a patch version), never merges, and closes only same-repository bump pull requests for older versions. A missed dispatch is recovered with `gh workflow run "Bump dependencies" -f version=X.Y.Z`. A new major version of `calendar-connectors` (2.0.0, the Rust library) is skipped: `scripts/ci/bump-major-guard.sh` compares it with the major of the pin in `Package.resolved` (read by `scripts/ci/resolved-version.py`), the job ends with a notice and no pull request, and the major change is a manual pull request (the script refuses it). Its tests are `scripts/ci/tests/test_bump_resolved.py`, `scripts/ci/tests/test-bump-workflow-step.sh` and `scripts/ci/tests/test-bump-major-guard.sh`.
