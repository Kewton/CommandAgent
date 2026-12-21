# issue1416-bash-output-spill

Synthetic regression corpus for Issue #1416. It records the spill event shapes
(`bash_output_spilled`, `bash_output_spill_skipped`,
`bash_output_spill_reinspect`, and the unchanged `kev_blob_reinspect`) and the
confinement boundary examples for a session's `bash/` and `kev/` directories.

The corpus holds no real host path, secret, provider response, or recorded run.
`tests/issue1416_bash_output_spill.rs` reads `fixtures/cases.json` and checks the
fixture digest in `source-manifest.json`.

## Files

- `fixtures/cases.json`: event field lists and confinement allow/reject rows.
- `expectations.toml`: the corpus expectations read by
  `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin and fixture digest.
