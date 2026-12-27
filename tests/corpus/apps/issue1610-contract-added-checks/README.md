# issue1610-contract-added-checks

Synthetic event fixtures for Issue #1610's `contract_added_checks` field on
`plan_final_contract` and `ultra_final_acceptance`. `events-with-field.jsonl`
carries a non-empty field; `events-without-field.jsonl` is the older event
shape and keeps reading without the field; `events-with-empty-field.jsonl`
carries an empty list and must read the same as the missing field. No recorded
run content is stored here.
