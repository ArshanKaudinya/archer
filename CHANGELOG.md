# Changelog

All notable changes to this project are recorded here.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0-alpha.1] - 2026-12-29

The first alpha, as a build for Macs with Apple silicon or from source: the core loop, the
context engine that gives the reviewer the code, rules and notes around each change, the
review engine that turns them into findings for an agent, and their delivery. The README
lists its known limits, with how often its findings are right. Reviews run on your machine
unless you choose a hosted model. It supports macOS, with Linux best-effort. Findings reach
Claude Code and Codex through their hooks and MCP, any other agent that speaks MCP, editors
through LSP and SARIF, and you through `archer ui`, your shell prompt, desktop notifications
and git notes.

### Added

- `model.provider`, unset by default, has a hosted model review your commits in place of the
  local one: Claude Sonnet through your own `claude`, or GPT-6 Luna through your own `codex`,
  for which a free ChatGPT plan is enough. It asks one question a commit and needs no Ollama.
  The model reads the files of the reviewed commit itself, in a read-only copy, and must trace
  each bug before it reports it. Of 23 commits that put back a bug of this project, GPT had a
  finding on 22; on 55 ordinary ones, 4 of its 6 findings of medium severity or higher held up.
  It sends each change and its context to that model, which can read the commit's other files,
  so only your global config turns it on. To spare your plan it is shown only the lines near each
  change, what it opens is capped, and uncommitted changes wait for their commit. A commit costs
  from about 15 cents with Claude, and a free ChatGPT plan covers a limited number. The engine says what a review cost when the
  program does, and `archer-evals --provider` measures it.
- `archer reviewer` shows who reviews your commits, and `archer reviewer codex`, `claude` or
  `local` chooses, without editing the config by hand.
- A new Claude Code or Codex session tells you when your commits are not being reviewed, because
  the engine is not running or the last review failed, as when a plan's limit is reached.
- The request check, off by default, tells you what you asked an agent for, did not get and were
  not told of. When a Claude Code turn that made commits ends, it compares them with your
  request, the commit messages and the agent's last message. `archer gaps` lists what it finds,
  `archer gaps dismiss` takes one off the list, and your next prompt brings it to Claude, who is
  asked to tell you. It sends your requests and commits to a hosted model, so only
  `request_check.enabled` in your global config turns it on, and `request_check.provider`
  chooses Claude or GPT: by default the one that reviews your commits, or else Claude.
- `archer` runs the engine in a terminal of its own. It reviews each commit with a local
  model served by Ollama and prints what it reviews and finds. Events that arrive while it
  is stopped are saved and reviewed when it next starts. An event git fails on in its
  repository is reported as rejected, so it never holds up the events after it.
- `archer init` sets up a repository. It installs `post-commit` and `post-rewrite` git hooks
  that report each commit in under 50 ms and never fail it. A hook you already had still
  runs after Archer's, and for husky, pre-commit and lefthook it prints the line to add
  instead.
- `archer init` also adds Archer's hooks to the worktree's Claude Code settings,
  `.claude/settings.local.json`. It keeps everything else in the file, and keeps a file it
  creates out of git for as long as the file is there.
- `archer init` registers Archer's MCP server with Claude Code for the worktree, through
  `claude mcp add --scope local`, and leaves a server named `archer` that is not this
  Archer's alone. Neither `init` nor `uninstall` runs `claude` at all while the
  repository's `.mcp.json` defines one, which `claude mcp get` would start; `uninstall`
  then keeps Archer's server and prints the command that removes it. They run only a
  `claude` from outside the repository, with only those folders on its `PATH`. Without
  `claude`, or when it fails or hangs, `init` prints the command to run by hand. A server
  Archer registered for an `archer` that has moved is registered again. `--no-mcp` skips the
  registration. `archer uninstall` removes the server only while it is still the one Archer
  added, and keeps it, with the command to run, when it cannot tell. `archer uninstall
  --forget-mcp` drops the record without running `claude`, for a server that is already gone
  or a repository that has moved.
- `archer init` offers to add Archer's instructions for Claude Code to the worktree's
  `CLAUDE.local.md`, between marker comments, keeping the rest of the file. It asks on a
  terminal; `--instructions` and `--no-instructions` answer for scripts. `archer uninstall`
  removes only a block Archer wrote, and keeps the file out of git while it is there.
- Claude Code integration. Claude's own commits are reviewed first, and their findings wake
  Claude as soon as the review is done. A command counts as Claude's commit when the
  commit was made while it ran, unless its `git commit` was given `--dry-run`, `-h`,
  `--help` or an option that implies a dry run, so a dry run or a help page never claims
  your own. Findings Claude has not seen arrive at the
  end of its turn and with your next prompt. Claude records its verdicts with `archer
  resolve --agent claude`. The hooks act only in repositories where `archer init` has
  finished and `archer uninstall` has not run since, including one where `init` could only
  print the hooks to add by hand.
- Archer pushes at most 2 rounds of findings on an agent session's own changes into it
  between two of your prompts, so it never keeps an agent fixing and committing without end.
  After that, a commit's review no longer wakes Claude and the Stop hook lets it stop; the
  findings stay open in `archer findings`, Claude Code shows you one line saying so, and
  your next prompt starts the count over and brings them. The `delivery.max_rounds` setting,
  from 1 to 10, changes the limit, and a repository may lower it but not raise it.
