# Security policy

## Reporting a vulnerability
Please report vulnerabilities privately using GitHub's "Report a vulnerability" button on the
[Security tab](https://github.com/binary-companion/timetug-shared/security/advisories/new) (private advisories).
If you cannot use GitHub, email [sobryan@binarycompanion.com](mailto:sobryan@binarycompanion.com).
Do not open a public issue for security problems. You can expect an acknowledgement within a few days.

## In scope
- Handling of calendar data (events, attendees, locations, notes), including anything written to logs or disk
- The release process and build scripts in this repository

## Supported versions
Only the latest release receives security fixes. Support begins at release and ends when a newer release is published, or 12 months after publication if no newer release exists; see [SUPPORT.md](SUPPORT.md).

## Public advisories
When a vulnerability is confirmed, we publish an advisory with affected versions, impact and fixed versions in [docs/security-advisories.md](docs/security-advisories.md) and in GitHub Security Advisories. We also request a CVE where appropriate. The current public advisory log records that no vulnerability has been disclosed to date. Reports that a scanner raises but that do not affect this project are recorded in [docs/vex.md](docs/vex.md) and [vex.json](vex.json).

## Secret handling and permissions
Secrets live only in GitHub Actions environments and repository secrets, never in source, logs or pull requests. [docs/secrets-management.md](docs/secrets-management.md) defines storage, access, rotation and incident handling. [GOVERNANCE.md](GOVERNANCE.md) defines roles and the review required before a collaborator receives elevated permissions.

## Release integrity
[docs/release-verification.md](docs/release-verification.md) explains how to verify release hashes, Sigstore signatures and the expected release workflow identity.

## Bounty
timetug-shared is a volunteer project; there is no bug bounty.
