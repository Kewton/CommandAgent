# Issue #1515 declared verification fixture

`fixtures/expected-results.json` records the expected summary rows for the
declared verification paths driven end-to-end by `tests/issue1515_e2e.rs`:
pass, fail, fail-then-repair-then-pass, and cannot-be-checked. The rows use a
loopback mock provider; no real provider is contacted. A declaration is fixed
at startup from `--verify-cmd` or the preset `verify_commands` key and its
passing result never means more than that the declared command passed on the
final tree.
