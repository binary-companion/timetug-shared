# Connector Bump Alignment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans. No commits unless the owner asks.

**Goal:** A connector release produces a bump pull request that resolves, with current notices, or an issue saying why not.

**Architecture:** `bump-cargo-dependency.py` raises shared exact pins from the target tag's manifest; the workflow
regenerates notices and reports failures.

**Tech Stack:** Python 3 (`tomllib`), GitHub Actions, bash test harness.

**Spec:** `docs/superpowers/specs/2026-12-29-connector-bump-alignment-design.md`

## Global Constraints

- Pins are never lowered. Any refusal or failure leaves `Cargo.toml` and `Cargo.lock` unchanged.
- The bot app token gets no new permission; issues use `GITHUB_TOKEN` with `issues: write`.

## Review Focus

- A crate locked at several versions (`getrandom`): `cargo update -p` must name `crate@oldversion`.
- Dependency written as a plain string (`x = "=1.0.0"`): raised the same way.
- Hostile version in the payload when reporting a failure: never reaches a title unvalidated.
- Tag manifest unreachable or unparsable: exit 2, files untouched.
- A second failed run for the same version: comments, does not open another issue.

### Task 1: Raise shared pins

**Files:** Modify `scripts/ci/bump-cargo-dependency.py`; test `scripts/ci/tests/test_bump_cargo_dependency.py`.

**Produces:** `--connector-manifest FILE`; otherwise `$GIT` (default `git`) `clone --quiet --depth 1 --branch TAG URL DIR`.

- [ ] Tests: raised pins and `-p tokio@1.54.1`; string form; equal pins untouched; downgrade, non-exact and unreadable
  manifest refused; cargo failure restores. Run `python3 -m unittest discover -s scripts/ci/tests -p 'test_bump*.py'`, expect FAIL.
- [ ] Implement; rerun, expect PASS.

### Task 2: Workflow

**Files:** Modify `.github/workflows/bump-dependencies.yml`, `scripts/ci/tests/test-bump-workflow-step.sh`, `AGENTS.md`.

- [ ] Tests: seven steps; job permissions `contents: read`, `issues: write`; notices and report step behaviour.
- [ ] Add steps "Regenerate the notices" (after the pin, no token) and "Report the failure" (`if: failure()`).
- [ ] Run `PYTHON=<python with PyYAML> scripts/ci/tests/test-bump-workflow-step.sh`, expect `PASS`.

### Task 3: Real run

- [ ] In a temporary copy, bump to 3.0.5, regenerate notices, run `check-third-party-notices.py` and
  `cargo check --workspace --locked`; all pass.
