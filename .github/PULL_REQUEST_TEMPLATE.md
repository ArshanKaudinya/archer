## What this changes

<!-- One or two sentences. Link the issue it closes, e.g. "Closes #12". -->

## Why

<!-- The problem this solves, if the linked issue does not already say. -->

## How it was tested

<!-- Tests added or updated, and anything you checked by hand. -->

## Checklist

- [ ] `cargo fmt --all --check` passes
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings` passes
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked` passes
- [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --document-private-items` passes
- [ ] `cargo test --workspace --locked` passes
- [ ] `cargo +1.89 check --workspace --all-targets --locked` passes
- [ ] `CHANGELOG.md` updated, if a user would notice the change
