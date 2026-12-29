# Security self-assessment

Assessment date: 2026-12-29. Assessor: Scott O'Bryan, Binary Companion LLC.

This is a self-assessment of the `timetug-shared` repository against its own
threat model and the OpenSSF OSPS Baseline. It records what is in place and
what still needs work. It is not an independent audit.

## Scope

The assessment covers the Rust workspace, C, Swift and .NET bindings, the
build and release workflows, dependencies, repository permissions and project
documentation. Calendar provider integrations are implemented in
`calendar-connectors`; remote decision providers are in `inference-connectors`.
Those repositories have their own assessments.

## Method

The maintainer reviewed the repository structure, public interfaces, data
flows, CI workflows, release process, dependency policy, branch rulesets and
security reports process. The review compared the repository with the threats
in `docs/threat-model.md` and the controls in the OpenSSF OSPS Baseline.

## Controls reviewed

- **Access and change control:** MFA on GitHub, least-privilege default
  permissions, protected default branch and release tags, pull requests,
  required CI checks, CODEOWNERS and DCO sign-off.
- **Secure development:** pinned toolchains and exact dependency versions,
  `Cargo.lock`, `cargo deny`, OSV-Scanner, Semgrep, repository contract checks,
  and dependency review.
- **Release integrity:** release workflow restricted to merged default-branch
  code, protected `publish` and `bump` environments, generated SBOMs, SHA-256
  manifest signed with Sigstore keyless signing, immutable tags, and published
  verification instructions.
- **License and notices:** Apache License 2.0, NOTICE, generated third-party
  notices, and checks that the notices travel in the XCFramework and NuGet
  package.
- **Vulnerability handling:** private reporting through GitHub advisories and
  email, coordinated public advisories, VEX process and remediation thresholds.
- **Documentation:** user guide in `README.md` and `docs/api.md`, support and
  governance policies, secrets policy and release verification guide.

## Findings and actions

| Area | Finding | Status and action |
|---|---|---|
| Single-maintainer review | The repository owner is the only collaborator, so independent review is limited. | Accepted residual risk. Add a second trusted maintainer when a regular contributor is available. Branch protection requires pull requests and checks. |
| Release verification | Earlier releases had checksums for the XCFramework but no signed manifest, SBOM or NuGet asset on the GitHub release. | Addressed in this change: SBOMs, NuGet package and a signed `SHA256SUMS` manifest are released together. |
| Dependency scanning | `cargo deny` runs in CI, but there was no explicit OSV or SAST gate with a published policy. | Addressed in this change: OSV-Scanner and Semgrep workflows with documented thresholds. |
| Secrets policy | Secrets were managed operationally but the policy was not written down. | Addressed in `docs/secrets-management.md`. |
| Public vulnerability data and VEX | No public advisory log or VEX document existed. | Added `docs/security-advisories.md`, `docs/vex.md` and `vex.json`. One reviewed VEX statement suppresses the stale, unshipped `basic-toml` lockfile entry RUSTSEC-2026-0374. No vulnerability has been disclosed to date. |
| License | The repository used MIT with the Commons Clause, which is not an OSI-approved open-source license. | Replaced with Apache License 2.0 and a NOTICE file. |
| Third-party notices | Notices are generated and checked, but NOTICE must ship with the new license. | Packaging and checks updated for `NOTICE` and `SBOM.cdx.json`. |

## Open risks

- No independent penetration test or external code audit has been performed.
- The project depends on the security of its host applications, GitHub Actions,
  crates.io, NuGet and the Rust and Apple toolchains.
- The threat model should be reviewed again after adding a new language
  binding, a new network transport or a new privileged workflow.

## Review cadence

The maintainer reviews this assessment at least every 12 months, after a
security incident or before a major release with a new external interface.
