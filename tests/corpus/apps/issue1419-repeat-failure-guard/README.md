# issue1419-repeat-failure-guard

Synthetic regression corpus for Issue #1419. It fixes the shape of the two
additive events the repeat-failure guard emits: `repeat_failure_guard` with
the `notice` and `blocked` stages, and `repeat_error_advisory` with its
`count`.

The corpus holds no real host path, secret, provider response, or recorded run.
`src/minimal_loop/loop_run/repeat_failure_guard/tests.rs` includes the fixture
and drives the guard and the public minimal loop with a scripted client.

## Files

- `fixtures/events.jsonl`: one synthetic event line per event shape, with
  `stage`, `strike`, `history_len`, `reason`, `classification`, and `count`.
- `expectations.toml`: the corpus expectations read by
  `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin and fixture digest.
