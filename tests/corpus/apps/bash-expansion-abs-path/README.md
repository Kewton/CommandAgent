# bash-expansion-abs-path

Synthetic regression corpus for Issue #1374. It records the Bash path-confinement
decisions for commands that combine expansion syntax with a slash outside single
quotes, plus the narrow system-prefix exception and the accepted known-limit
rows whose slashes appear only inside single quotes. Rows also pin
quote-removed nested-shell and alias words, scanner frame boundaries, and the
output-line expansion check.

The corpus holds no real host path, secret, provider response, or recorded run.
`fixtures/cases.jsonl` names each input with its expected public guard decision
and marks the accepted known-limit rows. `tests/bash_guard/issue1374_bash_expansion_abs_path.rs`
replaces the workspace placeholder with a disposable temporary workspace and
drives the public predicate against every row.

## Files

- `fixtures/cases.jsonl`: the blocker, bypass, and boundary rows with `id`,
  `command`, `expect`, `known_limit`, and `group`.
- `expectations.toml`: the corpus expectations read by `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin and fixture digest.
