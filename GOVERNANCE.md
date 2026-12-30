# Governance

`timetug-shared` is maintained by Binary Companion LLC. This document describes
who does what and how access to sensitive project resources is granted.

## Roles and responsibilities

| Role | Who | Responsibilities |
|---|---|---|
| Maintainer and repository owner | Scott O'Bryan, Binary Companion LLC | Reviews and merges changes, approves releases, manages repository settings and access, handles security reports, maintains dependencies and project documentation. |
| Contributors | Anyone who submits a pull request, issue or documentation change | Follows `CONTRIBUTING.md` and the Developer Certificate of Origin, adds tests for behaviour changes, and keeps changes focused. Contributors do not receive merge or secret access by default. |
| Users and security reporters | Anyone who uses the library or reports a problem | Reports defects through GitHub Issues and reports vulnerabilities privately through GitHub Security Advisories or the contact in `SECURITY.md`. |

The repository owner is the only current maintainer. Additional maintainers
may be added when the project has regular contributors who need that
responsibility.

## Decisions and releases

The maintainer makes release and design decisions after public review in
GitHub issues and pull requests. Changes are proposed in pull requests and
must pass CI. Releases are cut only by the release workflow from the default
branch. Published tags are immutable.

## Review before escalated permissions

Access to sensitive resources is granted only after review by the repository
owner:

- A person must first contribute through reviewed pull requests or issues.
- Before receiving write, maintain, admin, environment-secret or release
  permission, the owner confirms the person's identity and contribution history,
  records the reason for the access in a repository issue or private record,
  and grants the smallest permission and shortest duration that the task needs.
- Merge approval, release environment access and secret access are separate
  permissions. Access to one does not imply access to another.
- The owner reviews collaborator access and environment secrets at least every
  12 months and removes access that is no longer needed.
- Access is removed immediately when a collaborator leaves the project, a
  device or credential is lost, or suspicious activity is found.

Direct commits to the protected branch are blocked. Changes need a pull request
and the required checks before merge.

## Non-author approval

This project has a single maintainer, so non-author approval cannot currently be met: the maintainer bypasses
the one-approval ruleset rule to merge their own work. When a second maintainer joins, that bypass will be
removed and non-author approval will be enforced for every change to the primary branch.
