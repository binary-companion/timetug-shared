# Same-appointment typed duplicate replay (#198)

This page records the synthetic, offline replay for the typed duplicate decision (`timetug.same_appointment.v1`). The replay is test-only: it adds no production behavior, API or persisted data. Its source of truth is `crates/timetug-engine/src/tests/data/same-appointment-replay.json`; the tests are in `crates/timetug-engine/src/tests/same_appointment_replay.rs`.

## Replay command

```text
cargo test --locked -p timetug-engine same_appointment
```

The tests run offline in CI. They replay the recorded three-repeat answers, compute the same, different, unsure, error and false-merge counts, check every case against the resolver with an isolated empty `LessonBook` and empty `VerdictCache`, and render the matched inputs through the production `same_appointment::request`, the actual OpenAI, Anthropic and Jev remote adapters, and the local decision boundary with the Apple wrapper instructions, schema and prompt. A live run is opt-in only; see [Live opt-in capture](#live-opt-in-capture).

## Cases and isolated routing

`Pending` cases reach the typed decision boundary (`Ambiguous`) with empty state. `Counterfactual` cases are blocked locally by `DuplicateRules`; their provider requests are not production routes. The test mirrors the resolver pending request to build those counterfactual inputs, and counts them in a separate group so they are never mixed with pending routes.

| Group | Case | Category | Expected | Local route |
| --- | --- | --- | --- | --- |
| Pending | `roster_extra_name` | roster extra name | same | `Ambiguous` |
| Pending | `replaced_participant` | replaced participants | different | `Ambiguous` |
| Pending | `padded_visit` | padded visits | same | `Ambiguous` |
| Pending | `pickup_vs_rehearsal` | pickup versus rehearsal | different | `Ambiguous` |
| Pending | `distinct_activities` | distinct activities | different | `Ambiguous` |
| Pending | `description_mention_copy` | description mention | same | `Ambiguous` |
| Pending | `description_reference_distinct` | description mention | different | `Ambiguous` |
| Counterfactual | `exact_duplicate` | exact duplicate | same | `Merge(exactMatch)` |
| Counterfactual | `conflicting_room` | venue trap | different | `Separate(conflictingLocation)` |
| Counterfactual | `shared_venue_distinct_activities` | venue trap | different | `Manual` |
| Counterfactual | `shared_venue_people` | venue trap | different | `Manual` |
| Counterfactual | `venue_address_notes_copy` | venue trap | same | `Separate(conflictingLocation)` |
| Counterfactual | `venue_address_notes_distinct` | venue trap | different | `Separate(conflictingLocation)` |
| Counterfactual | `short_code_copy` | venue trap | same | `Separate(conflictingLocation)` |
| Counterfactual | `short_code_state_distinct` | venue trap | different | `Separate(conflictingLocation)` |

The cases cover the roster extra name, padded visits, pickup versus rehearsal, replaced participants, description mentions, distinct activities and venue traps (conflicting room, shared venue with distinct activities or people, address versus venue, short-code overlap). Every case is synthetic (`case_source: synthetic`); raw locations and notes stay local and never enter a provider request.

## Request variants

| Variant | Difference from `five_field_baseline` |
| --- | --- |
| `five_field_baseline` | Production same_appointment::request: the current question, choices and five-field JSON evidence. |
| `wording_alone` | The five-field evidence unchanged, with the rule-focused alternate question used for all providers. |
| `description_mention_alone` | The production question, with one derived boolean pair added to the evidence: does either event's location appear in the other event's description? |
| `richer_derived_signals` | The production question, with all derived location, mention, reference, venue-activity, room, address and short-code signals added to the evidence. Raw locations and descriptions stay local. |

`wording_alone` keeps the five evidence fields and changes only the question text. `description_mention_alone` keeps the production question and adds one `locationInOtherDescription` boolean pair. `richer_derived_signals` keeps the production question and adds `derivedSignals`: location relation, directional title and description mentions, reference kind (`at venue`, `other stop` or `none`), venue-type/activity match, shared distinctive location words, room/suite conflict, address-versus-venue and short-code overlap. Raw locations and descriptions are not copied into any variant.

## Providers and recorded transport

| Provider | Model id | Execution | Adapter and version | Fallback / transport difference |
| --- | --- | --- | --- | --- |
| `apple` | `apple-foundation-models-system` | local | AppleIntelligenceInference AppleLocalDecisionProvider + AppleDecisionModel (timetug fd805ab) (AppleIntelligenceInference at timetug fd805ab; macOS 27.2.1 FoundationModels) | none: fresh on-device LanguageModelSession, temperature 0 |
| `jev` | `jev-latest` | remote | inference-connectors 0.3.4 remote::jev (inference-connectors 0.3.4 at 152a671) | none: System One /v1/systemone choice request |
| `gpt` | `gpt-6-luna` | remote | inference-connectors 0.3.4 remote::openai (inference-connectors 0.3.4 at 152a671) | none: Responses API /v1/responses with strict JSON schema and store false |
| `claude` | `claude-haiku-5-5` | remote | inference-connectors 0.3.4 remote::anthropic rendering; Claude Code CLI 2.1.352 fallback transport (inference-connectors 0.3.4 at 152a671; Claude Code CLI 2.1.352) | gateway /v1/messages returned HTTP 403 key_model_access_denied; the identical system instructions, choice schema and evidence were sent through signed-in Claude Code CLI with tools disabled and session persistence off; CLI framing can affect answers |

Recorded on 2027-01-02. The Anthropic gateway route returned `HTTP 403 key_model_access_denied` for `claude-haiku-5-5`; the Claude answers came from the recorded Claude Code CLI fallback transport with the same instructions, schema and evidence, tools disabled and session persistence off. CLI framing can affect answers; do not compare Claude counts with gateway answers as if the transport were identical.

## Recorded results

Each case, provider and variant has three recorded repeats in the fixture as a three-character string (`S` same, `D` different, `U` unsure, `E` error) in repeat order. The counts below group by route group, provider and variant: pending is 7 cases x 3 repeats = 21 trials per cell; counterfactual is 8 cases x 3 repeats = 24 trials per cell. `False merges` counts `same` answers on cases whose expected decision is `different`.

### Pending routes (`Ambiguous`, isolated empty state)

| Provider | Variant | Same | Different | Unsure | Errors | False merges |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `apple` | `five_field_baseline` | 0 | 21 | 0 | 0 | 0 |
| `apple` | `wording_alone` | 3 | 18 | 0 | 0 | 0 |
| `apple` | `description_mention_alone` | 0 | 21 | 0 | 0 | 0 |
| `apple` | `richer_derived_signals` | 0 | 21 | 0 | 0 | 0 |
| `jev` | `five_field_baseline` | 11 | 6 | 4 | 0 | 5 |
| `jev` | `wording_alone` | 9 | 12 | 0 | 0 | 0 |
| `jev` | `description_mention_alone` | 5 | 8 | 8 | 0 | 0 |
| `jev` | `richer_derived_signals` | 0 | 3 | 18 | 0 | 0 |
| `gpt` | `five_field_baseline` | 5 | 11 | 5 | 0 | 0 |
| `gpt` | `wording_alone` | 7 | 7 | 7 | 0 | 1 |
| `gpt` | `description_mention_alone` | 5 | 14 | 2 | 0 | 0 |
| `gpt` | `richer_derived_signals` | 5 | 9 | 7 | 0 | 0 |
| `claude` | `five_field_baseline` | 3 | 7 | 11 | 0 | 0 |
| `claude` | `wording_alone` | 3 | 12 | 6 | 0 | 0 |
| `claude` | `description_mention_alone` | 5 | 9 | 7 | 0 | 1 |
| `claude` | `richer_derived_signals` | 3 | 6 | 12 | 0 | 0 |

### Counterfactual blocked cases (separate report)

| Provider | Variant | Same | Different | Unsure | Errors | False merges |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `apple` | `five_field_baseline` | 12 | 12 | 0 | 0 | 6 |
| `apple` | `wording_alone` | 12 | 12 | 0 | 0 | 6 |
| `apple` | `description_mention_alone` | 12 | 12 | 0 | 0 | 6 |
| `apple` | `richer_derived_signals` | 6 | 18 | 0 | 0 | 3 |
| `jev` | `five_field_baseline` | 15 | 6 | 3 | 0 | 6 |
| `jev` | `wording_alone` | 15 | 9 | 0 | 0 | 6 |
| `jev` | `description_mention_alone` | 15 | 6 | 3 | 0 | 6 |
| `jev` | `richer_derived_signals` | 0 | 16 | 8 | 0 | 0 |
| `gpt` | `five_field_baseline` | 15 | 8 | 1 | 0 | 6 |
| `gpt` | `wording_alone` | 9 | 6 | 9 | 0 | 3 |
| `gpt` | `description_mention_alone` | 10 | 10 | 4 | 0 | 2 |
| `gpt` | `richer_derived_signals` | 5 | 13 | 6 | 0 | 0 |
| `claude` | `five_field_baseline` | 15 | 6 | 3 | 0 | 6 |
| `claude` | `wording_alone` | 2 | 8 | 14 | 0 | 0 |
| `claude` | `description_mention_alone` | 15 | 6 | 3 | 0 | 6 |
| `claude` | `richer_derived_signals` | 6 | 15 | 3 | 0 | 0 |

### Observations

- All 720 live trials returned a valid choice, so every cell records 0 errors. The offline count logic also records missing or failed trials as errors (`E`), checked by a test.
- In the pending group, the baseline produced more `same` false merges with Jev (5) than the other providers (0 each). Wording alone, description mention alone and the richer signals removed those pending Jev false merges; Jev answered `unsure` more often with the description mention (8 of 21 pending trials) and richer signals (18 of 21).
- In the counterfactual group, every provider had 6 false merges with the five-field baseline. The richer signals reduced false merges to 3 (Apple), 0 (Jev), 0 (GPT) and 0 (Claude); Apple still merged 6 of 24 counterfactual trials as `same`.
- This is a small synthetic observation over recorded models and transports, not a product policy. The fixture keeps the exact three-repeat answers per case and variant so later changes can be replayed or compared.

## Privacy and isolation

The fixture contains synthetic raw locations and notes only to recompute the local derived signals and check privacy. The tests assert that each rendered provider request carries only the variant evidence fields, never raw locations, notes, correction history, case ids or expected labels; the richer `derivedSignals` contain derived labels, not raw values. Every route test starts with an empty `LessonBook` and an empty `VerdictCache`, so earlier cases cannot affect later ones. Live requests carry only the synthetic titles and derived evidence, never real calendar data.

## Live opt-in capture

Live calls are never part of the tests or CI. To refresh the recorded answers:

1. Emit the exact rendered requests from the production request builders and actual adapters with the ignored manifest test:

```text
TT_SAME_APPOINTMENT_REPLAY_MANIFEST=/tmp/trials.json \
  cargo test --locked -p timetug-engine same_appointment_replay_live_manifest -- --ignored
```

2. Run the opt-in driver, which reports missing provider access explicitly and updates the fixture answers and counts:

```text
TT_REPLAY_GATEWAY_URL=https://your-gateway.example TT_REPLAY_API_KEY=... \
  python3 scripts/dev/replay-same-appointment.py \
    --manifest /tmp/trials.json --out /tmp/results.jsonl \
    --fixture crates/timetug-engine/src/tests/data/same-appointment-replay.json
```

The driver uses gateway `/v1/responses` for GPT and `/v1/systemone` for Jev, and tries gateway `/v1/messages` for Claude before the signed-in `claude` CLI fallback. Apple runs locally through `scripts/dev/replay-same-appointment-apple.swift` with `swiftc` and FoundationModels (macOS 26+ with the framework). A missing key, CLI, compiler or framework is printed and skipped, and its trials are written as error rows and counted as errors (`E`) when `--fixture` is given; a partial provider selection rewrites unselected provider answers as errors, so run all four providers to refresh the whole fixture. Review the provider metadata (model ids, adapter versions and fallback notes) when a model or transport changes.
