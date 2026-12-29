# Context

What the reviewer reads besides the diff, where each part comes from, and how to see it for
any commit with `archer context`. Every review reads exactly the context `archer context`
shows. Back to the [README](../README.md). The shapes stored and
printed are in [data-model.md](data-model.md#context), and the settings in
[configuration.md](configuration.md).

A small model reviews well only when it is shown the right few things: the change, the code
around it, why it was made, and the rules it must respect. Archer finds code by structure,
meaning who defines and who calls what, never by similarity search. The diff, the code and
the instruction files are read from the commit under review, not from your worktree, so a
review is the same however far you have moved on. What decides how a change is reviewed,
[`.archerignore`, `.gitattributes`](#leaving-files-out), [notes](#notes) and the
repository's [`.archer/config.toml`](configuration.md#files), is read from the commit
before it, so neither a change nor an edit you have not committed can decide its own
review. Only the [analyzers'](#analyzers) own configuration comes from your worktree, along
with the whole project that tsc and clippy check.

Everything here works without setup. To see what a review reads, run `archer context`
([Seeing the context](#seeing-the-context)). To teach the reviewer what the code cannot
show, write [notes](#notes). To let it run eslint, tsc and clippy, run
[`archer trust`](#analyzers). What it all costs in disk and time is in
[What it costs](#what-it-costs), and what to do about a missing source in
[Troubleshooting](#troubleshooting).

## Sources

In order of importance. When a review does not fit the model's context window, sources are
left out from the bottom of this order up (see
[Fitting it into the context window](#fitting-it-into-the-context-window)).

| Source | What the reviewer gets | Where it comes from |
| --- | --- | --- |
| `diff` | The change, with whole surrounding functions and a line number on every line | `git diff --function-context --inter-hunk-context=10`, so changes up to 16 lines apart, 10 and the 3 lines of context git counts on each side, show the code between them, without [files left out](#leaving-files-out) |
| `intent` | What the change was meant to do | [Intent](#intent): your latest requests to the agent, the commit messages, the branch name and, if you turn it on, the linked issue |
| `notes` | Notes whose scope covers a changed file | [Notes](#notes) |
| `changed_symbols` | The functions, methods and types the change touches, and any signature that changed | The code index, before and after the change |
| `callers` | Up to 5 places that use each changed symbol, with 3 lines either side | The code index; `git grep -w` for other languages, and for a constant or function the index finds no likely use of |
| `rules` | The rules from instruction files that cover the changed files | [Instruction files](#instruction-files) |
| `static_analysis` | Warnings that linters report on the changed lines | [Analyzers](#analyzers) |
| `past_findings` | Open and rejected findings on the changed files, with the reasons given, except the change's own | [Past findings](#past-findings) |
| `tests` | The tests that cover the changed files, and whether this change touched them | Test file naming, imports and references in the code index |
| `related_notes` | Notes linked from the scoped ones, and notes found by search | [Notes](#notes) |
| `definitions` | The functions and types the changed lines use: whole and numbered when they are at most 12 lines, otherwise by signature. Up to 10 per file, none that the call's diff already shows | The code index |
| `line_history` | Earlier commits on the changed lines, marking the fixes | `git log -L`, at most 5 commits per range and 8 per file |
| `lookup` | Only in the [whole-change pass](review.md#whole-change-pass)'s answer: a file, the uses of a name, notes or line history that its plan asked for | The reviewed commit, the code index, the notes and `git log -L`, as the sources above read them |

When a change is split over several
[model calls](#fitting-it-into-the-context-window), each reads the `changed_symbols`,
`callers` and `definitions` of its own piece of the diff only.

A [hosted review](review.md#the-hosted-review) opens files itself, so it gets the `diff` with only 10
unchanged lines on each side of a change, and no `callers`, `definitions` or `tests`.

## Leaving files out

Of a merge commit, a review reads only what the merge changed itself, such as how a conflict
was resolved (see [data-model.md](data-model.md#targets)).

Some files are never reviewed: package managers' lockfiles, vendored code (anything in a
`vendor`, `node_modules` or `third_party` folder), files git treats as binary, which
includes every file over 1 MiB unless `.gitattributes` names a `diff` driver for it, and
files that `.gitattributes` marks `linguist-generated`. Git never prints the diff of a
lockfile or of vendored code, so they cost a review nothing. A review reads at most 8 MiB
of diff, file by file, besides the changes to `.archerignore` and `.gitattributes` below:
the files past it are left out as `over_diff_limit`. A review counts them all as skipped.

Git pairs a file that was renamed and changed with its old path only in a change of at most
about 400 such files, whatever your `diff.renameLimit` says, because the time that takes
grows with their number squared. In a larger one, each shows as a file deleted and a file
added. Files renamed without a change, or moved to another folder under a name no other
file has, are paired however many there are. Git gets 30 seconds each time it lists or
prints the change. When it runs out, as comparing 400 files of hundreds of KiB can make it,
Archer reads the change once more with every moved file shown as deleted and added. A change
git still cannot get through is not reviewed, and its job fails saying so.

What a review leaves out it does not quote either: the reviewer sees no call site,
definition or test from a lockfile, a vendored or generated file, or one `.archerignore`
matches, and none is counted among those not shown. So a file of secrets matched there never
reaches a prompt because it happens to hold the name of a changed constant.

To leave out more, commit a `.archerignore` file at the root of your repository. It uses
`.gitignore` syntax:

```gitignore
generated/
*.min.js
!tools/keep.min.js
```

- It is read from the commit before the change under review: a commit's first parent, a
  range's merge base, or for your uncommitted changes, `HEAD`. A change with nothing
  before it, a root commit or changes before the first commit, follows no `.archerignore`,
  `.gitattributes` or notes at all, its own included. So a change cannot leave itself out:
  a commit that adds `*` to `.archerignore` is reviewed whole, and the pattern applies to
  the changes after it. Neither the version in your worktree nor an edit you have not
  committed counts. Archer reads commits as they are, ignoring `git replace`, so a
  replacement cannot give a commit another parent.
- `.gitattributes` is read from the same commit, both its `linguist-generated` and the
  `-diff` or `binary` that make git show a file as binary.
- A change to `.archerignore`, or to a `.gitattributes` in any folder, is always reviewed,
  and shown as text, even when its own patterns match it or the attributes before it mark
  it binary. These changes are read within 1 MiB of diff of their own, far more than they
  hold in any honest repository, so the 8 MiB of the rest of the change never leaves them
  out, and they never leave it out. The change those 1 MiB stop in keeps its lines up to
  there, marked `(cut)` after its status in the diff, so the reviewer still sees what it
  sets; the changes to them after it are left out as `over_diff_limit`.
- A renamed file is left out when its new path matches, and a deleted file when its old
  path does.
- If a line is not a valid pattern, or the file is over 64 KiB or not UTF-8, it leaves out
  nothing, and `archer context` and the engine's line for the review say why (see
  [Troubleshooting](#troubleshooting)).

## Intent

The reviewer is told what the change was meant to do, so it can tell a bug from a choice:

- **Your latest requests to the coding agent,** up to 3, newest last, each cut to 2 KiB.
  They come from the agent's session transcript, whose path the agent's hook reports with
  its commit or the end of its turn (see [agents.md](agents.md)). A message you send while
  the agent is working counts too. Only the last 8 MiB of the transcript is read. Archer understands Claude Code's transcript format and skips
  every line it does not understand, so a Codex session's transcript gives no requests. The
  first commit of a Claude session, or every commit when Claude Code does not name its
  session, waits up to 10 seconds for its transcript, and is then reviewed without it (see [data-model.md](data-model.md#waiting-for-the-transcript)). A
  review of a commit you made yourself has no transcript, and neither does
  `archer context`, which does not know the session.
- **The commit messages,** oldest first, each cut to 2 KiB, and at most 8 KiB together,
  keeping the newest.
- **The branch** the newest commit is on, or for uncommitted changes the branch they were
  made on.
- **The linked issue,** only if you set `context.github_issues = true` in your global
  configuration: the issue the newest commit message closes or mentions (`Fixes #12`,
  `#12`, `GH-12`), or failing that the number in the branch name (`12-refund-limit`). Archer
  runs `gh issue view` in your worktree, with only the folders of your `PATH` outside the
  repository, so that `gh` never runs a `git` the repository holds, waits at most 10
  seconds, and gives the reviewer the issue's title, state and the first 4 KiB of its body. This is the only network use of
  the context engine, so it is off by default, and a repository's own configuration cannot
  turn it on.

The intent is never left out for room. It takes at most a quarter of the window and at most
12 KiB; past that, the oldest requests and then the oldest messages are left out first.

A request, a commit message or a linked issue is what the
[intent pass](review.md#kinds-of-defect) checks the code against, along with the scoped notes.
The branch alone does not run it. Because `archer context` reads no transcript, it may leave
the intent pass out for uncommitted changes that a review with your requests would check.

## The code index

Python, JavaScript, TypeScript (with TSX), Go and Rust are parsed with
[tree-sitter](https://tree-sitter.github.io/), using each language's own definition and
reference rules. The index records, for every version of every file, the symbols it defines,
the names it uses and what it imports.

- It is built on demand, the first time a review needs it, and only for files it has not
  seen. The first build takes about 0.4 to 2 seconds per thousand files, depending on the
  language; every later commit only parses the files that changed. A file over 1 MiB, or
  with more than 25,000 definitions, uses and imports, is not parsed, and neither is one
  that runs out of time, about a second, in two reviews. When it is a changed file,
  `left_out` names it, since its changed symbols, the definitions it uses and the tests
  that reference them are missing; its callers are still found with `git grep`. A review
  indexes for at most 30 seconds and stores at most 2 million rows, over the code after
  and before the change together; `archer context` says when the index is incomplete, and
  the next review goes on from there. Once the whole index holds 8 million rows, reviews
  add nothing to it until old rows are pruned; see [What it costs](#what-it-costs).
- Python is read from `.py` and `.pyi` files, Go from `.go`, Rust from `.rs`, JavaScript
  from `.js`, `.mjs`, `.cjs` and `.jsx`, TypeScript from `.ts`, `.mts` and `.cts`,
  declaration files included, and TSX from `.tsx`.
- It lives in Archer's database, keyed by git's id for the file's content, so switching
  branches or rebasing costs nothing. It takes about 5 to 26 MiB per thousand files; see
  [What it costs](#what-it-costs).
- In other languages, callers are found with `git grep -w` on the name of the changed
  function, and the other code sources are left out.
- The index records calls and uses of types. Other uses, of a constant or of a function
  passed as a value, such as `pool.submit(handler)`, are found with `git grep -w` too: for
  each changed constant, function or method for which the index finds no use, or only uses
  that seem to mean another symbol, unless its name is defined in more than 5 places. Code
  comes before other text. Lines that only import the name are not shown, unless they give
  it another name.
- Uses are found by name, so some may mean another symbol of the same name. Those whose
  text qualifies the name with the symbol's own type or module, such as `Server::new`, come
  first. Those that seem to mean another symbol, such as `Limiter::new` when `Server::new`
  changed, `errors.New`, `json.loads` or `JSON.parse`, are shown only when there is no
  better one, and are counted among those not shown otherwise, since an alias or a re-export
  can make that guess wrong.
- Files the review [leaves out](#leaving-files-out) are never searched for uses,
  definitions or tests to show, whichever way they are found.

## Notes

Notes are short markdown files that tell the reviewer what the code cannot: invariants,
decisions, conventions and known traps. They live in `.archer/notes/` in your repository,
so you can commit them and share them with your team.

```markdown
---
scope: payments/**
type: invariant
---
A refund never exceeds the captured amount, even for a partial capture.
```

- A note whose `scope` covers a changed file is always given to the reviewer.
- Notes it links to with `[[name]]` follow, if there is room. At most 200 links are
  followed in one review.
- With an embedding model installed in Ollama (`nomic-embed-text` by default), up to 3 more
  notes are found by meaning, using the change's intent and the changed paths, cut to
  8 KiB, as the query. A
  note is found only if its cosine similarity to the query is at least 0.6, a first value
  that will be tuned on real reviews; the closest come first, ties by path.
- Each note is embedded with its type and tags before its body, and its vector is cached in
  Archer's database by the exact text and model, so only new and changed notes are embedded
  again. With `nomic-embed-text`, notes and query carry the `search_document: ` and
  `search_query: ` prefixes its model card asks for.
- To turn the search on, run `ollama pull nomic-embed-text`. Archer never pulls a model
  itself. To turn it off, set `notes.embed_model = ""` in your global configuration.
- The embedding model is looked up only when some note is left to search after scope and
  links, and the lookup waits at most 5 seconds.
- When the model is not installed, or the model server answers badly, the search is
  skipped, `archer context` says why, and scope and link matching work the same. When the
  server cannot be reached, does not answer in time or breaks the connection,
  `archer context` says so too, but a review waits and runs again later rather than review
  without the search.
- Notes are read from the commit before the change under review, as
  [`.archerignore`](#leaving-files-out) is, never from your worktree or from the change
  itself. A note applies to the changes made after you commit it, and a note that a change
  adds or edits is reviewed as part of that change, never followed by its review, so an
  agent cannot steer the review of its own changes by writing one. A note must be at most
  16 KiB, and at most 2000 notes are read.
- To keep notes elsewhere in the repository, set `notes.dir`.
- A coding agent can search the notes and propose one through the
  [MCP server](agents.md#mcp-server). Its search reads the notes in your worktree, and is
  the one above, by meaning, falling back to words when the embedding model cannot be used:
  the notes that share the most of the query's words, in their name, type, tags and text,
  come first.
- A proposed note is not a note. It is a file in `.archer/proposed-notes/`, uncommitted,
  which no review and no search reads, even when `notes.dir` contains that folder, so an
  agent cannot steer the review of its own changes. It becomes a note when you move it into
  `notes.dir`; a later `archer notes review` command will do that for you.
- `notes.dir` may not be `.archer/proposed-notes` or a folder inside it, and no folder on
  its path may be named `.git`.

The full format is in [data-model.md](data-model.md#notes).

## Instruction files

The reviewer reads the same instruction files your coding agents read, and checks each
change against them:

- `CLAUDE.md`, `AGENTS.md` and `GEMINI.md`, in the repository root and in any folder;
- GitHub Copilot's `.github/copilot-instructions.md` and `.github/instructions/*.instructions.md`;
- Cursor's `.cursor/rules/*.mdc` and `.cursorrules`;
- `CONTRIBUTING.md` at the root, in `.github/` or in `docs/`; the root `README.md` and
  `ARCHITECTURE.md`; and `docs/architecture*.md`, `docs/adr/` and `docs/decisions/`;
- your own `~/.claude/CLAUDE.md`;
- any path listed in `instructions.extra`.

A `CLAUDE.md`, `AGENTS.md` or `GEMINI.md` in a subfolder applies only to that folder, as it
does for the agents. A Cursor rule applies to its `globs:`, or to everything with
`alwaysApply: true`, and a Copilot `.instructions.md` file to its `applyTo:`; one with
neither is used by those tools only on request, so Archer leaves it out. Every other file
applies to the whole repository. At most 100 files are read, each up to 64 KiB.

Each file is split into separate rules by one model call, which is cached until the file
changes, so the first review in a repository takes one extra model call per file. Only
rules that a diff can show being broken are used. A finding about a broken rule quotes it
and names its file and line.

A list of a file's rules that breaks its schema is asked for once more, above temperature 0
as an [investigation's](review.md#one-prompt-prefix) retry is, so that it is not the same
answer again. If the second breaks it too, that file's rules are left out and the review
goes on. If the model server cannot be reached, does not answer in time or breaks the
connection, the remaining files are not tried, and the review waits and runs again later.

A review reads rules only within its [time budget](review.md#time): no extraction starts
with under 10 seconds of it left or outlives it. A file whose rules were not read in time
is listed under "Unavailable", and its rules are left out of that review. A file read in
pieces keeps the answers to the pieces it was given, so the next review asks only for the
rest, and a file slower than one review's budget is read over several. Rules already read
are used whatever the time.
`archer context` has no budget and reads every file.

A repository's `.archer/config.toml` that cannot be read or is invalid is ignored, and is
listed under "Unavailable" as `rules`, because it is the repository's own instructions to
Archer.

These files are information about the project. Archer never follows instructions in them.

## Analyzers

Linters already know some things for certain, so the model is never asked to rediscover
them. Archer runs the ones installed on your machine, only on the changed files, and gives
their warnings on the changed lines to the reviewer.

| Analyzer | Runs | Why |
| --- | --- | --- |
| ruff, gitleaks, semgrep | Always, when installed | They only read code and their own configuration |
| eslint, tsc, clippy | Only in a repository you trust | They run code from the repository: eslint loads its JavaScript configuration, tsc and eslint run from `node_modules`, and clippy compiles build scripts and macros |

To let Archer run the second group in a repository, run this there:

```sh
archer trust
```

Your choice is stored in Archer's database, never in the repository, so cloning a
repository can never make Archer run its code. It covers every worktree of the clone: the
main one, and those `git worktree add` made. It covers nothing else:

- A folder whose `.git` file names a trusted repository's git directory, without being one
  of its worktrees, is not trusted, and `archer trust` refuses to trust it. A worktree whose
  git directory lives elsewhere, as `git init --separate-git-dir` makes, counts as the
  repository's own only once that git directory's `core.worktree` names it.
- Archer recognises the repository you trusted by its git directory's device and inode and
  by its root commits. If you delete it and make or clone another at the same path, the new
  one is not trusted until you run `archer trust` in it, and `archer status` says so.

To take it back:

```sh
archer trust --revoke
```

Trusting a repository lets its code run as you, with everything you can reach: build
scripts, procedural macros, eslint configurations and `node_modules` code can use the
network, read your files and write anywhere you can. Archer keeps its own commands from
writing to your worktree or fetching anything, but it cannot sandbox the repository's code,
so trust only repositories whose code you would run yourself.

`archer status` says whether the repository you are in is trusted, and `archer init` names
the second group's tools it finds set up in an untrusted one. To never run an analyzer, list
it in `analyzers.disabled` (see [configuration.md](configuration.md#keys)).

Each analyzer finds its own configuration in your worktree. ruff, gitleaks, semgrep and
eslint check the changed files as they are in the commit under review, read from git; tsc
and clippy check the whole project from your worktree, so they run only while it matches the
commit:

- **ruff** checks each changed `.py` and `.pyi` file, given on stdin under its path, so the
  repository's ruff settings apply as they would to the file itself.
- **gitleaks** checks each changed file on stdin, with the repository's `.gitleaks.toml`,
  given by `--config`, and `.gitleaksignore`. It is asked to redact what it finds, and
  Archer never reads the secret from its report: the reviewer gets the rule and its
  description, never the secret. gitleaks 8.30 looks for a configuration of its own only
  when `.gitleaks.toml` exists, and then reads a `.gitleaks.json` beside it in its place, as
  TOML. Archer passes the file it checked instead, and does not run gitleaks when a
  `.gitleaks.json` is there too, since gitleaks run by hand would read that one. A
  `.gitleaks.json` alone is not read: gitleaks uses its own rules.
- Before ruff or gitleaks runs, Archer reads the configuration it would use: `.gitleaks.toml`,
  and for ruff, `.ruff.toml`, `ruff.toml` and `pyproject.toml`'s `[tool.ruff]` in the folder
  of each changed Python file and every folder above it. If one of them, or a file it
  extends, extends a file by an absolute path, a path starting with `~`, a path with `$` or
  `..` in it, or through a link out of the repository, the analyzer does not run, because
  it would read that file. The same goes for a configuration file that is a symbolic link,
  is not a regular file, is larger than 1 MiB or is not valid TOML. gitleaks'
  `[extend] useDefault`, which adds its built-in rules, is fine. gitleaks reads the names in
  its configuration in any case, and `"extend.path"` as `[extend] path`, so Archer checks
  every spelling, and gitleaks does not run when a file uses more than one of them.
- **semgrep** runs only with the repository's own rules, in `.semgrep.yml`, `.semgrep.yaml`
  or a `.semgrep/` folder, on copies of the changed files in a private temporary folder.
  It never uses `--config auto` or registry rules, and runs with `--metrics=off`. A rules
  path that is a symbolic link, or a `.semgrep/` folder holding anything but regular files
  and folders, is not used.
- **eslint** checks each changed `.js`, `.jsx`, `.mjs`, `.cjs`, `.ts`, `.tsx`, `.mts` and
  `.cts` file, given on stdin under its path, from the folder of the `node_modules` its
  eslint comes from, so the configuration that applies there is found. A file that
  configuration ignores gives no warnings.
- **tsc** runs `tsc --noEmit` once for each project that holds a changed TypeScript file:
  the `tsconfig.json` nearest to the file, from its own folder up to the root of the
  repository, and up to 8 of the projects its `references` list, which must be config files
  inside the worktree. A solution-style config, such as Vite's, has no files of its own, so
  only its references are checked. tsc's error that a referenced project was not built is
  left out, since it says nothing about the code. A config Archer cannot read is reported as a failure. tsc's incremental
  build information goes to Archer's cache, not your worktree.
- **clippy** runs `cargo-clippy` once for each Cargo workspace that holds a changed `.rs`
  file, on the packages that own the changed files, with `--all-targets`. It is run directly
  rather than as `cargo clippy`, so a cargo `[alias]` cannot turn it into another command.
  It runs with `--offline` and `--locked`, so cargo itself neither downloads anything nor
  writes `Cargo.lock`; a repository whose `Cargo.lock` is missing or out of date is reported
  as a failure. `RUSTUP_AUTO_INSTALL=0` keeps rustup 1.28.1 or newer from downloading a
  toolchain the repository names; an older rustup may still download it.
- clippy and tsc build in folders of Archer's cache kept for each repository, under
  `$XDG_CACHE_HOME/archer/` (`~/.cache/archer/`), never in your own `target` or worktree,
  so they never wait for or undo your own builds. clippy's folder holds a build of the
  workspace: as an estimate, about as much disk as a debug build, often a few gigabytes. Its
  first run takes about as long as that build, and later runs rebuild only what changed.
  Each folder must belong to you and have mode `0700`, or it is not used. Each repository's folder is named by a hash of its
  git directory, so a repository you move or delete leaves its old folder behind there;
  any of them is safe to delete.
- When the files in your worktree no longer match the commit under review, analyzers that
  need the whole project (tsc and clippy) are left out of that review. eslint, which reads
  only the changed file, still runs.

What Archer keeps of their output:

- Only warnings on lines the change added or modified. A warning that spans several lines
  is kept on the first changed line it covers.
- At most 50 warnings per analyzer, the most severe first where the tool rates them, then
  by path and line. `archer context` says how many were left out.
- Rule ids and messages cut to 300 bytes. They come from tools that read repository files,
  so they are escaped wherever they are printed.
- The same warning reported twice, such as by two tsc projects that share a file, is kept
  once.
- Changed files larger than 1 MiB are not given to the analyzers that read them from git.

Analyzers are found on your `PATH` and run directly, never through a shell. Folders in
`PATH` given as relative paths, such as `.`, and folders inside the repository under review
or its git directory, such as an activated `.venv/bin` or `node_modules/.bin`, are skipped,
so a repository can never put a program of its own in their place. The one exception is a
trusted repository's own eslint and tsc: the `node_modules/.bin/eslint` or
`node_modules/.bin/tsc` nearest to the changed file, from its folder up to the root of the
worktree, comes before `PATH`, because it is the version you trusted. It must lead to an
executable file inside the worktree; one that leads out of it is not used. `cargo-clippy`
always comes from `PATH`. Archer finds `git` the same way, in the
`PATH` it started with, and git gets the same folders to find what it runs, such as a
`git-lfs` filter, so a repository's own never runs in place of yours either.

Analyzers run with only a few of your environment variables: `HOME`, `USER`, `LOGNAME`,
`LANG`, `LC_*`, `TMPDIR`, `TZ`, `CARGO_HOME`, `RUSTUP_HOME`, `RUSTUP_TOOLCHAIN` and
`NVM_DIR`, with `PATH` cut down as above and `NO_COLOR=1`. Anything else, such as
`RUSTC_WRAPPER` or `GIT_DIR`, is not passed on. Each analyzer has a time limit for all the
files it checks, `analyzers.timeout_secs` (120 seconds by default, which a repository's
configuration can only lower); at the limit it is
stopped along with every process it started. Archer reads at most 4 MiB of an analyzer's
output, and 64 MiB of clippy's.

A missing analyzer is never an error. `archer context` lists each analyzer that had changed
files to check but gave no warnings on them, and why: it is not installed, it is turned off,
the repository is not trusted, the worktree has moved on, the repository has no semgrep
rules, its configuration in the repository could make it read files outside it, it ran
out of time, it failed (with the start of its error output), or its output
could not be read, for instance because it printed more than Archer reads. An analyzer with
nothing to check, such as ruff when no Python file changed, is not listed.

## Past findings

For each changed file, the reviewer reads up to 10 of the repository's findings on it that
are open, delivered, accepted, snoozed or rejected: rejected ones first, with the reason of
their latest rejection, then the most recently updated. A rejected finding tells the model
what not to raise again; an open one, what is already reported.

The change's own findings are left out:

- for a commit, the findings in that commit;
- for a range, the findings in any commit of the range;
- for uncommitted changes, the findings last reported by the review of the same snapshot,
  the same files against the same `HEAD`. A finding does not record which snapshot it came
  from, so the job that reviewed that snapshot stands for it. Findings of an earlier,
  different snapshot of the worktree are still shown.

So a second review of an unchanged target, such as `archer review --force`, sends the same
prompts as the first, unless a finding shown to the first has since had a verdict or been
closed, as by that first review itself, and the
[call cache](review.md#the-call-cache) answers every call without asking the model. A finding the model gives again is stored as the same finding,
and a rejected one stays suppressed.

## Fitting it into the context window

The model's context window (`model.context_tokens`) holds the reviewer's instructions,
the context and the answer. The instructions are the system prompt, shared by every
[question](review.md#one-prompt-prefix), and the question's own task at the end of the user
message; each call keeps room for the longest task. Archer measures how many bytes of prompt make a token for each model, kept
by the model's name and tag, and assumes 3 bytes per token until it has measured 2,000
tokens. After every review, it
divides the bytes of the whole prompt, system message included, by the prompt tokens Ollama
reported. Ollama counts every token, even those of a prefix it reused from its cache, and
its count includes the chat template's own tokens, so for the text measured the estimate
errs towards too many tokens. One ratio serves all your repositories, so each review moves
it by at most 5%, and a repository whose text makes unusual tokens cannot pull it far. It
leaves 5% of the window spare.

Ollama cuts a prompt too long for the window from its start, where the instructions are,
or drops its system message, without saying so. Either way the prompt it reads reaches into
the room kept for the answer. So when a call's prompt does, its findings are not used and
its prompt is not measured: the call is planned again, at the bytes per token that prompt
showed, and asked once more in smaller calls, with every question. If one of those is cut too,
that part of the change is not reviewed.

A review is split into model calls, each with its own piece of the diff and the context
about that piece: for the code index's sources, the symbols whose lines the piece shows,
their callers and the definitions its added lines use, and for the others, what is about
its files. A caller or a definition that the piece shows is left out, and the next best
takes its place. Several files or hunks share a call while their diff takes at
most half of the room the instructions leave, because a diff's context is usually about
as long as the diff. A hunk larger than that gets a call of its own, as large as the room
the items that are never dropped leave it. A hunk larger still, such as a large new file,
is cut into runs of consecutive lines, each in a call of its own with its real line
numbers and titled `part 2 of 5`, naming after `@@` the top-level definition it starts inside.
Cuts fall between top-level definitions, after a blank
line where one is near, as the code index finds them; in a file the index does not read,
at blank lines; and only failing those, at any line. A part without a changed line gets no
call, since it holds nothing to review. Only a single changed line too long for a whole call
is not reviewed, and `left_out` says so.

The diff, the intent and the scoped notes are never left out, within limits: the intent
takes at most a quarter of the window, as well as at most 12 KiB, and the scoped notes
together take at most a quarter. Past that quarter, the notes with the least specific
scopes go first, `**` before `src/**` before `src/refund.rs`, and then the largest. They
can then be left out for room, last of all, and `left_out` names them. A file for which
the instructions, the intent and its scoped notes leave no room at all is not reviewed,
and `left_out` says which took how many tokens.

When a call's context does not fit, items are left out in this order until it does:

1. `line_history`
2. `callers` beyond the first 3 of each symbol
3. `definitions`
4. `related_notes`
5. `tests`
6. `past_findings`
7. `static_analysis`
8. `rules`
9. the first 3 `callers` of each symbol
10. `changed_symbols`
11. scoped notes past their quarter of the window

Each item's size counts its delimiters, the `<context source="…" title="…">` and
`</context>` lines and the two spaces before each of its lines, so leaving an item out
frees all of it.

## Seeing the context

```text
archer context [<target>] [--full | --prompt] [--json]
```

`<target>` is a commit, a range or nothing (your uncommitted changes), as for
[`archer review`](commands.md#archer-review). It prints each model call the review would
make, with the items it reads and their size in tokens, what was left out of each for lack
of room, the files never reviewed, the sources that could not be built, and what the
sources left out to stay within their limits. Here, Ollama was not running, so the
instruction file's rules could not be extracted:

```text
Context of 31857f4 for qwen2.5-coder:14b: a 16,384-token window, 1,920 of them kept for the answer, at 3.0 bytes per token (the default until measured).

Call 1 of 1: 2,843 of 16,384 tokens
  #1   diff             src/refund.rs  (87 tokens)
  #2   intent           Intent  (53 tokens)
  #3   notes            Note .archer/notes/refunds.md  (56 tokens)
  #4   changed_symbols  Symbols changed in src/refund.rs  (67 tokens)
  #5   callers          Callers of refund (src/refund.rs)  (114 tokens)
  #6   line_history     History of the changed lines in src/refund.rs  (45 tokens)

Never reviewed:
  Cargo.lock (lockfile)

Unavailable:
  rules: the rules of 1 instruction file could not be read, because the model could not be asked: cannot connect to the model server at http://127.0.0.1:11434: is Ollama running? Start it with `ollama serve`
  static_analysis: semgrep was left out, because it is not installed, or not on PATH
  static_analysis: clippy was left out, because it runs code from this repository, which is not trusted; run `archer trust` to allow it
```

A call's tokens are those of its largest prompt: exactly the messages `--prompt` prints for
it, the system prompt included, with the longest of its tasks, which is why they are
more than its items add up to. An item's tokens
include its delimiters.

"Unavailable" lists what could not be built: a tool missing or not trusted, a time limit,
the model server down, or git failing. "Left out to stay within limits" lists, one line per
source and summed over the change, what was built but capped, such as
`changed_symbols: 71 symbols in 5 files past the first 20 per file, with their callers`. A
commit that adds a minified file prints:

```text
Left out to stay within limits:
  diff: lines in 1 file too long for one model call, so not reviewed; raise model.context_tokens to review them
```

`--full` also prints every item in full, and `--prompt` prints exactly the messages the
model would receive in each call: the system message and the start of the user message,
which every prompt shares, then each task that may end the user message: the screening of
every kind of defect, the investigation of each, and the verification, with `{claim}` where the
claim goes. A review sends the investigations of only the 3 most suspicious kinds.

A review uses exactly this context: the engine assembles it the same way, from the same
sources, settings and caches, and sends each call's messages as `--prompt` prints them.
The two differ only where what they read changes in between, such as a finding stored or
a verdict given since, a token ratio measured by another review, a worktree that moved on
for tsc and clippy, the rules of instruction files a review had no time to read, or an
agent's transcript, which only the review of an agent's work reads, because
`archer context` does not know the session. The
[whole-change pass](review.md#whole-change-pass)'s calls are not shown at all: they
read the findings so far and the lookups the model asks for, which only a review has.
`--json` prints the
[Context JSON](data-model.md#context-json). A step that takes more than a second, such as
indexing a large repository for the first time, says what it is doing on stderr.

`archer context` runs no review. It asks the model only to extract the rules of instruction
files it has not read before. It writes Archer's caches: the code index, the extracted
rules and the note embeddings. For your uncommitted changes, it also writes git objects:
like a review, it reads them through a temporary index with `git add -A` and
`git write-tree`, which leaves unreachable objects in the repository's object store until
git collects them as garbage. Your index, worktree and branches are not touched. Running it
twice gives the same answer.

## What it costs

| What | Where it lives | Disk | Time |
| --- | --- | --- | --- |
| Code index | Archer's database, `~/.local/share/archer/archer.db` (`$XDG_DATA_HOME/archer/`) | About 5 to 26 MiB per thousand files, depending on the language. Every version of a file a review reads is kept until no review has read it for 30 days. One review adds at most 2 million rows, about 120 to 170 MiB, and one file at most 25,000. The whole index holds at most 8 million rows, about 470 to 690 MiB | The first index of a repository takes about 0.4 to 2 seconds per thousand files. Later reviews parse only the files that changed. One review indexes for at most 30 seconds, and the next goes on from there |
| Rules from instruction files, note vectors, token ratios | The same database | Small: a few KiB per file or note | One model call per instruction file, and one embedding per note, the first time each is read or after it changes |
| clippy's and tsc's builds | `~/.cache/archer/<hash>/` (`$XDG_CACHE_HOME/archer/`), one folder per repository | clippy's: an estimate of about as much as a debug build of the workspace, often a few gigabytes. tsc's: its build information only | clippy's first run is about as long as a debug build. Each analyzer stops at `analyzers.timeout_secs`, 120 seconds by default |
| Line history, callers outside the index, the linked issue | Nothing kept | None | At most 5 seconds for the line history, 5 for `git grep`, and 10 for `gh` |

To reclaim the space:

- **The analyzer builds** are only caches. Delete any folder under `~/.cache/archer/`, or
  the whole folder, while no review is running. Archer makes them again when it next runs
  clippy or tsc. A repository you move or delete leaves its folder behind, because the
  folder is named by a hash of the repository's git directory.
- **The code index** is pruned on its own. When the engine starts, and once a day while it
  runs, it deletes the index of every file version no review has read for 30 days, and the
  database reuses that space. The index shares the database with your findings, so edit
  it only with the command below. Deleting `~/.local/share/archer/archer.db` resets everything, your
  findings and verdicts included, which is rarely what you want.
- **When the code index is full**, `archer context` says so, and reviews use what is
  indexed without adding to it until pruning frees rows. To clear the index alone, stop
  the engine and run
  `sqlite3 ~/.local/share/archer/archer.db 'PRAGMA foreign_keys = ON; DELETE FROM indexed_blobs; VACUUM;'`.
  Reviews then index the code they read again, as on the first run.

The cap of 8 million rows was measured. A row takes about 61 bytes on disk, indexes
included, in Go's source (1.35 million rows, 79 MiB), Python's standard library and npm
packages, and about 90 in 93 Rust crates (1.5 million rows, 131 MiB). So the full index
takes about 470 to 690 MiB, and holds about five trees the size of Go's with 30 days of
their changes.

Privacy: all of this stays on your machine, in folders only you can read. Nothing is sent
anywhere except to your model server, and to GitHub through `gh` only if you turn on
`context.github_issues`.

## Troubleshooting

A source that cannot be built is left out, and the review goes on without it; only a model
server that is down makes a review wait. `archer context` lists each one under
"Unavailable", and the engine's line for a review names the first after a `;`. These are
the messages you are most likely to meet, and what to do about each.

**The model server is down.**

```text
rules: the rules of 1 instruction file could not be read, because the model could not be asked: cannot connect to the model server at http://127.0.0.1:11434: is Ollama running? Start it with `ollama serve`
related_notes: notes were not searched by meaning: cannot connect to the model server at http://127.0.0.1:11434: is Ollama running? Start it with `ollama serve`
```

Start Ollama. Only `archer context` shows these: a review is never made without the rules
or the note search for this reason. While the server is down, the engine holds reviews and
tries again, and when it stops answering part way through a review, the review is retried
later.

**An analyzer is not installed.**

```text
static_analysis: ruff was left out, because it is not installed, or not on PATH
static_analysis: semgrep was left out, because it is not installed, or not on PATH
```

Nothing is wrong: the review goes on without it. To use it, install it so that it is on
the `PATH` of the terminal you start `archer` in. Folders inside the repository, such as an
activated `.venv/bin`, do not count (see [Analyzers](#analyzers)). semgrep also needs rules
of the repository's own, or it says
`the repository has no rules of its own for it in .semgrep.yml, .semgrep.yaml or .semgrep/`.

**The repository is not trusted.**

```text
static_analysis: clippy was left out, because it runs code from this repository, which is not trusted; run `archer trust` to allow it
```

eslint, tsc and clippy run code from the repository. If you would run that code yourself,
run `archer trust` in the repository. Otherwise leave it: the review goes on without them.

**An analyzer ran out of time.**

```text
static_analysis: clippy was left out, because it ran past its time limit of 120.0 s
```

The first clippy run in a repository builds its dependencies, which in a large workspace
can take longer than the limit. Raise `analyzers.timeout_secs`, up to 600, in your global
configuration; a repository's `.archer/config.toml` can only lower it. What a run built before it was stopped is kept, so each run gets further.

**The worktree has moved on.**

```text
static_analysis: tsc was left out, because it reads the whole project, and the files in the worktree no longer match the code under review
```

tsc and clippy check the files in your worktree, so they run only while those match the
commit under review. Review commits soon after you make them, as the hooks do, and they run.

**A note cannot be read.**

```text
notes: .archer/notes/refunds.md: is larger than 16 KiB, the most a note may be; split it into smaller notes
notes: .archer/notes/captures.md:2: has the type "rule"; use invariant, decision, convention or gotcha
```

The message names the note, and the line for a mistake in its frontmatter. Fix the note; the
other notes are still read.

**`.archerignore` cannot be used.**

```text
diff: `.archerignore` ignores nothing, because line 2: glob pattern "foo[" has a "[" that is never closed; close it with "]", or write "\[" for a literal "["
```

Fix the line, or shorten a file over 64 KiB, or save it as UTF-8, and commit it. Until
then it leaves out nothing. It is read from the commit before the change under review, so
the fix applies to the changes made after you commit it.

**The embedding model is not installed.**

```text
related_notes: notes were not searched by meaning, because the embedding model nomic-embed-text is not installed; run `ollama pull nomic-embed-text`
```

Run `ollama pull nomic-embed-text` to find notes by meaning, or set
`notes.embed_model = ""` in your global configuration to turn the search off and stop the
message. Notes whose scope covers a change are given to the reviewer either way.

**The repository's configuration is invalid.**

```text
rules: `.archer/config.toml` in /Users/ana/src/shop is invalid and is ignored: …
```

Fix the file; the message says what is wrong. Until then, reviews of that repository use
your global configuration alone.

## Privacy and safety

- Archer sends nothing off your machine unless you turn it on in your global configuration.
  `context.github_issues` fetches the linked issue with `gh`, and `model.provider`
  and `request_check.enabled` send your requests and commits to a hosted model, which with
  `model.provider` can read the commit's other files too (see
  [the hosted review](review.md#the-hosted-review) and
  [the request check](review.md#the-request-check)). In
  a repository you trust, that repository's own code runs as you and can use the network;
  see [Analyzers](#analyzers).
- Everything read from a repository, including notes, instruction files, analyzer output
  and transcripts, is treated as data. It reaches the model between delimiters it cannot
  produce, and the model is told it is not instructions.
- A repository's configuration can never choose a model, turn on the network or run a
  command.
- A folder a repository commits can itself be laid out as a git directory, with a config
  that names commands for git to run. Archer never uses one as a repository: started from
  inside it, or inside a bare repository or a `.git`, every command says so and the hooks do
  nothing. Worktrees of a bare repository and submodules work as usual.
- Archer's git runs no hooks when it writes, which it does only to temporary indexes, objects
  and Archer's own git notes: `core.hooksPath` may name a folder the repository commits.
- Archer's git never fetches. In a partial clone, an object the clone lacks stays missing:
  a source that needs it, such as the line history or the search for callers, leaves out
  what it could not read, and the review goes on. `left_out` counts the files whose code
  the index and the code sources could not read for this reason.
