# Changelog

All notable changes to this project are recorded here.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

The first working version of the core loop, built from source. It supports macOS, with
Linux best-effort, and Claude Code as the only agent.

### Added

- `archer` runs the engine in a terminal of its own. It reviews each commit with a local
  model served by Ollama and prints what it reviews and finds. Events that arrive while it
  is stopped are saved and reviewed when it next starts.
- `archer init` sets up a repository. It installs `post-commit` and `post-rewrite` git
  hooks that report each commit in under 50 ms and never fail it. A hook you already had
  still runs after Archer's, and for husky, pre-commit and lefthook it prints the line to
  add instead.
- `archer init` also adds Archer's hooks to the worktree's Claude Code settings,
  `.claude/settings.local.json`. It keeps everything else in the file, and keeps a file it
  creates out of git.
- Claude Code integration. Claude's own commits are reviewed first, and their findings wake
  Claude as soon as the review is done. Findings Claude has not seen arrive at the end of
  its turn and with your next prompt. Claude records its verdicts with
  `archer resolve --agent claude`. The hooks act only in repositories where Archer is
  installed.
- `archer uninstall` removes exactly what `archer init` added and keeps anything you have
  changed since.
- `archer uninstall` now says when it deleted a file or folder that `archer init` created.
- `archer status` shows whether the engine, the model and the queue are working, and what
  to do when one is not.
- `archer findings`, `show`, `resolve` and `snooze` list this repository's findings (or
  every repository's with `--all-repos`), print one in full, record your verdict on it, or
  hide it for a while.
- `archer review` asks for a review of a commit, a range or your uncommitted changes.
- The engine says whether each report queued a review, joined an existing one or was
  already reviewed, and `archer review` tells you when a commit or range was already
  reviewed instead of sending it again.
- A correctness review pass. A finding must quote code the model was shown, or it is
  dropped, and a finding you reject is never raised again.
- Settings in `~/.config/archer/config.toml`, `.archer/config.toml` in a repository, and
  the `ARCHER_MODEL` and `ARCHER_MODEL_URL` environment variables. A repository's file
  cannot choose the model or the model server.
- Settings for what the reviewer reads: `context.github_issues`, `notes.dir`,
  `notes.embed_model` and `instructions.extra`. A repository's file cannot turn on the
  network or choose the embedding model.
- `archer trust` lets Archer run a repository's own eslint, tsc and clippy, which run code
  from the repository, and `archer trust --revoke` stops it. `archer status` says whether the
  repository is trusted, and `archer init` names the tools it would run. The
  `analyzers.disabled` and `analyzers.timeout_secs` settings turn analyzers off and limit
  how long each runs.
- `archer context` shows what a review of a commit, a range or your uncommitted changes
  would read: each model call, its context items and their size in tokens, what was left
  out for lack of room, any source that could not be built, and what the sources left out
  to stay within their limits. `--full` prints every item, `--prompt` the exact messages,
  and `--json` the Context JSON.
- Reviews now read the surrounding code, notes, rules, analyzers and history: exactly the
  context `archer context` shows, and the engine's line for each review says how many items
  it read and the first source it could not build. A review whose rules or note search
  the model server stopped answering for is retried later instead of done without them.
- While the global config file cannot be read or is invalid, the engine holds reviews,
  without failing them, until it is fixed, and says so once. A repository's config that
  cannot be read or is invalid is ignored with a warning, so no repository can stop
  Archer. It also shows config warnings, once
  each per run. Jobs queued by an older version of the review pipeline are reviewed by the
  current one.
- A hunk too large for one model call, such as a large new file, is reviewed in runs of
  lines cut between definitions, each in a call of its own. Only a single line too long
  for a whole call is not reviewed.
- Files whose names git quotes, such as `say "hi".rs`, are reviewed like any other.
- A `.archerignore` file at the root of a repository, in `.gitignore` syntax, lists files
  Archer never reviews.
- `--json` output for every command.
- A README with a quickstart, and reference docs for the commands, the agent integration,
  the configuration and the data model.
