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

When you run `archer` by hand while developing, give it a home of its own, as the tests do
(see [The test sandbox](#the-test-sandbox)), so it never touches your real config,
database, repositories or agents.

## Workspace layout

| Path | Contents |
| --- | --- |
| `crates/archer-core/` | The engine: queue, context, code index, review, findings, delivery and install; its modules are listed in [architecture.md](architecture.md#what-is-built) |
| `crates/archer-core/prompts/` | The review prompts (`reviewer.md`, the system message of every question, and one task each for screening, investigation, verification, the whole-change pass and refutation), the prompt that extracts rules from instruction files, and the JSON schema each answer must match |
| `crates/archer-core/src/store/migrations/` | Numbered SQL migrations of the database |
| `crates/archer-cli/` | The `archer` binary: one module per command in `src/command/` |
| `crates/archer-cli/tests/` | End-to-end tests that run the compiled binary |
| `crates/archer-evals/` | The `archer-evals` binary, which measures how well Archer reviews; never shipped |
| `evals/cases/` | The eval cases, in the `dev`, `validation` and `heldout` sets; see [evals/README.md](../evals/README.md) |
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
- A committed folder may be laid out as a git directory, whose config git would follow. A git
  command that finds its repository from a folder is made by `Repo::git` or `discovery_git`,
  which refuse one; only a command given the git directory, or run in the one a `Repo`
  already found, is made without them. One that writes is made by `Repo::git_writing`, so
  that it runs no hooks.
- Text from a repository or a model may contain terminal escape sequences, or characters
  drawn as nothing that hide text. Pass it through `archer_core::escape` before printing it
  or putting it in an error message.

## Command-line conventions

- Every command runs non-interactively and offers `--json`, except `archer mcp` and
  `archer lsp`, whose stdout is the protocol itself, and `archer ui` and `archer`, which
  are interactive in the foreground of a terminal. Without one, in the terminal's
  background, or with `--json`, `archer ui` prints what `archer findings` prints, and
  `archer` prints a line per activity, as it does with `--plain` (`terminal::shown`).
- The other exception to running non-interactively is `archer init`, which asks before it
  writes Archer's instructions for Claude Code, and with `--codex` for Codex, and only when
  stdin and stdout are both terminals and `--json` is not given. `--instructions` and
  `--no-instructions` answer for a script. The questions are asked in `archer-cli`;
  `archer-core` takes the answers as arguments.
- Results go to stdout and diagnostics to stderr.
- Exit status is 0 on success and non-zero on failure.
- Every command is safe to run twice.
- Flags are not renamed or removed without a deprecation period.
- Git hooks only notify the engine. They exit 0 in under 50 ms and never fail a git
  operation.

## Terminal interface conventions

These hold for `archer ui`, in `crates/archer-cli/src/command/ui/`, and the live screen of
`archer`, in `crates/archer-cli/src/command/live/`, which shows `archer ui`'s list and
detail of findings through the same screen state and drawing. Both are built on `ratatui`
with its `crossterm` backend.

- The terminal UI renders state and holds no logic of its own. A key turns the screen's
  state into the next and an effect, such as recording a verdict, in a pure function
  (`screen.rs`); the command carries the effect out through the same helpers as the plain
  commands; drawing (`view.rs`) decides nothing. Both are unit tested, the drawing on
  ratatui's `TestBackend`.
- It never blocks the engine: it reads, and writes only the verdict or snooze you ask for,
  each in one short transaction. It keeps one connection open and reads the findings again
  after each change, and when SQLite's `data_version` changed or a snooze ended, checked
  every 2 seconds.
- The live screen runs the engine on a thread of its own, which sends each activity over a
  channel that never blocks; the screen takes every activity before it draws a frame and
  keeps a bounded history, so a slow terminal drops frames, never activity. `q` stops the
  engine through its stop handle and waits for it to finish before the terminal is
  restored; Ctrl-C and the stop signals leave at once, as the plain lines do on Ctrl-C.
- When stdin or stdout is not a terminal it falls back to plain lines: those of
  `archer findings` for `archer ui`, and one per activity for `archer`.
- Color is only for a finding's severity, and only repeats what the word says: red in reverse
  video for critical, red for high, yellow for medium and cyan for low, from the terminal's own
  16 colors so that they suit its theme. Everything else is told apart by bold, dim and reverse
  video, which are all that is left when `NO_COLOR` is set and not empty. A new color needs a
  place in `Palette`, which every screen draws with.
- It restores the terminal on every exit path, including a crash and a signal: raw mode
  and the alternate screen are entered through a guard that leaves both when dropped, a
  panic hook leaves them before the panic's message is printed, and SIGTERM, SIGHUP, SIGINT
  and SIGQUIT are caught with `signal-hook` and end the screen as `q` does, with exit status
  128 plus the signal's number. Only the main thread touches the terminal: it holds
  standard output's lock for the whole run, so the panic hook restores the terminal only
  for a panic on the main thread, and leaves it to the main thread when another thread
  panics, as the live screen's engine thread does by sending that it ended. The hook is
  never changed while a thread panics, which would abort, and ratatui's `Terminal` is never
  dropped, because its drop prints with `eprintln!`, which panics once a hangup has closed
  the terminal. Both screens read the terminal on a thread of their own
  (`terminal::read_on_a_thread`), which sends each event over a channel, and wait on that
  channel a tenth of a second at a time, checking for a stop signal in between
  (`terminal::wait`). Crossterm's own wait does not end on a signal, and never returns once
  a hangup has closed the terminal.
- Text from the model and paths go through `archer_core::escape` before they are drawn.

## Install conventions

These hold for what `archer init` adds and `archer uninstall` removes, in
`crates/archer-core/src/install/`: git hooks, agents' hook settings, instruction blocks,
`info/exclude` lines and MCP registrations.

- **Check first, then record, then change.** Every check that can fail runs before
  anything changes. Each change is recorded in the install manifest before it is made, and
  the manifest is saved after each one, so a run stopped at any point leaves a manifest
  `uninstall` can finish from. What `init --codex` adds outside the repository goes in the
  user-level manifest in the state directory, read and written the same way. Each manifest
  has its own lock, so two runs take turns.
- **Write atomically, in Archer's folder.** A file of the user's is changed by writing a new
  file and renaming it over the old one, keeping its permission bits, and only while it
  still holds what Archer read. The new file is written in Archer's own folder, the
  manifest's (`<git common dir>/archer/`, or the state directory for Codex), where git
  never shows it, and beside the target only when that folder is on another file system.
- **Edit faithfully.** Archer changes only its own part of a file, between its markers or
  in the keys it added, and leaves every other byte, indentation and line ending. A hook
  settings file it cannot read safely, such as a link, a file over 1 MiB or JSON that does
  not parse, stops `init` before anything changes. An instructions file in that state, and
  any file a renamed copy would not be faithful to, a read-only or hard-linked one, is left
  alone with a notice.
- **Never delete what Archer did not create.** `uninstall` removes a file only while it
  holds exactly what Archer wrote, a key only if Archer added it, and a file or folder only
  if Archer created it and nothing else is left in it. Anything changed since stays,
  reported, and stays in the manifest.
- **Run agents' programs warily.** `claude` and `codex` are found only in folders of `PATH`
  outside the repository and run with only those folders on their `PATH`, with an argument
  vector and no shell, no input, and a 10-second limit that stops everything they started.
  Archer never edits an agent's own files; when the program is missing or fails, it prints
  the command to run by hand.

## Testing

- Unit tests sit beside the code. End-to-end tests in `crates/archer-cli/tests/` run the
  real binary, in the sandbox below.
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

### The test sandbox

A test, the eval runner, and you running `archer` by hand never touch the real home
directory, config, database, repositories or agents. Every `archer` run gets:

- `HOME` and every `XDG_*_HOME` variable pointed at temporary directories, and a scratch
  git repository as its working directory;
- `CODEX_HOME` pointed at a temporary directory, whenever the run may reach Codex's files;
- `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_NOSYSTEM=1` and `GIT_CEILING_DIRECTORIES` at
  the sandbox, so that neither your git config nor a repository around the sandbox applies;
- `desktop_notifications = false` in the sandbox's global config, though it is the default,
  so a critical finding never shows a real notification if the default changes;
- `ARCHER_MODEL_URL` pointed at a stub model server, when the run may call the model, never
  at a live one.

Agents' command-line programs are never the real ones. A test that reaches `claude` or
`codex` puts a fake one first on `PATH`, a short shell script that logs how it was run and
keeps its state in the sandbox, and leaves out of `PATH` every folder that holds a real
`codex`. The eval runner passes `--no-mcp` to `archer init`, so it runs no agent program at
all.

## Documentation and commits

- A user-visible change updates `CHANGELOG.md` (under Unreleased) and the affected docs in
  the same commit.
- `README.md` covers basic setup and how to run Archer. Everything detailed goes in `docs/`.
- One logical change per commit. The summary line is imperative and under about 70
  characters; add a body when the reason is not obvious from the diff.

## Releasing

[`release.yml`](../.github/workflows/release.yml) builds a release from a version tag. It
runs CI on the tagged commit, checks that the tag names the version in `Cargo.toml`, builds
`archer` for Macs with Apple silicon, and drafts a GitHub pre-release with the archive and its
checksum. Nobody but maintainers sees the draft until one publishes it.

1. In one pull request, set `version` in the root `Cargo.toml`, run `cargo check` so that
   `Cargo.lock` follows, set the version in the README's download commands, and move what is
   under Unreleased in `CHANGELOG.md` to a heading with the version and the release date.
2. If the review engine changed, run the [eval suite](../evals/README.md) and update the
   README's known limits with what it measured.
3. Merge it, then tag the merge commit `v<version>` and push the tag.
4. Try the draft's archive on a Mac with the README's steps, then publish the draft. The
   README's download commands work only from then on.

To try the build without releasing, run the workflow by hand on a branch: it stops before the
draft. The builds are signed ad hoc, as Apple silicon requires, and not notarized, which needs
a paid Apple developer account.
