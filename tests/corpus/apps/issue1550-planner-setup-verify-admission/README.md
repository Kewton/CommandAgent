# issue1550-planner-setup-verify-admission

Synthetic source fixture for Issue #1550. It preserves the recorded attempt-2
planner plan fields from the real trial events (events 65/67/68/69 in
`.commandmate/evidence/01a2a499-8155-7853-afe3-afd9bf942bd3/events.jsonl`):
the goal preview, `inspect-workspace`, `implement-todo`, and
`verify-build-and-contract` with verify command `npm install`. Host names,
user names, and personal paths are not present in the recorded events and are
not reproduced here.

## Files

- `recorded-plan.json`: the sanitized recorded attempt-2 proposal whose
  `npm install` verify command the phase check refuses.
- `corrected-plan.json`: the corrected proposal that passes the same phase
  verify admission and continues.
- `expectations.toml`: corpus expectations read by `tests/corpus_regression.rs`,
  pinning the recorded fields.
- `README.md`: this provenance note.

No event name or schema changed for this Issue; the fixture is replayed by
`tests/issue1550_planner_step_plan_setup_verify_admission.rs`.
