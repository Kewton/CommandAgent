# issue1635-run-attribution

Synthetic corpus for Issue #1635: the record a generic run keeps beside its
event stream so that only the files it created or changed count as its
implementation. A resumed run reads this record, so its form is a contract.

`fixtures/run-attribution-1.json` is written for this case, not taken from a
run; the digests are placeholders. The folder of the scripted run holds
`README.md` and one page before the run. `tests/issue1635_attribution.rs`
drives the binary against a loopback fake provider and compares the record it
writes with this one.