- `archer init --codex` sets Archer up for Codex, once for every repository where Archer
  is installed: it adds Archer's hooks to `$CODEX_HOME/hooks.json` (`~/.codex/hooks.json`
  by default), keeping everything else in the file, registers Archer's MCP server with
  `codex mcp add` when Codex's `config.toml`, which Archer only reads, has no server named
  `archer`, and offers Archer's instructions in Codex's own `AGENTS.md` unless Codex reads
  `AGENTS.override.md` instead. It notices hooks set in `config.toml` and hooks turned off
  there. Codex's commits are tagged as Codex's, by the rule for Claude's; Codex does not
  say how long a command ran, so its output, read in any shape, must also hold git's
  summary of the commit, unless the commit was quiet or nothing was printed. Its `Stop` hook
  waits up to 20 seconds for the review of the session's last commit and keeps Codex
  working on findings it has not seen, within the same rounds limit, and a new session
  gets them as context. Each time a hook is added or changed, `init` reminds you to trust
  it in Codex's `/hooks`. Plain `archer init` names `--codex` once when `codex` is on your
  `PATH`. `archer uninstall --codex` removes the hooks and instructions, and, while
  `config.toml` holds Archer's server, says how to remove it, which Codex has no command
  for; plain `archer uninstall` leaves them, with a notice. What `init --codex` adds is
  recorded in a user-level install manifest in Archer's state directory, with Codex's
  folder, and both commands refuse a `CODEX_HOME` that names another, or whose path is
  not valid UTF-8, before anything changes. `archer hook codex
  <event>` is the command the hooks run.
- `archer uninstall` removes exactly what `archer init` added and keeps anything you have
  changed since. It finds Archer's git hooks in the directory `init` put them in, even
  after `core.hooksPath` changed, as husky's install changes it, and leaves a hook that
  another tool put in place of Archer's without a word.
- `archer mcp` serves this worktree's findings over the Model Context Protocol, so any agent
  that speaks MCP can pull them: `list_findings` lists them as `archer findings` does, and
  `get_finding` shows one in full. `request_review` asks for a review as `archer review`
  does and answers within a couple of seconds, and `search_notes` finds the repository's
  notes by meaning, or by words when the embedding model is unavailable. Started with
  `--agent <name>`, it also offers `resolve_finding`, which records that agent's verdict by
  the rules of `archer resolve --agent`, and `propose_note`, which writes a proposed note
  into `.archer/proposed-notes/`, uncommitted. No review reads a proposal until you move it
  into the notes folder, so an agent cannot steer the review of its own changes. Model text
  and note text read as claims or data to check, as in the hooks' messages.
- `archer lsp` is a language server that shows this worktree's findings in your editor, on
  the lines whose code each one quotes, wherever that code has moved since the review. A
  finding to be delivered is a warning and a report-only one information, and the marks
  follow new reviews and verdicts within a couple of seconds. Each mark's quick fixes snooze
  the finding for a day or a week, reject it with a reason you pick, accept it or mark it
  fixed, as your verdict by the rules of `archer resolve` and `archer snooze`. The README
  shows the setup for Neovim and Helix.
- `archer ui` is a screen of this repository's findings to act on, worked from the keyboard:
  move with the arrows or `j` and `k`, Enter shows a finding in full, `a` accepts, `f` marks
  fixed, `r` rejects with a reason you type, and `s` and `S` snooze for a day or a week.
  Each is your verdict by the rules of `archer resolve` and `archer snooze`, and a refusal
  shows their message. The list follows new reviews and verdicts within a couple of seconds.
  It restores the terminal however it ends, even on a crash or on SIGTERM, SIGHUP, SIGINT or
  SIGQUIT, which exit with 128 plus the signal's number, exits as soon as its terminal
  closes, and without a terminal, in the background (`archer ui &`), or with
  `--json`, prints what `archer findings` prints.
- `archer` in a terminal shows a live screen instead of a scrolling log: a header with the
  model, the queue and what the engine does; the review in progress, with its commit's
  subject, its stage (triage, context, screening, investigation, verification, refutation),
  how long it has run, its model calls and the time it has left; the findings to act on in
  every repository, with `archer ui`'s keys; and the activity log, with each finding sent to
  an agent's session and each agent's verdict and reason. Tab moves between the findings and
  the activity, `?` lists the keys, `q` asks before it stops the engine, and Ctrl-C stops at
  once as before. `--plain`, `--json`, output that is not a terminal, or running in the
  background, as with `archer &`, prints the lines as before.
- `archer status` shows whether the engine, the model and the queue are working, and what to
  do when one is not.
- `archer status --count` prints only how many findings you can act on in the repository, or
  nothing when there are none, for a shell prompt; `docs/commands.md` has the lines for
  bash, zsh and fish. It never waits for the database, never writes to stderr and always
  exits 0. With `--json` it prints `{"v": 1, "count": 3}`.
- `archer findings`, `show`, `resolve` and `snooze` list this repository's findings (or
  every repository's with `--all-repos`), print one in full, record your verdict on it, or
  hide it for a while. A verdict's reason holds at most 2,000 characters and no control
  character but newline and tab, however it is given.
- `archer export --sarif` writes this repository's findings as SARIF 2.1.0, to stdout or
  atomically to a file with `--output`, keeping the permission bits of a file it replaces,
  for VS Code's SARIF viewer and GitHub code scanning.
  It picks findings as `archer findings` does, and a finding keeps its identity in code
  scanning when its lines move.
- With `delivery.desktop_notifications = true` in your global config, a review that finds a
  new critical bug shows one desktop notification, with `osascript` on macOS or
  `notify-send` on Linux, naming the most confident finding and how many more there are. It
  is off by default, never holds up a review, and a repository's config may turn it off but
  never on.
