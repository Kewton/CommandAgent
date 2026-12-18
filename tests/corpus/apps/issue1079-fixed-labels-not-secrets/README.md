# issue1079-fixed-labels-not-secrets

Synthetic regression corpus for Issue #1079. It records two rules over the
summary and Gate 3/Gate 4 transcript labels:

- a fixed label or a fragment long enough to name one is refused at
  registration, so masking a whole labelled line cannot rewrite the record's
  structure;
- a registered value that spans a label and its value is masked by the report
  catalog, and a value still standing in the rendered report masks the whole
  document down to its headings and labels.

The corpus holds no real host path, secret, provider response, or recorded run.
`tests/issue1079_fixed_labels.rs` drives the public registration and summary
masking predicates over every row.

## Files

- `fixtures/cases.json`: the refused-label and label-spanning masked rows with
  `id`, `group`, `value`, and `expect`.
- `expectations.toml`: the corpus expectations read by
  `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin and fixture digest.
