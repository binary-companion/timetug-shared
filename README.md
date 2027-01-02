# timetug-shared

[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/binary-companion/timetug-shared/badge)](https://scorecard.dev/viewer/?uri=github.com/binary-companion/timetug-shared)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/19024/baseline)](https://www.bestpractices.dev/projects/19024)
[![OSPS Baseline](https://github.com/binary-companion/timetug-shared/actions/workflows/osps-baseline.yml/badge.svg?branch=main)](https://github.com/binary-companion/timetug-shared/actions/workflows/osps-baseline.yml)

The platform-neutral logic of [TimeTug](https://github.com/binary-companion/timetug), as a Rust workspace on top of [calendar-connectors](https://github.com/binary-companion/calendar-connectors): the calendar store, duplicate resolution, takeover scheduling, agenda and widget snapshot (`timetug-core`, `timetug-bridge`), and the engine (`timetug-engine`, `timetug-engine-protocol`) behind a small C interface (`timetug-engine-c`, `include/timetug_engine.h`). It builds and is tested on macOS, Linux, Windows x64 and Windows ARM64.

`main` is the current Rust 2.x release line. The Rust rewrite was developed on `v2` and became the stable line with `2.0.0`; see the [Rust port notes](docs/history/rust-port/README.md) for the migration history. The original Swift engine remains on the retired `1.x` branch. It is distinct from `TimeTugKit`, the Swift wrapper for the Rust engine.
## Documentation

The [architecture](docs/architecture.md) describes the components, actors, data flow and trust boundaries. The [API reference](docs/api.md) covers the Rust crates, the engine and its JSON protocol, the C interface, and C# on Windows (with a complete example). See [the bindings guide](docs/bindings.md#the-swift-package-timetugkit) for the current Swift package. Build the Rust API docs with `cargo doc --no-deps --workspace --open`.

Project policies and engineering records: [architecture](docs/architecture.md), [typed duplicate replay](docs/same-appointment-replay.md), [support](SUPPORT.md), [governance](GOVERNANCE.md), [security policy](SECURITY.md), [threat model](docs/threat-model.md), [security assessment](docs/security-assessment.md), [dependency management](docs/dependency-management.md), [vulnerability management](docs/vulnerability-management.md), [release verification](docs/release-verification.md), [secrets management](docs/secrets-management.md), [security advisories](docs/security-advisories.md), [VEX](docs/vex.md), [changelog](CHANGELOG.md) and [licensing](docs/licensing.md).

## Use

- **Mac (Swift):** Add this repository as a SwiftPM dependency at a 2.x release tag and import `TimeTugKit` (macOS 14+, also iOS 17+). The [package manifest](Package.swift) exposes a Swift wrapper over UniFFI-generated bindings to the Rust engine. At release tags, it downloads the checksummed `TimeTugEngineFFI` XCFramework from the GitHub release. For a local checkout, build the XCFramework with [`scripts/dev/build-xcframework.sh`](scripts/dev/build-xcframework.sh).
- **Windows (.NET):** Use the [`TimeTug.Engine` NuGet package](https://www.nuget.org/packages/TimeTug.Engine). It contains the managed wrapper from [`dotnet/TimeTug.Engine`](dotnet/TimeTug.Engine) and one native `TimeTugEngineC.dll` per architecture (Windows x64 and ARM64, [at most 8 MB each](docs/history/rust-port/size.md)).
- **C:** Build `TimeTugEngineC.dll`, `libTimeTugEngineC.dylib` or `libTimeTugEngineC.so` with `cargo build --release -p timetug-engine-c` (`target/release`). The four functions (`tt_engine_create`, `tt_engine_send`, `tt_engine_reply` and `tt_engine_destroy`) are declared in [`include/timetug_engine.h`](include/timetug_engine.h) and speak the JSON contract, which stayed at wire version 1 across the rewrite. See [`Conformance/Fixtures/golden`](Conformance/Fixtures/golden) for golden examples and [`Conformance/Scenarios`](Conformance/Scenarios) for end-to-end scripts.

Core never reads the clock: callers pass `now`.
```sh
cargo test --workspace            # the whole suite
c-smoke/run.sh                    # the C header against the built library
c-harness/run.sh                  # the C concurrency harness
```

## Releases

On `main`, the [Release workflow](.github/workflows/release.yml) skips publication on docs-only pushes. Other pushes can publish the next `X.Y.Z` tag and GitHub release, with the Swift XCFramework and Windows NuGet package at the same version. The highest `semver:major`, `semver:minor` or `semver:patch` label on merged pull requests since the last release chooses the bump; patch is the default. Within a major version a release must work in an existing front end unchanged; see the [compatibility checks](AGENTS.md#backward-compatibility). Release notes record the `calendar-connectors` version used to build and test the code. Published tags are immutable.

A new stable release notifies `timetug`, which opens a pull request to take the new version. A `calendar-connectors` release opens a [dependency bump pull request](.github/workflows/bump-dependencies.yml) here; see [`AGENTS.md`](AGENTS.md) for the chain and how to recover a missed dispatch.

The retired `1.x` branch never releases on a push. An emergency 1.x release requires a deliberate manual `Release` dispatch on `1.x` with publishing enabled and the exact confirmation `release 1.x`. It does not notify dependents; any bump pull requests are opened by hand. Before the 2.0.0 cutover, the `v2` branch was used for manually dispatched Rust prereleases such as `2.0.0-alpha.1`, which also did not notify dependents.

## License

Apache License 2.0. See [LICENSE](LICENSE). Redistributions must keep the attribution notice in [NOTICE](NOTICE). The Swift XCFramework and the Android bindings library link UniFFI (MPL-2.0); the third-party licences and notices are in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md), and [docs/licensing.md](docs/licensing.md) says what they require and where each requirement is met.
