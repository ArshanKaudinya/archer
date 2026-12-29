# Architecture

This document describes what Archer is meant to become. Phase 1, the core loop, Phase 2,
the context engine, Phase 3, the review engine, and Phase 4, delivery, are built:
[What is built](#what-is-built) says which parts of the design exist and lists the modules,
and the [roadmap](#roadmap) says what comes next.
Back to the [README](../README.md).

## What Archer is

Archer reviews every commit with a model running on your own machine, or with a hosted one
if you choose that, and sends its findings back to whoever wrote the code: a coding agent
such as Claude Code or Codex, or you. You run `archer` in a terminal beside your agent, and
it shows what it is reviewing, what it found, and what the agent said in reply.

## Principles

1. **Never get in the way.** Git hooks only notify the engine and return in milliseconds.
   Nothing ever blocks a commit.
2. **Local by default.** The only network traffic is to the local model server, unless the
   user opts into something else.
3. **Signal over volume.** A finding must quote the code it is about, and be severe and
   confident enough, to be delivered. A cap limits how many findings are delivered per
   commit.
4. **Agent-agnostic.** Git is the universal trigger and MCP is the universal channel. Each
   agent gets a thin adapter on top.
5. **Reviewed code is untrusted input.** The reviewer can only produce findings. Agents
   receive findings as claims to verify, not instructions.

## Components

```text
git hooks / agent hooks / CLI
            │  notify
            ▼
   ┌─────────────────────────── archer ───────────────────────────┐
   │  job queue → context engine → review engine → findings store │
   │                    ▲                ▲                        │
   │              notes, symbols      Ollama                      │
   └──────────────────────────────┬───────────────────────────────┘
                                  │  deliver            ▲ verdicts
                                  ▼                     │
                     agents (hooks, MCP) · editors (LSP) · you
```

### Triggers and the job queue

- The git `post-commit` and `post-rewrite` hooks, agents' commit and turn-end hooks,
  `archer review` and the MCP server's `request_review` all add jobs.
- The queue is stored in SQLite and survives restarts. A job is identified by repository,
  commit (or a hash of uncommitted changes) and pipeline version, so running one twice is a
  no-op.
- Commits that queue up while a review runs are joined into one range when the worker
  takes the first of them, so reviews keep up with an agent that commits faster than they
  finish. A job for a commit that was amended or rebased away is cancelled.
- An agent's linked worktree is often removed before its commits are reviewed. They stay in
  the repository it shared, so they are reviewed from another worktree of it, the main one if
  there is one. Uncommitted changes are gone with their worktree, so their review is
  cancelled. See [data-model.md](data-model.md#worktrees-that-are-gone).
- One worker thread runs one job at a time, so one model call runs at a time. It looks up
  the model's exact digest before each job, so a model pulled again under its tag while
  Archer runs reviews, and is cached and recorded, as the new one. While the
  model server is unreachable, or the global config cannot be read or is invalid, jobs
  wait in the queue without spending an attempt: the worker puts the job back unrun, says
  why once, and checks again after a growing delay. A repository's config that cannot be
  read or is invalid is ignored with a warning instead, because a clone controls it and
  must never be able to stop Archer.
- The worker claims only jobs of the current pipeline version. When the engine starts, it
  moves every queued or running job of an older version to the current one, or cancels it
  when a job of the current version for the same target exists.
- A model server that stops answering while the context is built, so that the rules of
  instruction files or notes found by meaning are missing, makes the job retry later: a
  review without them would be recorded as done and never repeated.
- Every event is appended to a spool file, and the sender then wakes the engine through
  its socket to drain it. When Archer is not running, the spool keeps the events until its
  next start.

### Context engine

Builds a small, deliberately chosen context for each review. Of a merge commit, the change
is only what the merge changed itself, not what it brought in from another branch:

| Source | Purpose |
| --- | --- |
| Diff | The change, with whole surrounding functions and a line number on every line |
| Symbols, callers, definitions | What changed and where it is used (tree-sitter index) |
| Tests | Tests covering the changed files |
| Line history | Earlier commits on the same lines |
| Intent | What the author was asked to do (agent session, commit message, linked issue) |
| Project rules | `CLAUDE.md`, `AGENTS.md`, Cursor rules, `GEMINI.md`, contributor docs |
| Notes | Archer's own markdown notes: invariants, decisions, conventions, known traps |
| Static analysis | Output of linters and type checkers on changed files |
| Past findings | What was already reported or rejected on these files |

A budgeter packs these into the model's context window. Code is retrieved by structure;
embedding search is used only for prose.

### Review engine

[review.md](review.md) has the design.

1. **Triage.** Rules skip changes with nothing to review, and tag what a change touches.
   No model.
2. **Screening.** For each of 13 kinds of defect, one yes or no question, answered with a
   probability. Compared with what the kind is usually answered, it says how suspicious the
   change is of it. All questions about a call share one prompt prefix, so the model reads the
   context once.
3. **Investigation.** The 3 most suspicious kinds get one call each, which writes one finding.
4. **Grounding.** The quoted evidence must exist in the diff the model was shown. Context
   is reference material, so a finding about a line shown only as context is dropped.
5. **Verification.** One yes or no question about each grounded finding gives its confidence.
   A finding that was not verified is never delivered.
6. **Merge.** Findings about the same lines become one.
7. **Whole-change pass.** For risky or cross-file changes: the model plans up to 4 lookups,
   then answers, unless it planned none and one call already read the whole diff.
8. **Gate.** Per-repository minimums of severity and confidence decide what is delivered
   and what only goes in the report. What is unlikely to be real, under 0.2, is discarded.
9. **Refutation**, off by default. A second call must show a failing input, or quote the
   code that prevents the defect, before a deliverable finding is kept or dropped.

With `model.provider` set, a hosted model reviews instead: one question takes the place of steps 2,
3, 5 and 7, and refutation does not run. The model gets a read-only copy of the reviewed commit's
files, made for the review and deleted after it. [review.md](review.md#the-hosted-review) has the design.

### Request check

Off by default. Like the hosted review, it sends code away: it asks a hosted model whether a
finished Claude Code turn did what the user asked, and keeps the gaps nobody admitted. It has
a thread, tables and a command of its own, because it judges a turn, not a commit, and must
never hold up a review. [review.md](review.md#the-request-check) has the design.

A job has a time budget, 4 minutes by default. The calls of the plan are asked riskiest
first, and no model call outlives the budget but the riskiest call's essential work, its
screening and its most suspicious kind; what the budget leaves no time for is skipped and
reported, and the job is done with what it found.

### Findings store

Each finding has a fingerprint that does not depend on line numbers, and a lifecycle: open,
delivered, accepted, fixed, rejected, snoozed, stale. A rejected finding never comes back.

### Delivery

- **Agents:** pushed through each agent's hooks; pulled through an MCP server
  (`list_findings`, `resolve_finding`, `request_review`, notes tools).
- **Editors:** a small language server shows the findings to act on as diagnostics where
  their code is now, with quick actions that record your verdict on them. SARIF export.
- **You:** the live terminal, plain CLI commands, and, when you turn them on, desktop
  notifications for critical findings and git notes that show each commit's review in
  `git log`.

### Learning

- Accepted, rejected and missed findings form a per-repository bug memory, seeded from the
  repository's existing fix commits.
- Similar past cases are shown to the model as worked examples.
- Thresholds, prompt variants and example selection are tuned as running experiments.
  Confirmed fixes and the user's own verdicts are weighted above an agent's verdict.
- Each miss is diagnosed (pass did not run, finding was filtered, context was missing, or
  the model missed it) and the diagnosis changes the matching part of the pipeline.
- General patterns are shared across repositories as descriptions, never as raw code.

## Crates

| Crate | Role |
| --- | --- |
| `archer-core` | The engine: queue, context, review passes, findings, learning |
| `archer-cli` | The `archer` binary: its commands, the MCP server, the language server and the live terminal |
| `archer-evals` | The eval runner, which drives the `archer` binary on `evals/cases/`; never shipped |

More crates will be split out of `archer-core` when a boundary becomes clear, not before.

## Runtime

- **Synchronous, with threads and channels.** One user, one model queue and a few sockets
  do not need an async runtime. Leaving one out keeps the binary small and its start-up fast
  enough for the 50 ms hook budget.
- **Git through the `git` command.** This respects the user's own git configuration and
  needs no C library. Each command stops after 60 seconds.
- **One trait for model backends,** implemented by Ollama and by the hosted models, which are
  asked through the user's own `claude` or `codex`, so Archer holds no key and speaks no TLS, and in
  tests by a replay backend that serves the responses a test records for it. Only
  `archer-core`'s test builds compile it. Its embedding counterpart, `ReplayEmbedder`, and
  the `ModelError::NoRecording` it returns are public only behind `archer-core`'s
  `test-support` feature, which only `archer-cli`'s dev-dependencies enable, so the shipped
  binary carries neither.
  A backend answers a prompt with JSON (`chat`) or a yes or no question with the probability
  of yes (`ask_yes_no`). The second is refused by default, for a backend that cannot see
  probabilities.
- **Model output is checked by deserializing it** into strict types: unknown fields are
  rejected and values are range-checked. A call that asks for JSON also sends its schema to the
  model.
- **Dependencies for the core loop:** `clap`, `rusqlite` (bundled SQLite), `serde` and
  `serde_json`, `toml`, `ureq` (blocking HTTP to Ollama, without TLS, since Archer speaks
  only to the model server), `thiserror`, `blake3` (fingerprints and content hashes), and
  `tempfile` for tests only. `serde_json`'s `preserve_order` feature sends each JSON
  schema to the model with its properties in the order written, so the model quotes its
  evidence before it judges. `archer-cli`'s tests also read Archer's database with
  `rusqlite` directly.
- **Dependencies for the context engine:** `tree-sitter` with `tree-sitter-rust`,
  `tree-sitter-python`, `tree-sitter-go`, `tree-sitter-javascript` and
  `tree-sitter-typescript`, to parse code by its structure for the code index. `rusqlite`'s
  `array` feature lets a query take a tree's blob ids as one parameter. `rustix` puts each
  analyzer in a process group of its own, so a time limit stops everything it started, waits
  for the analyzer without reaping it, so that the group it stops is never one whose number
  was reused, and checks that Archer's cache folders belong to you. The eval runner uses it
  to stop the engine it started, however the runner ends.
- **Dependencies for the live terminal:** `ratatui`, which lays out and draws the screen,
  diffing each frame so only what changed is written, and tests it on a backend in memory,
  and `crossterm`, its backend, which switches raw mode and the alternate screen and reads
  keys. `crossterm` keeps its default features, which `ratatui`'s backend turns on anyway.
  Only `ratatui`'s `crossterm` backend is built, and its `unstable-rendered-line-info`
  feature counts the rows a wrapped finding takes, so that scrolling stops at its end.
  `signal-hook`, already a dependency of `crossterm`, catches the signals that would kill
  the screen in raw mode, through its flag API, which needs no `unsafe`. `rustix`'s
  `termios` feature, turned on in `archer-cli` alone, compares the terminal's foreground
  process group with Archer's, so that a screen never starts in the terminal's background.

Events, the database schema, findings, the install manifest and file locations are
specified in [data-model.md](data-model.md).
Settings and their safe layering are specified in [configuration.md](configuration.md).
The commands are described in [commands.md](commands.md).
What the reviewer reads besides the diff, and how it is gathered, is in [context.md](context.md).
How findings reach agents, and the Claude Code and Codex hooks, are described in [agents.md](agents.md).
How the code is built and tested is in [development.md](development.md).

## What is built

Phase 1 built the loop from a commit to a finding in front of Claude Code or you. Phase 2
built the context engine that every review reads. Phase 3 built the review engine that turns
it into findings worth an agent's time. Phase 4 built delivery: the MCP server, the Codex
adapter and the registration of both agents, the language server, the live terminal,
SARIF export, desktop notifications and git notes. Against the design
above:

- **Triggers and the job queue:** built, with the git hooks, Claude Code's and Codex's
  hooks, `archer review` and `request_review` as triggers, and queued commits joined into
  one range.
- **Context engine:** every source in the table above, read from the code under review and
  packed into the model calls of the review by `context::assemble`, and shown by
  `archer context`. Lockfiles, vendored, binary and generated files, and files matched by
  `.archerignore`, are left out, and a review reads at most 8 MiB of diff, and 1 MiB more
  of changes to `.archerignore` and `.gitattributes`.
  `.archerignore`, `.gitattributes`, the notes and the repository's `.archer/config.toml`
  are read from the commit before the change, or from nothing for a change with nothing
  before it, so no change decides its own review. The budgeter's
  split and order are in [context.md](context.md#fitting-it-into-the-context-window).
- **Review engine:** 13 kinds of defect, defined as data in `review/kinds.rs`, each of a
  correctness, a security or an intent pass, which says when it is asked about. A job loads
  its repository's config as the commit before its change records it, assembles its target's
  context exactly as `archer context` does, and for each planned call screens for every
  kind, investigates the 3 most suspicious and verifies what they find. Every prompt of a
  planned call shares a system message and the start of the user message, and has its own
  task at the end. The model's output is validated strictly, each finding is grounded in the
  diff of its own call before it is verified, and the call's prompt bytes and token count
  refine the model's bytes-per-token ratio. Every review call's answer is cached on its
  exact request, so a retried review makes no call twice. A source that fails, such as an
  analyzer out of time or the model unable to extract rules, is reported and the review goes
  on. Triage skips a change with nothing to review before its context is assembled, and
  records the tags and risk of the others. The security pass runs only when a changed file
  is neither a test nor prose. The intent pass runs only when the intent holds a request
  from the agent's user, a commit message or a linked issue, or on a call that reads a
  scoped note. A risky or cross-file change then gets the whole-change pass: the model reads
  the whole diff and plans up to 4 lookups, which Archer answers from the reviewed commit,
  the code index, the notes and the line history, and a second call reports what the change
  breaks elsewhere, grounded in the whole diff. With no lookup to answer, and the whole diff
  read by one call of the plan, the second call is not made. Its findings are verified as
  any other. The lookups borrow the job's database connection from the call cache between
  model calls. The findings of every call and pass about the same lines are merged into one,
  which mentions the analyzers' warnings on its lines. A job records every model call it
  made, even when it fails, with the kind it asked about and the probability it was
  answered, each pass's own report of each finding it stored, and the claims it discarded,
  and plans a run of it again with the bytes per token it planned with first. The gate
  stores each finding as `deliver` or `report` by `delivery.min_severity` and
  `delivery.min_confidence` (0.5), after merging, and discards one under 0.2; a merged finding holds the severity
  and confidence of one claim, so it is delivered only when one claim passes alone; only
  `deliver` findings reach an agent; a finding whose title, or a run of 40 characters of
  whose body outside its quotes of the change's code and of changed paths, or of 60 for the
  commit message, branch and linked issue, the diff or a context item already holds word for
  word, as a planted instruction would dictate, the user's requests, notes and rules aside
  for a body's prose, is only reported, then and on every later review while the finding
  reads as that claim; the titles of past findings count only when they were dictated. With `review.refute` on, which it is not by default,
  each finding that would be delivered, at most 5 per job, then gets one more call that must
  show how it fails or quote the code after the change that prevents it: a refuted finding
  is stored but only reported, with the quote, and one the model cannot settle is kept one
  severity lower and gated again. The job's time budget, `review.time_budget_secs`, counts
  from when it starts, on a monotonic clock: the calls are asked riskiest file first, then
  most changed lines, and recorded in the plan's order. The riskiest call is always screened
  and its most suspicious kind investigated and verified, but within the budget on the
  smaller calls that replace it when its prompt is cut; every other model call may take only
  the time left, and none starts with under 10 seconds left unless the call cache answers
  it. A timeout is a cut only when the clock shows the deadline came. What the budget cuts
  is recorded as skipped for time and counted in the job's summary, and the job is done,
  unless the model server was asked and answered nothing, which is retried. A finding the budget
  leaves unrefuted keeps its gate.
- **Findings store:** built, with fingerprints, verdicts, snoozes and the lifecycle but for
  one rule: Archer does not yet mark a finding `stale` after 30 days with no action. Once a
  commit or range is reviewed, or skipped by triage, the worker closes the repository's
  earlier findings whose code is gone from the reviewed commit, the `HEAD` of every worktree,
  the default branch and every local branch that had it: `fixed`, or `stale` when their file
  was deleted, both with a verdict of actor `archer` that you can take back. It reads the files from git, asks no model, and takes at most about 10
  seconds. [data-model.md](data-model.md#lifecycle) says what it notices and what it does
  not. A failure is reported and never fails the review.
- **Delivery:** Claude Code's and Codex's hooks, the CLI, SARIF export with `archer export`, the MCP
  server with `list_findings`, `get_finding`, `request_review`, `search_notes` and, for the
  agent named by its `--agent`, `resolve_finding` and `propose_note`. With
  `delivery.desktop_notifications` on, which only your global config can do, a review that
  stores a new critical finding that is delivered shows one desktop notification, with
  `osascript` or `notify-send` once its findings are stored, stopped after 2 seconds so
  that it never holds up the next review. With `delivery.git_notes` on, which
  only your global config can do, a finished review also writes a note on each commit it
  covered under `refs/notes/archer`, through `git notes add --force` in the reviewed
  worktree once it is checked to belong to the reviewed repository, stopped after 5
  seconds; each commit of a range gets the range's findings in its own files. A note that
  cannot be written is reported, never retried, and never fails the review, and
  `archer uninstall` leaves the ref. The language server, `archer lsp`,
  shows a worktree's findings to act on in the documents an editor opens, each placed by
  finding the code it quotes in the editor's text; it keeps one read connection to the
  database and checks SQLite's `data_version` every 2 seconds to republish when findings
  change, reading stdin on a thread of its own so its loop stays synchronous. Its quick
  actions snooze, reject, accept or mark fixed a finding through the helpers `archer snooze`
  and `archer resolve` use, writing on a connection opened for the action, and Reject asks
  the editor for a reason with a request of the server's own, whose answer the loop routes
  back by id. The live terminal, `archer ui`, lists the findings to act on in the
  repository as `archer findings` does, shows one as `archer show` does, and records your
  verdicts and snoozes through the helpers `archer resolve` and `archer snooze` use. A key
  turns the screen's state into the next state and an effect, in a pure function, and the
  command carries the effect out, so the screen holds no logic. It reads the findings again
  after each change, and when SQLite's `data_version` changed or a snooze ended, checked
  every 2 seconds, on one connection it keeps open. The command reads the code around the
  finding shown from the reviewed commit, on a thread of its own so that a slow git never holds
  up a key, and passes it to the drawing. A guard enters raw mode and the
  alternate screen and leaves them when dropped, a panic hook leaves them too, and SIGTERM,
  SIGHUP, SIGINT and SIGQUIT end the screen as its quit key does, so every exit restores the
  terminal. Without a terminal, in the terminal's background, or with `--json`, it prints
  what `archer findings` prints.
  `archer` itself, in the foreground of a terminal, shows the live screen: the engine runs
  on a thread of its own and sends each activity over a channel that never blocks it, and
  the screen shows the review in progress, from the stage progress the job reports as it
  begins triage, its context and each model call of its passes and refutation,
  `archer ui`'s list of findings across every repository, and the activity log with what
  agents did, read from the deliveries and verdicts when `data_version` changes. The stage progress is not printed as a line. Its
  keys and terminal handling are `archer ui`'s; `q` stops the engine through its stop
  handle once the running review has finished, and Ctrl-C leaves at once, as before.
  `archer init` registers the MCP server with Claude Code through `claude mcp add`, in
  local scope for the worktree, and offers a block of instructions for Claude in the
  worktree's `CLAUDE.local.md`. `archer init --codex` adds Codex's hooks to
  `$CODEX_HOME/hooks.json`, registers the MCP server through `codex mcp add`, and offers
  a block in `$CODEX_HOME/AGENTS.md`, once for every repository, recorded in a user-level
  manifest in the state directory. One editor of agents' JSON hook settings serves both
  agents, keyed by each agent's schema, and one runner of an agent's command-line program
  serves both registrations. Editor extensions are not built. Cursor and Gemini
  CLI get no adapter (see the [roadmap](#roadmap)); they use the MCP server, and the git
  hooks review their commits.
- **Learning:** not built, and next. What exists for it: a rejected finding is not raised
  again, and each review records its model calls, each pass's report of each finding and
  the claims it discarded, for learning to read.

The modules of `archer-core`, as `crates/archer-core/src/lib.rs` declares them. The crate
exports only what `archer-cli` and `archer-evals` use, and the types those items' signatures
expose; every other module and item is private to the crate, marked (private) below:

| Module | What it does |
| --- | --- |
| `actionable` | Which findings you can act on now, the default selection of every command and server that lists them |
| `agent` | The coding agents an event, a verdict or `archer mcp --agent` may name: `claude`, `codex`, `cursor` and `gemini`; only the first two have hooks |
| `closed_set` | The `closed_set!` macro, which declares a closed set of values and their text forms once, and the error for a value outside one |
| `config` | Defaults, the global and repository config files, and environment overrides |
| `context` | Gathering what the reviewer reads besides the diff, every source in [context.md](context.md), and fitting it into the model calls of a review |
| `deliver` | Which findings an agent session sees next, how many rounds of them it may be pushed between two of your prompts, the message it reads, and recognising a shell command that commits |
| `diff` | Parsing unified diffs, leaving out files not worth reviewing, and rendering them with line numbers (private) |
| `engine` | Taking events, running one job at a time on a worker thread, closing the earlier findings whose code is gone, notifying you of new critical findings, writing the git notes of reviewed commits, and reporting what it does |
| `escape` | Making text from outside Archer safe to print on one line |
| `event` | Events and their one-line JSON encoding |
| `finding` | Fingerprints, storage, lifecycle transitions, verdicts and deliveries |
| `git` | Typed access to git, through the `git` command |
| `glob` | Matching paths against patterns in `.gitignore` syntax (private) |
| `index` | The code index: definitions, references and imports of every supported file, keyed by git blob (private) |
| `install` | What `archer init` adds and `archer uninstall` removes, for the repository and, with `--codex`, for Codex; the install manifests |
| `ipc` | Getting events to the engine: the engine lock, the socket and the spool |
| `model` | The Ollama client, the call cache that answers a review call made before, and the replay backends that tests use |
| `number` | Printing numbers, such as `16,384` |
| `paths` | Where Archer keeps its files |
| `process` | Running another program with a time limit and capped output, and stopping everything it started (private) |
| `queue` | The job queue: idempotent enqueueing, priorities, retries and cancellation |
| `review` | Prompts, planning the model calls of a review, output validation, grounding and merging (private) |
| `store` | The SQLite database: connections, transactions and migrations |
| `time` | Points in time, as Unix milliseconds in UTC |
| `truncate` | Cutting text to a budget of bytes without splitting a character, and the mark of a cut (private) |
| `trust` | Whether you let Archer run a repository's own tools, set with `archer trust` |

`archer-cli` has one module per command in `crates/archer-cli/src/command/`, `output.rs`,
which prints text or JSON, and `jsonrpc.rs`, the part of JSON-RPC 2.0 that the MCP server
and the language server share: the message envelope, request ids, error codes and writing a
message in either framing. Each server reads its own framing, one message per line for MCP
and `Content-Length` headers for LSP.

## Roadmap

| Milestone | Scope | Done when |
| --- | --- | --- |
| M1 · Core loop (done) | Engine, queue, git hooks, findings store, Claude Code adapter, `archer init` | A commit is reviewed end to end and no commit is ever blocked |
| M2 · Context engine (done) | Symbols, callers, tests, analyzers, notes, budgeter | The assembled context for a review can be inspected |
| M3 · Review engine (built, being measured) | Triage, questions by kind of defect, verification, refutation, caching | Agents accept at least 40% of delivered findings |
| M4 · Delivery (built) | MCP server, Claude Code and Codex adapters, LSP, live terminal, SARIF, notes | The loop works in Claude Code and Codex, and any MCP client pulls findings |
| M5 · Learning | Lifecycle, suppressions, stats, self-tuning, bug memory | Rejected findings never return |
| M6 · v0.1 (alpha builds only) | `archer doctor`, packaging, docs | First review within five minutes of install |

Cursor and Gemini CLI adapters are not planned for now: Cursor's hook documentation has
moved to a domain we have not verified, and Gemini CLI has been replaced by Antigravity
CLI. Both still work through the MCP server.
