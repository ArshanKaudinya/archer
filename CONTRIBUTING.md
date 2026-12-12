# Contributing to Archer

Thanks for your interest. Archer is at an early stage, so the most valuable contributions
right now are design feedback and small, focused changes.

## Before you start

- For anything larger than a small fix, open an issue first so the approach can be agreed
  before you write code.
- Read [docs/architecture.md](docs/architecture.md). It explains what each part is for and
  the order things are being built in.
- By taking part you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Development setup

You need a stable Rust toolchain. [`rust-toolchain.toml`](rust-toolchain.toml) selects it and
installs `rustfmt` and `clippy` automatically when you use `rustup`.

```sh
git clone https://github.com/ArshanKaudinya/archer.git
cd archer
cargo build
cargo test --workspace
```

## Checks

CI runs these on every pull request. Run them locally before you push:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Making a change

1. Fork the repository and create a branch from `main`.
2. Keep each pull request to one logical change. Smaller pull requests get reviewed sooner.
3. Add or update tests for any behaviour you change.
4. Add a line under **Unreleased** in [CHANGELOG.md](CHANGELOG.md) for anything a user would
   notice.
5. Open the pull request and fill in the template.

## Commit messages

Write a short summary line in the imperative ("Add job queue", not "Added job queue"), under
about 70 characters. Add a body when the reason for the change is not obvious from the diff.

## Code style

- `rustfmt` decides formatting. Do not hand-format.
- Clippy warnings are errors in CI. Prefer fixing a lint to silencing it. If you must
  silence one, do it on the smallest scope and say why in a comment.
- `unsafe` code is forbidden across the workspace.
- Public items need doc comments.

## Design principles

Changes are judged against these:

- **Never get in the way.** A git hook must return in milliseconds and must never fail a git
  operation.
- **Local by default.** No network calls except to the local model server unless the user
  opts in.
- **Signal over volume.** A finding that is not grounded in the code it quotes should not
  reach anyone.
- **The code under review is untrusted input.** The reviewer produces findings and takes no
  other action.

## Licensing of contributions

Unless you state otherwise, any contribution you submit is dual licensed under MIT and
Apache-2.0, the same as the project, with no additional terms.
