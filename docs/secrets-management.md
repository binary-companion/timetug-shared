# Secrets and credentials management

This policy covers secrets and credentials used by the `timetug-shared`
project. It does not cover the personal calendar credentials that a user stores
in a host application.

## What is secret

- GitHub Actions secrets and environment secrets, including
  `BUMP_APP_PRIVATE_KEY` in the `bump` environment, `APP_PRIVATE_KEY` in the
  `tracking` environment and any future release signing or publishing secret.
- GitHub App private keys and installation tokens.
- Any OAuth client secret, signing key, password or API token used by a
  workflow or development process.
- Short-lived tokens such as the GitHub token, NuGet trusted-publishing key and
  Sigstore signing material are secrets while valid.

## Storage and access

- Secrets are stored only in GitHub encrypted repository or environment
  secrets and in the repository owner's password manager. They are never
  committed to the repository, written to logs, printed in workflow output or
  passed in pull request comments.
- Release and publishing secrets are scoped to protected GitHub environments
  (`publish`, `bump`) that only the repository owner can approve. Pull request
  workflows have read-only permissions and never receive these secrets.
- Workflows use the automatic `GITHUB_TOKEN` with least-privilege job
  permissions. Release jobs that need an OIDC token request `id-token: write`
  only in the job that uses it.
- NuGet publishing uses short-lived trusted-publishing credentials from GitHub
  OIDC; no long-lived NuGet API key is stored.
- Repository-wide secret scanning and push protection are enabled. `.gitignore`
  excludes local credential files. Contributors must not add credentials to
  source, tests, fixtures or documentation.

## Rotation

- The GitHub App private key is rotated at least every 12 months and immediately
  if it is lost, exposed or a collaborator with access leaves.
- OAuth client secrets and any other long-lived secret are rotated at least
  every 12 months, and immediately after suspected exposure.
- Short-lived tokens are not reused or stored; they expire with the workflow
  run.
- After a rotation, the owner updates the GitHub environment secret, verifies
  the next release or bump workflow run, and revokes the old credential.

## Exposed secret response

1. Revoke or rotate the credential immediately.
2. Remove it from source history if it was committed and notify the
   maintainer; assume it is compromised.
3. Review workflow logs and repository audit logs for misuse.
4. Record the incident and the fix in the security assessment and, if user data
   or release integrity was affected, publish an advisory in
   [security-advisories.md](security-advisories.md).

## Permissions review

Who may access secrets and how escalated repository permissions are reviewed
is defined in [GOVERNANCE.md](../GOVERNANCE.md).