- With `delivery.git_notes = true` in your global config, a finished review writes a git
  note on each commit it reviewed, under `refs/notes/archer`: Archer's version, the model,
  and each finding with its explanation, escaped, or `No findings.`, so that `git log
  --notes=archer` shows each commit's review. Each commit of a range reviewed together gets
  the range's findings in its own files. It is off by default, a repository's config may
  turn it off but never on, a note that cannot be written never fails or holds up the
  review, Archer never pushes the ref, and `archer uninstall` leaves it and says how to
  delete it.
- `archer review` asks for a review of a commit, a range or your uncommitted changes.
- The engine says whether each report queued a review, joined an existing one or was already
  reviewed, and `archer review` tells you when a commit or range was already reviewed
  instead of sending it again.
- Commits that queue up while a review runs are reviewed together as one range, so reviews
  keep up with a fast agent. The engine says `joined   3 commits into 4abc2bb..3c697c4`, the
  hook of the range's last commit wakes Claude with the range's findings, and `archer
  review` counts each commit as reviewed.
- A review asks the model about 13 kinds of defect, one at a time: wrong conditions, missing
  values, units, swallowed errors, leaked resources, races, repeated effects, stale state,
  broken contracts, injection, missing authorization, exposed secrets, and code that
  contradicts what was asked. It asks how likely the change has each, compares the answer with
  what that question is usually answered, and looks into the 3 most suspicious. On the two
  eval sets nothing was tuned on, this finds as many defects as the three passes it replaces
  did, 13 of 47 against 14, and 13 of the 16 findings it delivers are real, against 14 of 28.
- A finding must quote code the model was shown, or it is dropped, and a finding you reject is
  never raised again. A quote may leave lines out between whole lines of the change; the
  finding is then about the code from the first quoted line to the last. An answer that breaks its schema is asked for again once, above
  temperature 0 so that it is not repeated, and the review goes on without it when the second
  is invalid too.
- Each finding's confidence says how likely it is to be a real defect. The model is asked
  whether the finding is real, and the confidence is worked out from the probability of its
  yes and how suspicious the kind of defect was, with numbers measured on the development set.
  A finding that could not be checked this way is never delivered. The numbers of findings
  stored before are kept as they were.
- The security kinds are asked about when a change touches a file that is neither a test nor
  prose. Contradictions are looked for when the review has your request to the agent, a commit
  message, a linked issue or a scoped note.
- Archer needs an Ollama that reports token probabilities (logprobs), 0.12.11 or later. With
  an older one, reviews fail and `archer status` says to update it.
- Archer closes a finding once its code is gone. After each review of a commit or a range, it
  looks for the code every earlier finding quotes at the reviewed commit, at the `HEAD` of
  every worktree, at the tip of the default branch and at the tip of every local branch that
  has a commit it was reported in. When it is in none of them, nor moved to another file, the
  finding becomes `fixed`, or `stale` when its file was deleted, so it no longer waits in `archer
  findings`, the screens, your editor or `list_findings` until someone closes it by hand. A
  fix on a branch that is not merged closes nothing while the branch the bug is on has it, and
  a fix that arrives with a merge is noticed at the next review. The engine names what it
  closed, as `closed   #12, #15: the code they quote is gone`, and the `summary` of its
  `job_finished` JSON counts it as `fixed` and `stale`. Not noticed: a fix that leaves any
  of the quoted lines in the file, such as one that only removes the `try` around a call, and
  the fix of a finding whose commit was amended, rebased or squashed, or that only
  uncommitted changes have had. A quoted line that was reworded, or whose comment changed,
  counts as fixed though the defect may still be there.
- `archer resolve 12 accepted` takes back a finding that Archer closed, and Archer does not
  close it again. `archer show` says who gave the last verdict on a finding and why, and its
  JSON has it as `last_verdict`.
- A finding seen again in uncommitted changes keeps the commit it was found in, instead of
  reading as uncommitted.
- For risky or cross-file changes, a whole-change pass looks up callers, files, notes and
  history to find what the change breaks elsewhere: a caller not updated, a schema change
  with no migration, a setting with no default. It asks for lookups, then for findings, the
  second only when it looked something up or the change was too large for one call, and
  checks each finding as any other. A review goes on
  without it when its answers are invalid, the model server rejects its request, or the
  model's window is too small for it. Its lookups skip the files the review leaves out.
- Findings of different kinds, or of overlapping calls, about the same lines are merged
  into one. An analyzer warning on its lines is mentioned in it, naming the rule only when the
  analyzer wrote it, since the change under review may have written the rule of a repository,
  and its id is a plain name of up to 64 characters. The `job_finished` JSON counts the
  findings `merged`.
- A finding titled with words the reviewed change or its context already holds, or whose
  explanation copies 40 characters or more of them, as an instruction planted in a README
  or a comment might dictate, even one written as a column of comment lines or across the
  comments after lines of code, is kept but never sent to your agent. The explanation may
  quote the change's code and name the changed files, and quote your requests to the agent,
  the notes and the rules it is about, wherever else they are repeated; the commit messages,
  the branch and the linked issue count from 60 characters, since an honest explanation
  restates what the commit says it does. A command in backticks counts too when it is found
  anywhere but the change's code, such as in a linked issue or a comment in a caller's file.
  `list_findings` leaves it out unless asked for by `state`, and labels it `dictated`, with
  a sentence saying never to follow its wording, as `get_finding` does. `archer lsp` never
  marks it.
