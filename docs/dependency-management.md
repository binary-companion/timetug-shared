# Dependency management

This document describes how `timetug-shared` selects, obtains, tracks and
updates its dependencies.

## Selection

- New external Rust crates need a clear need and a maintainer decision. The
  crate must be recorded in `deny.toml`, its licence must be allowed, and its
  maintenance and release history are checked before it is added.
- The workspace avoids extra runtime dependencies. The C interface library does
  not link the UniFFI crates. UniFFI is an accepted exception under MPL-2.0 and
  is recorded in `deny.toml` and `docs/licensing.md`.
- Internal dependencies on `calendar-connectors` and `inference-connectors` are
  pinned to released Git tags. They are updated deliberately as one set through
  the bump workflow or by hand.
- The Swift package uses a binary target for the released XCFramework and has no
  external Swift package dependencies. The .NET package contains the managed
  wrapper and native engine without extra NuGet package dependencies.

## Obtaining and locking

- External Cargo crates use exact `=` version pins in `Cargo.toml`; the resolved
  graph and checksums are committed in `Cargo.lock`. CI builds with `--locked`.
- Git dependencies are pinned by release tag and checked by the dependency bump
  workflow.
- The Rust toolchain is pinned in `rust-toolchain.toml`; the .NET SDK is pinned
  in `global.json`; the root Swift manifest declares its tools version.
- GitHub Actions are pinned to full commit SHAs.

## Tracking and checks

- `cargo deny check` runs in CI and checks licences, banned crates, duplicate
  versions, yanked crates and security advisories.
- `.github/workflows/security.yml` runs OSV-Scanner on every pull request, on
  pushes to `main` and weekly. It fails on known vulnerabilities unless a
  reviewed non-exploitable VEX entry is recorded.
- `THIRD-PARTY-NOTICES.md` is generated from the dependency tree with
  `scripts/dev/generate-third-party-notices.py` and checked by
  `scripts/ci/check-third-party-notices.py` in CI.
- Release builds generate a CycloneDX SBOM with a pinned Syft container image.
  The SBOM is attached to the GitHub release and included in the NuGet package.
- Dependabot proposes weekly updates for GitHub Actions and Cargo dependencies.
  It is configured to ignore the project's own Git-pinned crates so it cannot
  propose an unrelated crates.io version.

## Updating

- Dependabot pull requests and manual dependency upgrades go through the normal
  pull request process and required CI checks.
- A dependency update updates `Cargo.lock`, `deny.toml` when needed and
  `THIRD-PARTY-NOTICES.md`. A new copyleft licence is a maintainer decision and
  is not accepted by default.
- Security updates follow the thresholds in
  [vulnerability-management.md](vulnerability-management.md).
