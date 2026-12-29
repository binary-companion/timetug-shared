# Vulnerability Exploitability eXchange (VEX)

The machine-readable VEX document is [vex.json](../vex.json). It uses the
OpenVEX format.

A VEX statement is added only when a scanner reports a vulnerability in a
dependency that does not affect `timetug-shared`, for example because the
vulnerable code is not compiled into any released library, the affected feature
is disabled, or the vulnerable path is not reachable. A maintainer reviews the
claim, records the product and vulnerability identifiers, the status
(`not_affected`, `affected` or `fixed`), the justification and any mitigation,
and updates `vex.json` and this page in the same pull request.

## Current statements

As of 2026-12-29 there is one reviewed statement:

| Vulnerability | Product | Status | Reason |
|---|---|---|---|
| [RUSTSEC-2026-0374](https://osv.dev/vulnerability/RUSTSEC-2026-0374) | `timetug-shared` | `not_affected` | `basic-toml` 0.1.10 is a stale `Cargo.lock` entry and is not in the current dependency graph (`cargo tree --locked --target all -i basic-toml` finds no package). It is not built or shipped. The review ignore is in [`osv-scanner.toml`](../osv-scanner.toml). |

When a statement is added, record it here with the vulnerability identifier,
the affected product and version, the status and a short reason. Remove or
update the statement when the dependency is upgraded or the finding is fixed.