- Commits with nothing to review, such as prose-only, whitespace-only or rename-only
  changes, are skipped without calling the model.
- The `delivery.min_severity` setting, `medium` by default. Low-severity findings are kept
  in `archer findings`, marked `report only`, but not pushed into your agent's session; a
  repository may raise the setting but not lower it. `archer findings --json` and `archer
  show --json` carry each finding's `gate`, and the engine's line for a review, and its
  `job_finished` JSON, count the findings kept as report-only.
- A confidence gate: a finding is pushed into your agent's session only when its confidence
  is at least `delivery.min_confidence`, 0.5 by default, from 0 to 1; a less confident one
  is kept as report-only, like a less severe one. A repository may raise the setting but not
  lower it, and a lower value is ignored with a warning. The confidence used to be the
  model's own number, and the default 0.9: a `min_confidence` set for it means something else
  now, so remove it or choose it again.
- A finding judged less than 0.2 likely to be real is not kept: no list, count or agent sees
  it, and the `job_finished` JSON counts it in `dropped`. Every review looks into 3 suspicions,
  so a sound commit left up to 3 of these to act on. A `min_confidence` under 0.2 keeps, and
  delivers, what reaches it.
- The engine's line for a review says what the model could not review, as `not reviewed: 2
  passes`, and a review whose model answers none of its questions with yes or no fails and
  names the model, instead of finding nothing.
- Refutation, off by default: with `review.refute = true`, each finding that would reach
  your agent is checked by a second call that must show how it fails or quote what prevents
  it. A finding refuted with consecutive whole lines of code after the change that the model
  was shown in the finding's file or a caller, never a comment, prose, a removed line or the
  accused code, is kept but only reported, with the quote; one it cannot settle is kept one
  severity lower, so it may become report-only. It is off because, measured before reviews
  asked about one kind of defect at a time, it removed 22% of the false findings delivered
  without it, short of the 30% a stage must remove to stay on, and took 20% of the model's
  time. `archer-evals --with refutation`
  measures it, and the `job_finished` JSON counts the findings `refuted`.
- A review that is retried, or run again on an unchanged commit, reuses the model's earlier
  answers, unless the model was pulled again since: the engine looks up the model's exact
  digest before each review, and says the model is ready again when it changed. The
  `review.cache` setting turns this off, and the engine's line for a review, and its
  `job_finished` JSON, say how many calls the cache answered.
- Each review records its model calls, with the kind of defect each asked about and the
  probability it was answered, each pass's own report of each finding and the findings it
  discarded, for Archer to learn from later. A finding you rejected stays
  suppressed when a later review words it from another pass, as long as one of the passes
  quotes code it was ever reported under, and a rejection no longer hides another pass's
  finding merged with it. The engine warns, as `calls_not_kept`, when a failed review's
  calls could not be recorded either.
- Each review has a time budget, 4 minutes by default, spent on the riskiest files first:
  the riskiest call is always screened and its most suspicious kind of defect looked into,
  no other model call outlives the budget, even those that replace that call when its prompt
  was cut, and what was not done in time is skipped and the review is done with the findings
  it has; a finding it had no time to refute is delivered unrefuted at its gate. A review
  that runs out of time without one answer from the model server is retried, as a stuck
  server is a fault. The engine's line for a review says what it could not do in time, as
  `out of time: 3 calls cut`, and so does its `job_finished` JSON, as `out_of_time`; a
  forced review of the same commit asks the model only for what was not done. The
  `review.time_budget_secs` setting changes it, and a repository may lower it but not raise
  it. `archer-evals` reports how many jobs ran out of time.
- `archer-evals compare <before.json> <after.json>` compares two `--json` reports of the eval
  suite: their totals, each case whose outcome changed, and whether the difference is more
  than noise, by an exact sign test in which each case has one vote. Reports now keep an
  `id` of each case, so a case edited between two reports is left out.
- `archer-evals sweep <report.json>` shows the recall, false findings and precision a report
  would have had at other minimums of confidence, without asking the model. Reports now keep
  each finding's `severity`, `confidence` and `dictated`, and the minimums the run used.
- `archer-evals --set paired` runs a new set that holds each of 12 subtle defects in up to
  four commits: alone, beside correct code, beside a decoy and beside a plain defect.
  `archer-evals variants <report.json>` says how often the subtle defect was delivered and
  written up beside each, and whether the difference is more than noise, by an exact sign
  test in which each defect has one vote.
- The eval suite's report gives a 95% interval for recall, for precision and for the share of
  no-bug cases with a false finding, as wide as one run of its cases allows however many
  runs there were. `--json` has them under `intervals`.
- `archer-evals --resume <work>` finishes an interrupted eval suite. Each result is kept in
  the work folder's `results.jsonl` as its review ends, and only the reviews without one are
  done. It refuses a different set, model, stage, case or `archer` binary.
- Reviews read the code around each change: changed symbols, their callers, definitions and
  tests, and line history.
- A code index for Python, JavaScript, TypeScript, TSX, Go and Rust, built on demand and
  kept in Archer's database.
- Reviews read why a change was made: your latest requests to Claude, the commit messages
  and the branch.
- Reviews check changes against the rules in `CLAUDE.md`, `AGENTS.md`, Cursor, Copilot and
  contributor files. A list of rules that breaks its schema is asked for again above
  temperature 0, as a finding is, and reading rules keeps to the review's time budget:
  the files it had no time for are left out of that review and read by a later one, which
  asks only for the pieces of a large file not read yet.
- Notes in `.archer/notes/`: markdown files whose scope puts them in every review of the
  files they cover. They are read from the commit before the change, never from the
  worktree, so neither a change nor an agent can steer its own review with a note.
- Notes are also found by meaning when `nomic-embed-text` is installed in Ollama.
- Reviews read past open and rejected findings on the changed files, with the reasons given,
  leaving out the reviewed change's own.
- Reviews read the warnings of ruff, gitleaks and semgrep on the changed lines, when
  installed.
- `archer trust` lets Archer run a repository's own eslint, tsc and clippy; `--revoke` stops
  it.
- `archer status` says whether the repository is trusted, and `archer init` names the tools
  that need trust.
- `archer context` shows exactly what a review would read, and `--prompt` the messages the
  model gets.
- A `.archerignore` file, in `.gitignore` syntax, lists files Archer never reviews. It is
  read from the commit before the change, as `.gitattributes` is, so a change cannot leave
  itself out of review, and a change to either file is always reviewed, as text, within
  1 MiB of diff of its own that the rest of the change cannot take. A change with nothing
  before it follows neither file, and `git replace` cannot give a commit another parent.
- The `context.github_issues` setting fetches the issue a commit links to with `gh`; it is
  off by default.
- Settings in `~/.config/archer/config.toml`, `.archer/config.toml` in a repository, and the
  `ARCHER_MODEL` and `ARCHER_MODEL_URL` environment variables. A repository's file cannot
  choose the model or the model server, and a review reads it from the commit before the
  change, so neither the change nor an edit you have not committed sets how it is reviewed.
  The agents' hooks read its delivery settings from git too, a commit's from the commit
  before it and the rest from `HEAD`, so an agent cannot change what is pushed to it by
  editing the file.
- Settings `notes.dir`, `notes.embed_model`, `instructions.extra`, `analyzers.disabled` and
  `analyzers.timeout_secs`.
- `--json` output for every command but `archer mcp` and `archer lsp`, which speak JSON-RPC.
  Errors are JSON too, usage errors included, which still exit with status 2 and name a
  missing argument among their causes.
- A README with a quickstart, and docs for the commands, agents, configuration, context,
  review engine and data model, and for the eval suite.

### Changed

- `archer context` and the review's `left_out` name a changed file that was too large or
  took too long to parse. Its changed symbols, the definitions it uses and its tests by
  reference were missing without a word.
- A file the review leaves out is no longer quoted beside the change: call sites,
  definitions and tests from files `.archerignore` matches, generated files, vendored code
  and lockfiles are neither shown to the reviewer nor counted. Before, a file such as
  `secret/prod.env` was shown when it held the name of a changed constant, even with
  `secret/` in `.archerignore`.
- The callers of a changed symbol that name its own type or module, such as `Server::new`,
  come first. Lines that seem to mean another symbol of the same name, such as
  `Limiter::new`, `errors.New` or `json.loads`, are shown only when there is no better one,
  and counted otherwise. When none can be shown, the reviewer is told how many there are.
- When a review is split into several model calls, each call reads the changed symbols,
  callers and definitions of its own piece of the diff, rather than those of every change
  to the same files. A caller that the call's diff already shows no longer takes the place
  of one it does not, and a function the change itself defines is shown to the calls that
  use it without its being in their diff.
- The reviewer is shown where a changed constant is used, and where a changed function is
  passed as a value, as in `pool.submit(handler)`. The code index knows only calls and
  types, so these are found with `git grep`, also when the index knows only calls that seem
  to mean another symbol of the same name.
- The reviewer is shown the short functions and types that changed lines use whole, up to 12
  lines, rather than by their signatures alone, unless the diff already shows them. When
  context has to be left out for room, these definitions now go after the callers beyond the
  first 3 of each symbol, not before.
- An invalid global config holds reviews until you fix it, instead of failing them.
- An invalid repository config is ignored with a warning, so no repository can stop Archer.
- A repository's file with an unknown key in any table it may set, `[review]` included, is
  ignored with a warning.
- A repository's file that sets a key beyond what yours allows, such as
  `delivery.min_severity` below yours or `analyzers.timeout_secs` or
  `review.time_budget_secs` above yours, is warned about, rather than ignored silently.
- Config warnings go to stderr in every command that reads your config, `archer status` now
  included: `warning: …` as text, and with `--json` the engine's `config_warning` line,
  `{"v": 1, "kind": "config_warning", "detail": "…"}`, which replaces the engine's `warning`
  line on stdout and the text `archer context --json` printed.
- A later review of a finding stores its new confidence as well as its severity.
- A finding merged from several passes, or stored on another finding of its review that
  quotes the same code, takes the severity and confidence of one claim, and is pushed
  to your agent only when one claim passes the gate on its own, rather than taking the
  highest severity of one and the highest confidence of another.
- Findings of the same defect from different passes now share a fingerprint, so rejecting
  one suppresses all.
- The reviewer's instructions are split into rules shared by every question and each
  question's own task, at the end of the user message, so later questions reuse the model's
  reading of the change. `archer context --prompt` shows the shared messages and each task (its
  JSON is now version 3, with `user_start` in place of `user`, and the `stage` and `kind` of
  each task), and the `job_finished` JSON counts `passes_not_reviewed`.
- A large hunk, such as a new file, is reviewed in parts cut between definitions, each in
  its own model call.
- A review the model server stops answering part way through is retried later, not done
  without its context.
- Reviews queued before an upgrade run with the current review pipeline, and a commit
  reviewed by an older pipeline no longer counts as already reviewed.
- The engine's line for a review, and its `job_finished` JSON, say how much context it read
  and what was missing.
- The engine's line for a skipped review says why there was nothing to review, and the
  `job_finished` JSON has the review's `triage`: why it was skipped, if it was, what the
  change touches and how risky it is.
- Events, the engine's `event_accepted` JSON and `archer context --json` name the worktree
  `worktree`, not `repo`, and are version 2; the engine still reads version 1 events, so
  those spooled before an upgrade are reviewed.
- Finding JSON names the worktree a finding was last reported in `worktree`, not `repo`, and
  says when a snooze ends as `snoozed_until`; `archer trust --json` names the repository by
  its shared git directory, `git_dir`, in place of `repo`.
- `archer context --json` says where the bytes per token came from as `budget.ratio`,
  `default`, `measured` or `planned`, in place of the `budget.measured` true or false.
  `bytes_per_token` is shown rounded to 3 decimals, in text and JSON alike.
- `archer status` says `1 to act on in this repository`, not `1 open`, because it counts
  delivered findings and ended snoozes too; its JSON key `findings.open` is now
  `findings.to_act_on`. With none, `archer findings` and `list_findings` say `Nothing to act
  on`.
- `archer mcp` speaks MCP 2025-11-25, and bad tool arguments come back as tool errors the
  agent can read.
- `archer mcp --help` lists the agents `--agent` takes, and `archer mcp` and `archer
  resolve` refuse any other with that list. An unknown agent or analyzer is reported like
  every other unknown value, as `` `aider` is not a valid agent; expected one of claude,
  codex, cursor, gemini ``.
- `archer findings`, `archer ui` and an idle engine no longer read every finding ever
  stored, so they stay fast as findings build up.
- `archer status --count` counts the findings without reading them, so that a shell prompt
  stays quick however many there are.
- An agent's hook runs git once instead of three times while there is nothing to deliver,
  which is most of the time.
- The screens of `archer` and `archer ui` fit narrow terminals. The line of keys always shows
  `? help` and `q quit`, and as many others as fit, verdicts first, where 80 columns used to
  cut them off. The live screen's header starts with what the engine does, and its question
  is `Stop Archer and its reviews? y/N`, short enough to be read whole at 50 columns.
  `archer ui` has the page of keys that `?` opens too.
- The list on the screens of `archer` and `archer ui` is fitted to the terminal's width. The
  title comes before the location and has most of the room, where one long path used to leave
  it 20 characters at 80 columns. A long location loses its folders first and keeps the file's
  name and lines, `○` and `→` mark a report-only finding and one sent to an agent, the
  repository is named only while the list holds several, and below 60 columns a finding takes
  two lines. `archer findings` prints the columns it did, and wide characters in a path no
  longer push the title out of line.
- `archer show`, and a finding shown in full on the screens, leads with what matters: the
  severity, the title, the location and the explanation, then the code, with line numbers, 4
  lines around the finding's own and those marked, read from the reviewed commit. The state,
  the commit and the model, its digest cut short, come last. On the screens `n` and `p` show
  the next and the previous finding, and from 110 columns on the selected finding is shown
  beside the list.
- Long lists are quicker to read on the screens: the line above them counts the findings by
  severity and says which is selected and how many are out of sight, Page Up, Page Down, `g`,
  `G`, Home and End move further, `o` hides or shows report-only findings, and `/` lists only
  those with a text in their title or path.
- The screens color the severity of a finding, with your terminal's own colors: critical in
  reverse red, high red, medium yellow, low cyan. With `NO_COLOR` set they use no color.

### Fixed

- Git commands stop after 60 seconds, so a hung git cannot hold a review or a commit.
- A whole-change plan with no lookup still asks for findings when the one planned call
  was cut, because that call did not read the whole diff.
- An agent's hook checks whether the engine is listening within the same time limit as
  waking it.
- `archer init` and `archer uninstall` do not write through a folder swapped for a
  symbolic link, and replace a settings file only while it is still the file they read.
- `archer context` reads the repository's `.archer/config.toml` as a review of the same
  target does, from the commit before the change.
- `archer findings`, and an agent's `list_findings`, no longer say `Nothing to act on.` while a
  commit is still being reviewed. They say `Nothing to act on yet: 1 review is queued or
  running.` In JSON, `archer findings` has `reviews_to_come`; it is version 2.
- A failed review no longer counts as failed, nor as the last problem of `archer status`, once
  its commit was reviewed after all: by a newer version of Archer, as part of a range, or, for
  a range, commit by commit.
- Commits given back by a range whose review failed for good are now each reviewed on their
  own, as documented, instead of being joined into new ranges that each failed 8 times again.
- A review whose context took all of its time, and whose essential questions the call cache
  answered, is done with its findings. Before, it failed as if the model server had not
  answered, though it was never asked.
- An engine whose state folder is deleted while it runs now stops within seconds, once the
  review it is in has finished, says why and exits 1. Before, it ran for ever without any
  commit reaching it.
- Commits made in a linked worktree that is removed before Archer reviews them, as agents do
  with the worktrees they work in, are now reviewed from another worktree of the same
  repository. Before, their queued reviews failed, and events the engine had not yet taken
  were rejected. A queued review of uncommitted changes whose worktree is gone is cancelled,
  saying so, instead of failing. The same goes for a removed worktree whose folder was left
  behind inside another repository. `archer show`, `archer ui` and the live screen still show
  the code and the subject of commits reviewed so.
- A review of Claude's commit reads your request even when the engine is idle. Git reports
  the commit before Claude Code does, so its review used to start at once without the request
  and never check the change against it. Git's hook now recognises a commit made in a Claude
  Code command, and the first such commit of a session waits for Claude Code's report, at
  most 10 seconds. Your own commits are still reviewed at once.
- A queued commit that is rebased keeps the agent and priority it had, so your commits do
  not become Claude's when Claude rebases them.
- Commits reviewed together as one range now take the agent, session and request the agent
  reports after they were joined, so `delivery.max_rounds` counts their findings and Codex's
  `Stop` hook waits for their review.
- A finding you accept no longer drops out of every count while its bug is still in the
  code. Accepting it says that it stays under `accepted` until it is fixed, and
  `archer status` counts those beside the findings to act on, as `findings.accepted` in JSON.
- A repository that Archer never reviewed no longer reads as clean. `archer status` says
  whether the hooks are installed and how many events, such as commits, wait for the engine,
  and `archer findings` and `archer ui` say that there are no reviews yet and, where it is
  missing, to run `archer init`. In JSON, `archer status` has `hooks` and
  `queue.events_waiting`.
- A review that fails says why. The engine's line, the live screen and `archer status` show the
  reason and when the review is tried again, the live screen no longer calls it finished, and
  `archer status` counts the reviews to be tried again. In JSON, the outcome of
  `job_finished` has the `error`, and `archer status` has `queue.retrying` and
  `queue.last_problem` in place of `queue.last_failure`; both are version 2.
- A review the model server keeps failing, by timing out or answering with an error, is no
  longer tried again for ever: the 8th such failure ends it as failed, with its reason, and
  `archer review` asks for it again. Reviews still wait as long as it takes for a server
  that cannot be reached or a model that is not installed.
- The live screen of `archer` no longer says `Watching for commits.` while no review can run.
  "Now" says why reviews are paused, how many wait, and the whole command to run, such as
  `ollama pull qwen2.5-coder:14b`, wrapped to the terminal's width.
- `archer uninstall` now says when it deleted a file or folder that `archer init` created.
- Files whose names git quotes, such as `say "hi".rs`, are reviewed instead of failing the
  review.
- The code index no longer grows forever: the engine deletes the index of files no review
  has read for 30 days, when it starts and once a day.
- `archer context` sizes calls with the model's measured bytes per token even while the
  model server is down.
- Trust belongs to the repository you trusted. A repository made again at the same path, or
  a folder whose `.git` file borrows a trusted git directory, is not trusted, and `archer
  status` says why.
- git is found on `PATH` as the analyzers are, so a `git` committed to a repository never
  runs through a relative entry such as `.`.
- Archer no longer uses a folder of a repository that is itself laid out as a git
  directory. Git would run commands that folder's settings name: `archer review`, `archer
  context`, a review an agent requested or the hook at the end of its turn, started from
  inside it, followed them. Archer now refuses such a folder, and says to run it from a
  worktree outside it.
- Git runs with only the folders of your `PATH` outside the repository, as `git` itself was
  already found. A filter your git settings name without a path, such as `git-lfs`, could
  have run from an activated `.venv/bin` or `node_modules/.bin` in the worktree. One
  installed only there is no longer found, and git reads the files without it, or fails if
  the filter is set as required.
- Archer's git runs no hooks when it records your uncommitted changes, loads the
  `.gitattributes` a review follows or writes a git note. With `core.hooksPath` naming a
  folder of the repository, as husky sets it, each review ran that folder's
  `post-index-change` hook.
- With `context.github_issues` on, `gh` runs with only the folders of your `PATH` outside the
  repository, as `gh` itself was already found, and without `GH_REPO` and git's own
  variables that name a repository, such as `GIT_DIR`. It runs `git` by name, and could have
  run one committed to the repository, or asked about another repository.
- A folder on your `PATH` that is a link to one with a `:` in its name is skipped. It left the
  tools Archer runs, such as `gh`, `claude` and the analyzers, with an empty `PATH`, which a
  shell reads as the folder it runs in.
- Characters a terminal draws as nothing or as a blank, such as a zero-width space, a soft
  hyphen, a Hangul filler or Unicode's tag characters, are shown escaped, as control
  characters are, so that they cannot hide text in a file name or a finding from you. The
  zero-width joiner and non-joiner are kept only beside a character outside ASCII, as in an
  emoji, since they join nothing elsewhere, and the variation selectors U+FE00 to U+FE0F,
  which choose how an emoji is drawn, are kept. The flags of England, Scotland and Wales,
  which are written with tag characters, show as a black flag and escapes.
- git never fetches: in a partial clone, what a review cannot read is left out instead of
  downloaded.
- A repository's `.archer/config.toml` can only lower `analyzers.timeout_secs`,
  `delivery.wait_secs` and `delivery.max_findings_per_commit`, never raise them, so a clone
  cannot keep its tools running or your agent waiting longer, or push more findings at it,
  than you allow.
- A model name, from `model.name`, `ARCHER_MODEL` or `notes.embed_model`, that contains
  control characters is refused, and the engine's header prints the model name escaped.
- An out-of-range `delivery.min_confidence` is reported as an invalid value naming the key
  and where it came from, as every other range is, instead of as a parse error.
- ruff and gitleaks do not run when their configuration in the repository extends a file
  outside it. gitleaks is given the `.gitleaks.toml` Archer checked, and does not run when
  a `.gitleaks.json` beside it would be read in its place. Every spelling gitleaks accepts
  is checked, such as `[Extend] Path` or `"extend.path"`; only `[extend] path` was before.
- A cloned repository can no longer hold up every review for minutes or fill the disk:
  a changed file over 1 MiB is left out as binary instead of read line by line, unless the
  repository names a `diff` driver for it, a review reads at most 8 MiB of diff, leaving out
  the files past it, and at most 1 MiB more of changes to `.archerignore` and
  `.gitattributes`, keeping the first lines of the one it stops in, marked cut, git never
  prints the diff of lockfiles and vendored code, guessing changed functions and following
  links between notes take time in proportion to their input, a review follows at most 200
  links between notes, and the code index stores at most 25,000 rows per file, 2 million
  per review and 8 million in all, parses for at most 30 seconds per review, both trees of
  the change together, and stops retrying a file that runs out of time twice. `archer
  context` says what each limit left out, once per review, and how to free a full index.
- A commit that moves hundreds of files holds up other reviews for far less time. Git
  compared the contents of every moved file with every other, several times per review.
  Archer now lets it do so for at most 400 files, whatever `diff.renameLimit` says, showing
  the renamed and changed files past that as deleted and added, never does so to read a
  commit's message, and stops git after 30 seconds. It then reads the change once more with
  every moved file shown as deleted and added, so that comparing large files does not fail
  the review of what else the commit changes. Files past the 8 MiB of diff a review reads are
  still left out, and listed as such. Only when git runs out of time again does the review
  fail, that one alone and for good.
- Archer finds what a change touches, its tags, in one pass over the changed lines. On a
  commit moving 990 files of 14 KB, looking for every pattern in every line took about 30
  seconds, during which no other review ran. The tags are the same.
- In a partial clone, `archer context` counts the files whose code the index could not read
  because the clone lacks them, instead of leaving them out silently.
- A model call whose prompt Ollama may have cut, losing the instructions, no longer gives
  findings: it is asked again in smaller calls, and one review moves the measured bytes per
  token by at most 5%.
- A model answer stuck repeating itself now stops at a limit, 700 tokens for one finding and
  at most 2,048 for any answer, instead of running into the 5-minute timeout, and is recorded
  as cut off there.
- An analyzer that outlived its time limit can no longer cause another program on the
  machine to be killed. Archer used to stop what an analyzer left running by its process
  group even after that group had ended, when the system could already have given its number
  to an unrelated program.
- A finding titled as an instruction planted in the change dictates is kept from your agent
  even when the instruction breaks the title across lines. Archer used to send it, because
  it looked for the title in the diff as the prompt shows it, with a marker and a line
  number at the start of each line.
- A finding found again under a title Archer gave it before, which the reviewer read among
  the past findings, is no longer taken for one an instruction dictated and held back from
  your agent.
- A finding worded as an instruction in the change dictated is no longer pushed to your
  agent by a later review once the instruction is gone, and `archer show` says why. Findings
  stored before this version are not covered.
- A finding titled as an instruction planted in a file name, or in a file or note the
  whole-change pass looked up, is kept from your agent like one planted in the diff. Archer
  used to send it, because it looked for the title in neither.
- The reviewer sees the code between two changes in one file that are up to 16 lines apart.
  Git used to cut out a function between them, even when it held the check the new code
  lacked. Commits reviewed before are reviewed again when you ask for them.
- The reviewer is no longer told that a change is in the function before it. Git names the
  last definition before each region it shows, which is the wrong one when the region starts
  at the changed function or its comment, or changes its signature, so the name is shown only
  when the region and its first change are inside it. A part of a definition too large for
  one call names that definition, and is titled as a part even when it is the only one.
- Fewer correct findings are dropped as not grounded in the diff. A quote of several lines is
  found when lines of the other side of the change stand between them, with line numbers and
  markers copied along, and at the wrong line numbers when its code, not split within a word,
  is at only one place in the file's diff. Code the change only indents counts as one place.
- A small change in a class, `impl` or function too large for one call takes only the calls
  that show a changed line. Archer used to review every part of the definition, so a one-line
  edit in a 400-method class took 4 calls instead of 1.
- On the screens of `archer` and `archer ui`, a key can no longer mark the wrong finding.
  When an agent resolved the selected finding, the selection moved to its neighbour, and an
  `f` pressed at that moment marked the neighbour fixed, which is final. The status line now
  says `#8 was resolved elsewhere. Now on #9.`, and the next such key does nothing until you
  move or press it again.
