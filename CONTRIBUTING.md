# Contributing to timetug-shared

Thanks for helping improve the shared TimeTug engine and bindings. Read
[`AGENTS.md`](AGENTS.md) first: it describes the workspace crates, the C and .NET
interfaces, compatibility checks and release rules.

## Build and test

```sh
cargo test --workspace
```

The C smoke tests and concurrency harness are described in the README:

```sh
c-smoke/run.sh
c-harness/run.sh
```

Build the Rust API docs with `cargo doc --no-deps --workspace --open`.

## Pull requests

- Open pull requests against `main`; do not push directly to `main`.
- Keep each pull request focused, and explain the reason for the change.
- Add or update tests for behaviour changes, and keep the C and .NET surfaces in sync.
- Update `docs/api.md` and related documentation when public behaviour changes.
- Do not edit published release tags.
- All required CI checks must pass before merge.

## Developer Certificate of Origin

Every commit must assert that you are legally authorised to make the contribution. Add a
`Signed-off-by` trailer that matches the commit author, for example with:

```sh
git commit --signoff
```

The `DCO` check verifies this on every pull request. Contributions that do not carry the
trailer are rejected until the commits are amended.

## Project policies

Read [`GOVERNANCE.md`](GOVERNANCE.md), [`SECURITY.md`](SECURITY.md),
[`docs/secrets-management.md`](docs/secrets-management.md) and
[`SUPPORT.md`](SUPPORT.md) before you request elevated permissions or change
release, dependency or workflow configuration.

Licensed under the Apache License 2.0. See [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE).
