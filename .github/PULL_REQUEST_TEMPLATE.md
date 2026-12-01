## Summary

<!-- One coherent change and its user-visible or maintainer-visible impact. -->

## Related issue

<!-- Link the issue this change resolves. -->

## Checklist

- [ ] Keep the pull request to one coherent change and explain its user-visible or maintainer-visible impact.
- [ ] Add focused tests for behavior changes and update corpus fixtures when a corpus contract changes.
- [ ] Run `cargo test --all-targets` and any relevant opt-in or Python checks.
- [ ] Run the Rust checks with warnings denied, matching CI:

  ```bash
  RUSTFLAGS="-D warnings" cargo test --all-targets
  ```

- [ ] Update both sides of every affected documentation translation pair.
- [ ] Update `CHANGELOG.md` under `Unreleased`.
- [ ] Record any authorized contract change in `docs/dev/mechanism-ledger.md`.
