# compaction-actual-tokens

Synthetic corpus for Issue #1275: compaction anchored on the provider's own
prompt-token count, with a two-stage hysteresis that keeps the prompt prefix
cache intact. It is not a bench measurement and contains no task text, model
output, generated code, or run record from any bench or smoke run.

## Origin

Each row in `fixtures/events.jsonl` states a rule that
`tests/compaction_actual_tokens.rs` and the leaf unit tests in
`src/minimal_loop/compact/budget_tracker.rs` and
`src/sensitive_data/fixed_identifiers.rs` fix. **The numbers in these rows are
illustrative examples, not recorded runs.** The token counts depend on the
temporary workspace root length and on the provider's own report, so the file
marks every numeric row `"numbers":"illustrative"` and the test that reads it
asserts the rules, not the numbers. `tests/corpus_regression.rs` reads these
files only by literal string matching (`fixture_contains` and `fixture_ordered`);
the behavior itself is owned by the Rust tests, which run a scripted mock
`ChatClient` in a temporary workspace. No model, key, or provider is used by
either place.

## What the rows pin

- `actual-usage-triggers-and-recalibrates`: a reported count at or above
  `context_budget` triggers compaction even when the message text is far below
  `context_budget * 4`. The event names `actual_usage`. The next turn does not
  re-trigger on the stale anchor, and the requests after the pass are each the
  prior request plus new messages (append-only), never a rewrite.
- `stage-one-clears-reasoning-without-removing-groups`: when clearing the stale
  plain `reasoning.text` carries already brings the projection under budget,
  `removed_groups` is 0 and every tool-call group survives.
- `encrypted-reasoning-skips-stage-one`: a `reasoning.encrypted` block disables
  the whole sweep, so `compacted_blocks` is 0 and only group removal runs.
- `overhead-at-budget-keeps-character-behaviour`: when the fixed overhead
  (tool schemas plus the system prompt) reaches the budget, the token trigger is
  off and no `compaction_applied` is written; the run behaves as before.
- `character-rule-still-fires-when-usage-under-reports`: a provider that reports
  a low or absent count still compacts when the character total crosses
  `context_budget * 4`, and the event names `character_budget`.
- `fallback-estimate-fires-without-an-anchor`: with no reported count the estimate
  is the projection; an over-budget estimate fires and the event names
  `fallback_estimate`.
- `over-budget-event-keeps-its-meaning`: `compaction_over_budget` keeps its three
  keys and its meaning; a token overage with nothing removable is reported by
  `compaction_applied` with `over_budget: true`.
- `pinned-user-over-budget-reports-without-removal`: a pinned user message that
  alone exceeds the budget removes nothing and reports `over_budget`.
- `protected-evidence-kept-when-it-cannot-get-under-budget`: token-driven removal
  of protected evidence happens only when it can bring the projection under
  budget; otherwise it is kept and `over_budget` is reported.
- `compaction-applied-keys`: `compaction_applied` carries exactly the eight root
  keys `trigger_basis`, `projected_prompt_tokens`, `projected_after_tokens`,
  `context_budget`, `low_watermark_tokens`, `compacted_blocks`, `removed_groups`,
  and `over_budget`.
- `trigger-basis-words`: `trigger_basis` is one of three closed words.
- `fallback-after-transient-feedback-pop-and-reset`: the projection is the anchor
  plus the signed change since the anchored request, so a fresh retry, a stage
  reset, a popped reply, the XML fallback, and a missing or zero count (which
  drops the anchor) never drift it.
- `budget-zero-and-one-behave-as-character-path`: budgets of 0 and 1 do not
  underflow or loop; the token trigger is off and the character path is the same
  as before.

## Event contract

`compaction_applied` is emitted only when the fixed overhead is below
`context_budget` and either a pass removed something or the token projection is
still at or above the budget. Its root keys are numbers, booleans, and one closed
word:

| Key | Value |
|---|---|
| `trigger_basis` | `actual_usage`, `fallback_estimate`, or `character_budget` |
| `projected_prompt_tokens` | the projection that decided the pass |
| `projected_after_tokens` | the projection after the pass |
| `context_budget` | the configured budget |
| `low_watermark_tokens` | the Stage 2 target |
| `compacted_blocks` | stale reasoning blocks cleared whole |
| `removed_groups` | groups removed: a whole call-and-output run, or a single message that forms a group of its own |
| `over_budget` | `true` when the projection is still at or above the budget |

The event name and the three words are fixed identifiers; the eight keys are
per-event schema keys, registered for this record's root only. The event carries
no command, path, content, model text, tool output, or secret.

## Limits of meaning

A `compaction_applied` event means only that a pass ran or that it could not get
under budget; it is not verification, acceptance, or evidence that the request
fit. The projection is an estimate anchored on one reported count, not the
provider's measurement of the next turn.
