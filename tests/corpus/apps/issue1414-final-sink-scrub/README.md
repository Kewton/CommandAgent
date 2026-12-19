# issue1414-final-sink-scrub

Synthetic regression corpus for Issue #1414. It records the final-sink scrub
cases for label-spanning (S1), partial-value (S2), and overlapping (S1+S2)
values across the acceptance sheet, directive records, headless JSON, terminal
summary card, failure block, and completion output.

The corpus holds no real host path, secret, provider response, or recorded run.
`tests/issue1414_final_sink_scrub.rs` drives the public production functions
over the rows in `fixtures/cases.json`.

## Files

- `fixtures/cases.json`: S1, S2, and S1+S2 overlap rows with `id`, `group`,
  `value`, `values`, and `fragments`.
- `expectations.toml`: the corpus expectations read by
  `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin and fixture digest.
