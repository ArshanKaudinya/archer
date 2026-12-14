# Contributing to Archer

Thanks for your interest. Archer is at an early stage, so the most valuable contributions
right now are design feedback and small, focused changes.

## Before you start

- For anything larger than a small fix, open an issue first so the approach can be agreed
  before you write code.
- Read [docs/architecture.md](docs/architecture.md). It explains what each part is for,
  what is built, and the order the rest is being built in. The
  [README](README.md#documentation) maps the other docs.
- By taking part you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Development setup

You need `rustup`. [`rust-toolchain.toml`](rust-toolchain.toml) pins the Rust version and
installs it, with `rustfmt` and `clippy`, the first time you build.

```sh
git clone https://github.com/ArshanKaudinya/archer.git
cd archer
cargo build
cargo test --workspace
```

## Checks

CI runs these on every pull request, with `RUSTFLAGS="-D warnings"`, so any compiler
warning fails it. Run them locally before you push:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --document-private-items
cargo test --workspace --locked                   # on Linux and macOS
cargo +1.89 check --workspace --all-targets --locked   # the minimum supported Rust
```

## Making a change

1. Fork the repository and create a branch from `main`.
2. Keep each pull request to one logical change. Smaller pull requests get reviewed sooner.
3. Add or update tests for any behaviour you change. A bug fix starts with a failing test.
   Tests never call a live model. Run `archer` by hand only in a sandbox, with `HOME` and
   every `XDG_*` variable pointed at temporary directories (see
   [The test sandbox](docs/development.md#the-test-sandbox)).
4. Add a line under **Unreleased** in [CHANGELOG.md](CHANGELOG.md) for anything a user would
   notice, and update the docs it affects in the same commit.
5. Open the pull request and fill in the template.

## Commit messages

Write a short summary line in the imperative ("Add job queue", not "Added job queue"), under
about 70 characters. Add a body when the reason for the change is not obvious from the diff.

## Conventions

[docs/development.md](docs/development.md) has the full conventions for code style, errors,
data, the command line, the terminal interface and testing. Please read it before a larger
change.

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
