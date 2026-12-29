# Threat model

Last reviewed: 2026-12-29.

## Scope

This threat model covers the `timetug-shared` repository: the Rust crates
(`timetug-core`, `timetug-bridge`, `timetug-engine`, `timetug-engine-protocol`,
`timetug-engine-c`, `timetug-engine-ffi`), the Swift and .NET bindings, the C
interface, persisted state, the build and release pipeline, and the
third-party dependencies shipped in the XCFramework and NuGet package.

## Assets

- Calendar data: events, titles, times, attendees, locations, notes and links.
- Account configuration and any credentials or tokens supplied by a host.
- Persisted engine state and user settings on disk.
- Integrity and authenticity of release artifacts and published packages.
- Build credentials, GitHub Actions secrets and the release environment.
- Source code and the public API and wire protocol.

## Actors

- Calendar users who run a host app such as TimeTug.
- Host applications that embed the engine through Swift, .NET or C.
- Calendar providers and remote inference providers contacted through
  `calendar-connectors` and `inference-connectors` by host transports.
- Contributors, reviewers and the repository maintainer.
- External attackers, malicious dependencies and compromised CI runners.

## Trust boundaries and data flows

1. **Host to engine:** Swift, .NET or C callers cross the FFI boundary and send
   JSON protocol messages. Malformed handles, messages, paths and callbacks are
   untrusted input from the engine's point of view.
2. **Engine to disk:** The engine persists calendar state and settings. Files
   on disk may be read or modified by another process running as the user.
3. **Engine to remote services:** Host transports send requests to calendar and
   configured remote decision providers. The engine must not leak credentials
   in requests or logs.
4. **Build and release:** Pull request code runs without secrets. Release jobs
   run only merged default-branch code and use protected GitHub environments.
5. **Dependency supply chain:** Cargo dependencies, Git dependencies and the
   build toolchain enter the compiled artifacts.

## Threats and mitigations

| Threat | Mitigation |
|---|---|
| Memory-safety bugs at the C or FFI boundary | Rust implementation; workspace lints deny `unsafe` outside carefully reviewed boundary code, `unwrap`, `expect` and `panic`; C smoke tests, C concurrency harness and generated binding checks in CI. |
| Malformed JSON or protocol messages crash or confuse a host | The protocol is a validation boundary; golden fixtures and conformance scenarios cover accepted and rejected messages; compatibility checks keep the wire contract stable. |
| Untrusted calendar content causes command execution or injection | Calendar content stays data. The host owns rendering and network transports. CI and static analysis check for dangerous APIs. |
| Credentials leak through logs or source | Secrets stay in GitHub environments and are never committed. The host supplies credentials to the engine and transports; tests check that sensitive values are not logged. Secret scanning and push protection are enabled. |
| Local attacker reads or alters persisted state | Files are stored under the user's account with normal operating-system permissions. The engine validates input from persisted files; the host is responsible for device security. |
| Malicious or vulnerable dependency enters a release | Exact Cargo pins and `Cargo.lock`; `cargo deny` for licences, bans and advisories; OSV-Scanner and Semgrep CI gates; weekly Dependabot updates; reviewed dependency additions; generated third-party notices. |
| Release artifact is replaced or altered | Releases are built by GitHub Actions from protected branches; the release manifest is signed with Sigstore and includes SHA-256 hashes of the compiled assets. Verification steps are in `docs/release-verification.md`. |
| Build secrets are exposed to untrusted pull request code | Pull requests never receive release secrets; secrets are scoped to protected environments; permissions are least privilege; release jobs run on merged commits only. |
| Release tags or commits are rewritten | Protected branch and tag rulesets; release tags are immutable; the release workflow creates the tag only after the asset exists. |
| A malicious contributor changes code or workflows | DCO sign-off, pull request review, required status checks, CODEOWNERS and branch protection; access review in `GOVERNANCE.md`. |

## Residual risks

- The project has a single maintainer. A second reviewer is needed for
  independent approval on sensitive changes.
- A compromised host app or local administrator can read the user's calendar
  data and credentials.
- The host chooses remote endpoints and transports. The engine relies on the
  host to enforce approved endpoints, TLS and credential isolation.
- Remote calendar and inference providers can see the data the user chooses to
  send to them.
- Automated scanners and static analysis cannot prove the absence of all
  defects. Reports and fixes are processed through `SECURITY.md` and
  `docs/vulnerability-management.md`.

## Review

The maintainer reviews this model after major architecture changes, new
external interfaces, new dependency classes or security incidents.
