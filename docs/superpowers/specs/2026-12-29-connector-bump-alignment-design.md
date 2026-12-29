# Keep connector bumps resolvable

## Intent

A `calendar-connectors` release should produce a `timetug-shared` pull request that can pass CI without hand edits.
Today `bump-cargo-dependency.py` moves only the connector tags. The connectors pin external crates exactly (`=X.Y.Z`),
so once they raise `tokio` or `quick-xml`, Cargo cannot resolve and the bump fails. Nothing reports the failure.

## Goals

- One bump pull request moves the connector tags, every shared exact pin the release raised, `Cargo.lock` and
  `THIRD-PARTY-NOTICES.md`.
- A failed bump is visible without reading the Actions page.

## Non-goals

- No auto-merge, release or label. No source changes for breaking upgrades; CI on the pull request reports them.
- No change to the pinning convention, to `inference-connectors`, or to dependabot.

## Approaches

1. **Extend the bump step (chosen).** Fixes the drift where it happens; more code in one script and workflow.
2. **Drift check only.** Less code, but every bump stays manual.

## Design

`scripts/ci/bump-cargo-dependency.py`:

- Reads the root `Cargo.toml` of the target tag (shallow git fetch into a temporary directory). An option supplies the
  file directly, for tests.
- For each name in both `[workspace.dependencies]` tables that is a registry dependency pinned `=X.Y.Z`: raises the
  shared version to the connector's. Only the version text changes; shared features are kept.
- Refuses, leaving files untouched, when the shared version is higher than the connector's (the two cannot resolve),
  when either side is not an exact `X.Y.Z`, or when the manifest cannot be read. The message names the crate.
- Runs `cargo update -p` for the connector crates and the raised crates. Restores both files on any failure.
- When the connector tag is already current, it stays a no-op.

`.github/workflows/bump-dependencies.yml`:

- After moving the pins, runs `cargo fetch --locked` and `scripts/dev/generate-third-party-notices.py`. The notices go
  in the same commit. A crate with no licence file fails the run.
- On failure, opens an issue "Bump to calendar-connectors X.Y.Z failed" with the run link, or comments on the open one.
  This uses `GITHUB_TOKEN` with `issues: write`, not the bot app's token.

## Tests and docs

- `test_bump_cargo_dependency.py`: raised pins, unchanged pins, refused downgrade, non-exact pin, restore on failure.
- `test-bump-workflow-step.sh`: the new steps and permission.
- `AGENTS.md`: update the two descriptions of the bump script and workflow.

## After merge

Run the workflow once by hand for the latest connector release to catch up from 3.0.2. PR #86 of
`calendar-connectors` is not in 3.0.5; it needs its own later release.
