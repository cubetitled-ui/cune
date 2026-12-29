## What changed

Describe the change and why it belongs in cune.

## Review and AI use

- [ ] A human reviewed every changed line, including any AI-assisted code.
- [ ] I understand the change and can explain why it is correct.
- [ ] If AI tools were used, I list below what they helped with.

AI use (if any):

## Checklist

- [ ] The change is small and keeps the language simple for the programmer.
- [ ] I read the [Language Reference](https://github.com/cubetitled-ui/cune/wiki/Language-Reference) and updated the wiki when behavior changed.
- [ ] I added or updated a test in `compiler/tests/compiler_tests.rs` or `cune/tests/cli.rs`.
- [ ] I ran the checks below on the final tree and pasted the exact result.
- [ ] No test was skipped, deleted or weakened to get a green run.
- [ ] I did not modify third-party benchmark tasks or commit build artifacts.
- [ ] No secrets, tokens or private data are included.

## Checks

```text
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path compiler/Cargo.toml --release -j 1 -- --test-threads=1
CARGO_PROFILE_RELEASE_OPT_LEVEL=1 cargo test --manifest-path cune/Cargo.toml --release -j 1
```

Result (paste exact output, not a summary):

## Notes for reviewers

Anything unverified, flaky or intentionally left for a follow-up.
