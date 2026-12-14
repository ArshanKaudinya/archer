# Development guide

How Archer is built and the conventions its code follows. Back to the
[README](../README.md). For what Archer is and how its parts fit together, see
[architecture.md](architecture.md); for how to propose a change, see
[CONTRIBUTING.md](../CONTRIBUTING.md).

## Toolchain

- Rust, edition 2024. The minimum supported version is 1.89; CI checks it.
- [`rust-toolchain.toml`](../rust-toolchain.toml) pins the toolchain that formats, lints and
  tests the code, and installs `rustfmt` and `clippy` when you use `rustup`. It is pinned so
  that a new clippy lint in a later Rust never fails a build that passed yesterday.
- Moving to a newer Rust means changing `rust-toolchain.toml` and the toolchain in CI together,
  and fixing what the new clippy reports in the same commit.
- Raising the minimum version means changing `rust-version` in the root `Cargo.toml` and the
  `msrv` job in CI together.

## Everyday commands

```sh
cargo build                                              # debug build
cargo run -p archer-cli -- --help                        # run the CLI
cargo test --workspace                                   # all tests
cargo fmt --all                                          # format
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --document-private-items
cargo build --release                                    # optimized binary in target/release/
cargo install --locked --path crates/archer-cli          # put `archer` on your PATH
```

CI (`.github/workflows/ci.yml`) runs on every pull request and fails on any warning: format,
lint and API docs on Linux, tests on Linux and macOS, and `cargo check` with the minimum
supported Rust.

When you run `archer` by hand while developing, give it a home of its own, so it never
touches your real config, database or repositories. Set `HOME` and every `XDG_*_HOME`
variable to temporary directories, and work in a scratch git repository. The end-to-end
tests in `crates/archer-cli/tests/` do the same. Tests and the eval runner also write
`desktop_notifications = false` into that home's `[delivery]` config, so a critical
finding never shows a real desktop notification.

## Workspace layout

