# Changelog

All notable changes to this project are recorded here.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Project scaffolding: Cargo workspace with the `archer-cli` and `archer-core` crates,
  continuous integration, and contributor documentation.
- `archer review` asks for a review of a commit, a range or your uncommitted changes.
- `archer findings`, `show`, `resolve` and `snooze`: list this repository's findings, read
  one in full, record your verdict on it, or hide it for a while.
- `archer` runs the engine and prints what it reviews and finds.
- `archer status` shows whether the engine, the model and the queue are working.
- Claude Code hooks (`archer hook claude`): Claude's commits are reviewed first and their
  findings wake Claude, unseen findings arrive at the end of its turn and with your next
  prompt, and Claude records its verdicts with `archer resolve --agent claude`.
- `archer init` installs git hooks that report each commit, running any hook you already
  had, and `archer uninstall` removes exactly what it added.
- `archer init` also adds Archer's Claude Code hooks to the worktree's
  `.claude/settings.local.json`, keeping everything else in it, and the hooks now act only
  in repositories where Archer is installed.
