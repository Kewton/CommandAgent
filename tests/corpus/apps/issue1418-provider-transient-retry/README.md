# issue1418-provider-transient-retry

Synthetic regression corpus for Issue #1418. It records the two additive
events of the loop-layer transient provider retry: `provider_transient_retry`
for one resend and `provider_transient_retry_exhausted` for giving up.

The corpus holds no real host path, secret, provider response, or recorded run.
The production leaf `src/minimal_loop/loop_run/provider_transient_retry.rs` owns
the behavior; its tests exercise the classes, backoff, remaining-time check,
marker reset, history discard, and event shapes named by this fixture.

## Files

- `fixtures/events.json`: one retry event and one exhausted event with the
  field shapes emitted by the leaf.
- `expectations.toml`: the corpus expectations read by
  `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin and fixture digest.