- tsc checks a project whose `tsconfig.json` has both files of its own and `references`.
  Archer used to check only the projects it references, so an error in its own files was
  never seen.
- tsc's errors are read on every run. When a project had not changed since the last run, tsc
  repeats its errors with another exit status, and Archer said tsc had failed.
- `archer notify` and `archer hook` exit 0 and print nothing when an argument is not UTF-8.
  They used to print an error and exit 2, the status that wakes an agent, and a commit
  reported so was lost.
- Reviews read the messages you send Claude while it is working. Archer used to read only
  those sent between its turns, so it missed what you corrected or added on the way.
- A finding whose quote is almost the code near the lines it names, with other quote
  characters, spacing or one changed word, is kept, and quotes the real code. Archer used to
  drop it as not grounded in the diff. A quote with another operator or number is still
  dropped.
- A merge commit is reviewed only for what the merge changed itself, such as how a conflict
  was resolved. Archer used to review everything the merge brought in from the other branch,
  and the branch's own earlier changes again, which spent the review's time on code already
  reviewed and pushed findings about it to the agent that merged. A merge that only
  combines its parents' changes is recorded as having nothing to review. A merge that throws
  away one branch's change, in a conflict or not, gets no finding for it, and a merge of
  more than 16 parents is not reviewed, which its line says.
