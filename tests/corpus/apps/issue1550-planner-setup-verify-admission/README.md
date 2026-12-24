# issue1550-planner-setup-verify-admission

Reconstructed source fixture for Issue #1550. The recorded attempt-2 planner
plan was 6864 characters (events.jsonl event 65 `content_len`) and was not kept
in full in the evidence copy. This fixture is a reconstruction, not the recorded
output.

## Taken from the record

Evidence: `.commandmate/evidence/01a2a499-8155-7853-afe3-afd9bf942bd3/events.jsonl`.
Host names, user names, and personal paths are not present in the recorded
events and are not reproduced here.

- Event 65 `planner_raw_output_shape` (`attempt: 2`, `content_len: 6864`,
  preview): the goal string and `inspect-workspace` id, `kind: inspect`, and the
  start of its instruction (the preview stops after `instead of `).
- Event 68 `planner_quality_issue`: step id `inspect-workspace`.
- Event 69 `planner_quality_issue`: step id `verify-build-and-contract` and
  evidence command `npm install` (the refused verify command).
- Event 67 `planner_plan_sanitized`: no removed or substituted commands; only a
  goal truncation.

## Supplied in this fixture (not recorded)

- The completion of the `inspect-workspace` instruction after the recorded
  preview prefix.
- The whole `implement-todo` step: id, kind, instruction, expected_paths
  (`index.html`, `app.js`), and verify command (`grep -q "button" index.html`).
- The `verify-build-and-contract` fields other than its id and `npm install`:
  `kind: verify`, `expected_result`, instruction, and empty `expected_paths`.
- The top-level JSON shape. Recorded values are kept verbatim where present.

## Files

- `reconstructed-attempt-2-plan.json`: the reconstructed attempt-2 proposal
  whose `npm install` verify command the phase check refuses.
- `corrected-plan.json`: the synthetic corrected proposal that passes the same
  phase verify admission and continues.
- `expectations.toml`: corpus expectations read by `tests/corpus_regression.rs`,
  pinning the recorded fields.
- `README.md`: this provenance note.

No event name or schema changed for this Issue; the fixture is replayed by
`tests/issue1550_planner_step_plan_setup_verify_admission.rs`.
