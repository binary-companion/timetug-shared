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

## Production evidence decision (#200)

The production typed request keeps the five-field baseline evidence: `titleA`, `titleB`, `startOffsetMinutes`, `endOffsetMinutes` and `overlapMinutes`. No prompt or evidence change was adopted.

The matched evaluation recorded on #200 compared baseline, flags and contextual evidence on 24 uncertain pairs, three repeats per format. Cells are genuine merges / false merges:

| Provider | Baseline | Flags | Contextual |
| --- | ---: | ---: | ---: |
| `apple` | 18 / 9 | 15 / 6 | 27 / 9 |
| `gpt` | 42 / 18 | 26 / 12 | 30 / 12 |
| `jev` | 42 / 21 | 27 / 15 | 26 / 12 |
| `claude` | 40 / 22 | 29 / 18 | 23 / 16 |

The separation controls recorded false merges per 6 matched controls: Apple 0, 0, 0; GPT 3, 3, 0; Jev 3, 2, 0; Claude 3, 3, 2 (baseline, flags, contextual).

- Apple contextual recovered 9 more genuine merges on the saved set with the same total false merges (27 / 9 against 18 / 9), but the errors moved: it merged two distinct pairs the baseline kept apart. On the fresh cases it scored 24 / 60 genuine merges and 15 / 60 false merges. It remains only a candidate and was not adopted.
- GPT, Jev and Claude baseline had the most genuine merges. Added evidence reduced genuine merges and, for Jev and Claude, reduced false merges at a higher cost. No format was adopted for them.
- Remaining misses: copies whose titles differ, such as `Swim lesson` / `Swimming`, and venue/address pairs with a note, stay manual or separate under the local rules (#197, #199). The typed question sees only titles and timing, so description mentions and location relationships are not considered.

The unchanged baseline keeps these verified bounds:

- Evidence bounds: both titles are cut to 256 bytes on a UTF-8 boundary; one evidence item is at most 3328 bytes after JSON escaping (`byte_limits_hold_for_both_titles_even_after_json_escaping`).
- Consent and locality: only an available, on-device provider that supports `timetug.same_appointment.v1` and has inference on gets a request; remote, unavailable, unsupported or switched-off providers get no evidence and no legacy fallback (`opt_in_never_falls_back_or_builds_when_ineligible`, `ineligible_typed_modes_send_no_request_and_never_fall_back_to_legacy`).
- Untrusted text: the question tells the model to treat evidence as untrusted data. Titles stay JSON-encoded values; raw locations, notes, attendee names, calendar titles and lesson history never enter the request (`only_titles_and_relative_times_cross_the_boundary_as_data`).
- Cache identity: the typed cache identity hashes the question, choices and evidence field names, so changing any of them misses old verdicts, and a changed evidence value misses as well (`the_cache_identity_is_derived_from_the_question_choices_and_evidence_fields_the_request_really_carries`, `a_changed_title_evidence_value_misses_the_cache_and_unchanged_input_reuses_it`). `REVISION` must be bumped by hand for a meaning change the bytes cannot see. If derived signals are ever adopted, derive them from the same bounded text used in the cache key or include every derived value in the key, and bump the revision for changed field meanings.

## Correction behavior across routes (#201)

Core applies exact corrections before model selection on both routes. `DuplicateResolver` checks `LessonBook::decision` for every eligible pair before rules, pending requests or cached verdicts, in either input order and with inference on or off. A recorded Same lesson merges the pair as `UserConfirmed`; a recorded Different lesson keeps the cards separate with reciprocal manual merge candidates and blocks any model merge. A cached opposite verdict cannot change either outcome. The regression test is `exact_corrections_decide_before_cached_verdicts_for_legacy_and_typed_routes`.

For similar future pairs, where no lesson matches the pair exactly, the routes differ on purpose:

- **Legacy request:** `AdjudicationRequest.lessons` carries up to five lessons from `LessonBook::relevant` (lessons with shared title words or the same pair of calendars). The host text generator prompt includes their normalized titles, detail summaries (`bare`, `location+notes`, ...) and decisions. Each lesson copy keeps no raw location, notes, attendee name or description. The legacy cache key includes these corrections.
- **Typed request:** `same_appointment::request` sends only `titleA`, `titleB`, `startOffsetMinutes`, `endOffsetMinutes` and `overlapMinutes`. It never sends lesson history, lesson titles, details summaries, locations, notes, attendee names or calendar titles. A similar future pair therefore gets no lesson context from a typed model. The rule applies equally to an eligible on-device provider and to a remote provider that the runtime registry has selected with consent; ineligible providers get no evidence and no legacy fallback. The privacy routing test is `relevant_lessons_change_the_shared_store_key_but_never_the_typed_evidence_or_identity`.

Cache identity is shared through Core's bounded judgment key. The store request id is `JudgmentInput::cache_key(engine_id)`, which hashes the bounded event projection, relevant corrections, offsets and conflict flag with the route's engine id. A changed relevant lesson, event detail or evidence value therefore produces a new request id for both routes, so a stale verdict is not reused; touching a lesson's `lastUsed` timestamp does not change it. The typed engine id additionally hashes the decision name and version, `REVISION`, the definition fingerprint, provider and model, and does not depend on lessons. Exact lesson pairs decide before any cache lookup (`similar_future_pairs_get_the_relevant_lesson_and_its_change_misses_the_cache`).

Forgetting corrections (`dedup.forget` / `EngineCommand::ForgetCorrections`) clears both lessons and cached verdicts for both routes and asks again. The typed worker test `exact_lessons_override_typed_decisions_and_forgetting_clears_lesson_and_verdict` covers an exact Same lesson without a request, forgetting and re-asking, and an exact Different lesson winning over a cached Same verdict.

**Decision:** keep this behavior. Exact corrections stay local for both routes; legacy prompts keep relevant lessons; typed requests keep the five-field evidence and omit lesson history, including for remote providers with consent. No production behavior, API, prompt, evidence or persisted format changes. A separate implementation issue is not needed because the difference is intended and safe; sending lesson history to a typed provider would need its own privacy and consent decision.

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
