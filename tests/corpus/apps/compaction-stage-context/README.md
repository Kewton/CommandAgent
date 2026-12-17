# compaction-stage-context

Synthetic corpus for Issue #1403: after a compaction the current stage's
`get_stage_context` reply is still in the request, so the model does not call
it again. It is not a bench measurement and contains no task text, model
output, generated code, or run record from any bench or smoke run.

## Origin

Each row in `fixtures/events.jsonl` states a rule that
`tests/compaction_stage_context.rs` and the leaf unit tests in
`src/minimal_loop/compact.rs` fix. **The numbers in these rows are illustrative
examples, not recorded runs.** `tests/corpus_regression.rs` reads these files
only by literal string matching (`fixture_contains` and `fixture_ordered`); the
behavior itself is owned by the Rust tests, which drive a scripted mock
`ChatClient` in a temporary workspace and construct message histories directly.
No model, key, or provider is used by either place.

## What the rows pin

- `newest-stage-context-kept`: the newest `get_stage_context` reply is a
  protected message, so a compaction keeps it and removes the older copies.
- `newest-submit-reply-kept`: at most the newest `submit_*` profile-tool reply
  is protected; older copies stay removable.
- `protected-cap-respected`: the whole protected set, including the newest
  stage context reply and the newest `submit_*` reply, stays within the existing
  cap of 6 messages. The cap, the budget, `context_budget`, and the low
  watermark are not raised.
- `stage-context-copy-size-fits`: a profile-tool reply is stored with the
  500-character history snippet, so one protected copy is small enough to fit
  under the cap and the current low watermark. No existing corpus fixture
  records a `get_stage_context` reply itself; across the corpus fixtures the 72
  recorded tool replies have a median of 22 characters and a maximum of 268
  characters, so the bound is conservative.

## Limits of meaning

A protected reply means only that compaction spares it while unprotected
history can go; when only protected history remains it is still removed to
serve the budget, exactly as before. No event or schema is added by this
change.
