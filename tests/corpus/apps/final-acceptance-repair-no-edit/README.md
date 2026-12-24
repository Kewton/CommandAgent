# final-acceptance-repair-no-edit

Issue #1551. A final-acceptance repair must not end on existing required files
alone after a read-only or compile-only tool batch. The repair needs an edit or
real workspace change inside the current repair; by-products such as
`__pycache__`, `.next`, and `node_modules` do not count. The existing turn,
step, and wall-clock limits still end a repair that never edits, as a
non-success, and a passing acceptance check is still required.

The two shapes come from the Issue's recorded runs with host, user, and
personal paths removed. `tests/final_acceptance_repair_no_edit.rs` exercises
both shapes and the read-only limit case at the public UltraPlan entry with
scripted clients and no network, model, or credential.

- compile only: a compile-only batch does not emit
  `required_artifacts_satisfied_after_tool` before a later edit.
- edit, then a second repair with no edit: cycle 1 edits and still fails; cycle
  2's read-only batch does not end the attempt, and a later edit in cycle 2 can
  pass.

No event name, schema version, or stop reason changes.
