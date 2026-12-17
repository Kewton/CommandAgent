# bash-search-path-entries

Synthetic regression corpus for Issue #1425. It records the Bash path-confinement
decisions for search-path assignments and for the auxiliary checks and exclusions
around them: an assignment word whose value can leave the workspace or contains
a parent-directory component, an `env` option that selects a path or parses a
string, a listed name on a line with a binding or indirect built-in, display and
shell-code exclusions, workspace values that stay allowed, and the admitted
known-limit rows.

The corpus holds no real host path, secret, provider response, or recorded run.
`fixtures/cases.jsonl` names each input with its expected public guard decision
and marks the accepted known-limit rows. `tests/bash_guard/issue1425_bash_search_path_entries.rs`
replaces the workspace placeholder with a disposable temporary workspace and
drives the public predicate against every row.

## Files

- `fixtures/cases.jsonl`: the rule, exclusion, allowed-value, and known-limit
  rows with `id`, `command`, `expect`, `known_limit`, and `group`.
- `expectations.toml`: the corpus expectations read by `tests/corpus_regression.rs`.
- `source-manifest.json`: the synthetic origin and fixture digest.
