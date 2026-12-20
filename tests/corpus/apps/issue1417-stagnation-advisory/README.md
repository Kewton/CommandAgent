# issue1417-stagnation-advisory

Synthetic regression corpus for Issue #1417. It fixes the shape of the
additive `stagnation_advisory` event: the `no_edit_turn_cap` trigger at 26 tool
turns with 0 source edits, and the `read_only_streak` trigger at 14 consecutive
read-only turns with 0 source edits.

The corpus holds no real host path, secret, provider response, or recorded run.
`tests/issue1417_stagnation_advisory.rs` drives the public minimal loop over a
loopback fake provider, so no case reaches a real provider.

## Files

- `fixtures/events.jsonl`: one synthetic event line per trigger, with
  `trigger`, `tool_turns`, `read_only_streak`, `edit_count`, and `tool`.
- `expectations.toml`: the corpus expectations read by
  `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin and fixture digest.