| Path | Contents |
| --- | --- |
| `crates/archer-core/` | The engine: queue, context, code index, review, findings, delivery and install; its modules are listed in [architecture.md](architecture.md#what-is-built) |
| `crates/archer-core/prompts/` | The review prompts (`reviewer.md`, shared by every pass, and each pass's own instructions), the prompt that extracts rules from instruction files, and the JSON schema each answer must match |
| `crates/archer-core/src/store/migrations/` | Numbered SQL migrations of the database |
| `crates/archer-cli/` | The `archer` binary: one module per command in `src/command/` |
| `crates/archer-cli/tests/` | End-to-end tests that run the compiled binary |
| `crates/archer-evals/` | The `archer-evals` binary, which measures how well Archer reviews; never shipped |
| `evals/cases/` | The eval cases, in the `dev` and `heldout` sets; see [evals/README.md](../evals/README.md) |
| `docs/` | User, design and development documentation, mapped in the [README](../README.md#documentation) |

Shared dependency versions live in `[workspace.dependencies]` in the root `Cargo.toml`.
A new crate is split out of `archer-core` only when a boundary has become clear.

## Engineering principles

- **Design first.** `architecture.md` is the source of truth. When code needs to differ from
  it, the doc changes in the same commit, with the reason.
- **Smallest change that works.** No speculative abstractions. Generalise on the third
  similar case, not the first.
- **Dependencies earn their place.** Each new dependency or crate is justified in the commit
  message that adds it.
- **Make wrong states unrepresentable.** Prefer enums and newtypes to strings and booleans.
  Parse input once at the boundary and pass typed values inward.

## Code style

- `rustfmt` decides formatting.
- Clippy `all` and `pedantic` are enabled. Fix a lint in preference to silencing it; when
  silencing is right, do it on the smallest scope with a comment saying why.
- `unsafe` is forbidden across the workspace.
- Public items have doc comments. Comments explain why, not what.
- A closed set of values with one text form is declared with `closed_set!`
  (`archer_core::closed_set`), which writes each value and its text once and derives `ALL`,
  `as_str`, `Display`, `FromStr`, serde and the error that lists the values from them. A
  command-line argument takes it with `PossibleValuesParser::new(T::ALL.map(T::as_str))`, so
  that `--help` lists its values. A set the macro cannot express, such as one with two text
  forms, keeps one `ALL` array and derives its parsing, usage and error lists from that.
  Doc comments do not repeat the values; they point to the type.

## Errors

- Functions return `Result`. No `unwrap`, `expect` or `panic` outside tests. Clippy enforces
  it: `unwrap_used`, `expect_used`, `panic`, `unreachable` and `todo` are on for the whole
  workspace, and `clippy.toml` lets `#[test]` functions and `#[cfg(test)]` modules unwrap,
  expect and panic. Clippy does not count the helper functions of an integration test in
  `tests/` as test code, so each such file allows the first three at its top.
- An error message says what failed, on what, and what the user can do next.
- A failure in one review pass or one repository never takes down the engine.

## Data

- SQLite is the only store. Every schema change is a numbered migration.
- Writes are idempotent and keyed by content hash, so replaying an event is harmless.
- User data is never deleted without an explicit command.
- Nothing leaves the machine unless the user opted in. The only default network traffic is
  to the local model server.
- Repository config (`.archer/config.toml`) is data only. It must never be able to make
  Archer run a command.
- Prompts are versioned data files, not strings in code.

## Untrusted input

Reviewed code, repository files and model output are data, never instructions or commands.
Model output is validated against a schema before use. The reviewer can only produce
findings.

- A file read from a repository may be a symlink, a pipe or enormous, because `git clone`
  creates all three. Refuse symlinks that leave the worktree, require a regular file, and
  cap how much is read.
- Text from a repository or a model may contain terminal escape sequences. Escape control
  characters before printing it or putting it in an error message.

## Command-line conventions

- Every command runs non-interactively and offers `--json`, except `archer mcp` and
  `archer lsp`, whose stdout is the protocol itself, and `archer ui`, which is interactive
  in a terminal. Without one, or with `--json`, it prints what `archer findings` prints.
- The other exception to running non-interactively is `archer init`, which asks before it
  writes Archer's instructions for Claude Code, and only when stdin and stdout are both
  terminals and `--json` is not given. `--instructions` and `--no-instructions` answer for
  a script. The question is asked in `archer-cli`; `archer-core` takes the answer as an
  argument.
- Results go to stdout and diagnostics to stderr.
- Exit status is 0 on success and non-zero on failure.
- Every command is safe to run twice.
- Flags are not renamed or removed without a deprecation period.
- Git hooks only notify the engine. They exit 0 in under 50 ms and never fail a git
  operation.

## Terminal interface conventions

These hold for `archer ui`, in `crates/archer-cli/src/command/ui/`, built on `ratatui`
with its `crossterm` backend.

- The terminal UI renders state and holds no logic of its own. A key turns the screen's
  state into the next and an effect, such as recording a verdict, in a pure function
  (`screen.rs`); the command carries the effect out through the same helpers as the plain
  commands; drawing (`view.rs`) decides nothing. Both are unit tested, the drawing on
  ratatui's `TestBackend`.
- It never blocks the engine: it reads, and writes only the verdict or snooze you ask for,
  each in one short transaction.
- When stdin or stdout is not a terminal it falls back to the plain lines of
  `archer findings`.
- It respects `NO_COLOR` by using no color at all, only bold, dim and reverse video.
- It restores the terminal on every exit path, including a crash and a signal: raw mode
  and the alternate screen are entered through a guard that leaves both when dropped, a
  panic hook leaves them before the panic's message is printed, and SIGTERM, SIGHUP, SIGINT
  and SIGQUIT are caught with `signal-hook` and end the screen as `q` does, with exit status
  128 plus the signal's number.

## Testing

- Unit tests sit beside the code. End-to-end tests run the real binary.
- `crates/archer-cli/tests/loop.rs` is the end-to-end check of the whole loop, from a commit
  to a finding delivered to Claude Code, against a stub model server; its ignored tests
  measure the 50 ms hook budget on a release build, with the engine stopped and running, with
  `cargo test --release -p archer-cli --test loop -- --ignored --nocapture`.
- A bug fix starts with a failing test.
- Tests check behaviour, not implementation details.
- Tests assert behaviour, never speed. Code with a time limit is reached through its internal
  `*_within` function, with an explicit limit far longer than the test needs. The only
  exceptions are tests of a deadline itself, which compare the times of two runs or assert
  bounds with wide margins.
- Model calls in tests are replayed from recordings. No test calls a live model.
- Test doubles another crate's tests need live behind `archer-core`'s `test-support`
  feature, enabled only from `[dev-dependencies]`. Shipped code never uses them.
- Review quality is measured by the eval suite, run by hand against the local model on
  every prompt change. [evals/README.md](../evals/README.md) says how to run it and add cases.

## Documentation and commits

- A user-visible change updates `CHANGELOG.md` (under Unreleased) and the affected docs in
  the same commit.
- `README.md` covers basic setup and how to run Archer. Everything detailed goes in `docs/`.
- One logical change per commit. The summary line is imperative and under about 70
  characters; add a body when the reason is not obvious from the diff.
