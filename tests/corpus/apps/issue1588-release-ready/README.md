# Issue #1588 release-ready fixture

Synthetic expectations for the Issue #1588 rule: `release_ready` and
`next_action: none` are kept only when the earned assurance supports them.

`fixtures/expected-rows.json` records the four process rows checked by
`tests/issue1515_e2e.rs`: a declared command passing with reduced assurance, a
declared interactive app passing with static assurance, a declared command
failing, and an undeclared reduced run. It also records the plan's intermediate
`release_ready` / `none` values that must stay unchanged.

`fixtures/force-stopped-events.jsonl` is a run that stopped after an
intermediate acceptance event with no final event; its intermediate `none`
must be treated as no value rather than as a success.
