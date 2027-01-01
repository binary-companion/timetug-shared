# Golden vectors

The Rust tests replay these vectors as a permanent regression suite. The frozen
reference cases were exported from the Swift library at baseline tag `1.8.1`
with `Sources/VectorExporter/`. The last dual-language commit,
`268d3cddf07316dd2854d1fa2601a2db25d3b04e`, preserves the exporter and is recorded
in the [archived Rust port notes](../docs/history/rust-port/README.md).

Keep the exported cases and their expected answers unchanged. Investigate any
mismatch before deciding it is intentional. Record an intentional behaviour
change in the Rust implementation and add new, hand-written vector cases with
the intended answers, exercised by the Rust replay tests. Never regenerate the
Swift exports or rewrite their expectations to make Rust pass.

## Format

Every file is one JSON document:

```json
{ "schema": 1, "area": "dedup/pair-decisions", "baseline": "1.8.1",
  "cases": [ { "name": "hand-exact-match-other-calendar", "input": { }, "expected": { } } ] }
```

- `area` is the path of the file under `vectors/` without `.json`. Case names are unique within a file; in the original Swift exports, hand-written cases come first (`hand-...`), then generated ones (`generated-...`).
- Instants are integer Unix milliseconds, zones are IANA identifiers, durations are seconds. The two exceptions are named in `wire/dates.json` (a `Double` of seconds, because the wire code takes a `Date`) and in the ledger JSON of `takeover/ledger.json` (Swift's default `Date` coding, seconds since 2001-01-01, because that is the persisted format).
- Generated cases come from the fixed-seed `LCG` of `Sources/VectorExporter/LCG.swift` (`state = state &* 6364136223846793005 &+ 1442695040888963407`, returning `state >> 33`); each area's seed is a constant at the use site.
- Files are written by `JSONSerialization` with `.prettyPrinted` and `.sortedKeys`. A `Double` is written with 17 significant digits; read it with a correct parser.
- The shape of `input` and `expected` of every area is documented in a comment at the top of the area's exporter file (`Text.swift`, `Dedup.swift`, `Takeover.swift`, `Agenda.swift`, `Wire.swift`, `Inference.swift`). The event shape that several areas share (`EventSpec`) is documented in `EventSpec.swift`. The Rust replay tests follow those comments.
- No real calendar content is used. Titles, places, e-mail addresses and links come from small fixed pools in the exporter (placeholders such as `x.com` addresses).

## Files

| File | Cases | Swift entry points |
|---|---|---|
| `text/fold.json` | 2,086 | `DuplicateRules.normalize` |
| `text/case-compare.json` | 1,410 | `String.caseInsensitiveCompare(_:) == .orderedSame` |
| `text/dedup-key.json` | 101 | `TimeTugCalendarEvent.contentKey` |
| `dedup/pair-decisions.json` | 640 baseline + 14 hand-written | `DuplicateRules.isCandidate`, `isManualCandidate`, `withinTimeGate`, `decide`, `detailScore`, `detailSummary` |
| `dedup/resolutions.json` | 310 baseline + 5 hand-written | `DuplicateResolver.resolve` with `LessonBook` and `VerdictCache` |
| `takeover/scheduler.json` | 410 | `Scheduler.next`, `TakeoverPolicy.qualifies` |
| `takeover/ledger.json` | 151 | `TakeoverLedger` operations and Codable form, `TakeoverGuard.evaluate` |
| `agenda/day-agenda.json` | 320 | `DayAgenda.make` |
| `widget/snapshot.json` | 370 | `WidgetSnapshot.make`, `isStale`, `WidgetTimeline.changeDates`, `nextUp`, `today`, `visibleToday` |
| `wire/dates.json` | 413 | `WireDates.string`, `WireDates.date` |
| `inference/prompts.json` | 150 | `PromptBuilder.prompt`, `JudgmentInput.cacheKey`, the answer parsing of `TextGeneratorAdjudicator.judge` |

## When to re-check the vectors

Re-check by hand when any of these changes:

- [ ] The `jiff` version (its zone database must still give the answers in the vectors).
- [ ] A new zone rule or zone-dependent behaviour: add a new, hand-written vector case for it.

Investigate every diff in `zones/*`, `ical/timezones`, `core/url-accept` and `text/*`; never accept one blindly.

## Not covered

- The ledger's size cap is covered by one case (`takeover/ledger.json`, `cap-2100-events-fired-then-pruned`); the retention window by `hand-prune-retention`. The cap on lessons and verdict entries (`LessonBook.maxLessons`, `VerdictCache.maxEntries`) is covered by the Swift tests only.
- `TextGeneratorAdjudicator`'s deadline and request cap (`maxRequests`) are not exported; only the one-word answer parsing is.
