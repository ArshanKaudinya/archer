# Context

What the reviewer reads besides the diff, where each part comes from, and how to see it for
any commit with `archer context`. Every review reads exactly the context `archer context`
shows. Back to the [README](../README.md). The shapes stored and
printed are in [data-model.md](data-model.md#context), and the settings in
[configuration.md](configuration.md).

A small model reviews well only when it is shown the right few things: the change, the code
around it, why it was made, and the rules it must respect. Archer finds code by structure,
meaning who defines and who calls what, never by similarity search. Everything is read from
the commit under review, not from your worktree, so a review is the same however far you
have moved on.

## Sources

In order of importance. When a review does not fit the model's context window, sources are
left out from the bottom of this order up (see
[Fitting it into the context window](#fitting-it-into-the-context-window)).

| Source | What the reviewer gets | Where it comes from |
| --- | --- | --- |
| `diff` | The change, with whole surrounding functions and a line number on every line | `git show -W`, without [files left out](#leaving-files-out) |
| `intent` | What the change was meant to do | Your latest requests to the agent, from its session transcript; the commit message; the branch name; with `context.github_issues`, the linked issue |
| `notes` | Notes whose scope covers a changed file | [Notes](#notes) |
| `changed_symbols` | The functions, methods and types the change touches, and any signature that changed | The code index, before and after the change |
| `callers` | Up to 5 places that use each changed symbol, with 3 lines either side | The code index; `git grep -w` for other languages |
| `rules` | The rules from instruction files that cover the changed files | [Instruction files](#instruction-files) |
| `static_analysis` | Warnings that linters report on the changed lines | [Analyzers](#analyzers) |
| `past_findings` | Open and rejected findings on the changed files, with the reasons given | Archer's findings |
| `tests` | The tests that cover the changed files, and whether this change touched them | Test file naming, imports and references in the code index |
| `related_notes` | Notes linked from the scoped ones, and notes found by search | [Notes](#notes) |
| `definitions` | Signatures of the functions and types the changed lines call | The code index |
| `line_history` | Earlier commits on the changed lines, marking the fixes | `git log -L`, at most 5 commits per range |

## Leaving files out

Some files are never reviewed: package managers' lockfiles, vendored code (anything in a
`vendor`, `node_modules` or `third_party` folder), files git treats as binary, and files
that `.gitattributes` marks `linguist-generated`. A review counts them as skipped.

To leave out more, commit a `.archerignore` file at the root of your repository. It uses
`.gitignore` syntax:

```gitignore
generated/
*.min.js
!tools/keep.min.js
```

- It is read from the tree under review: a commit's own `.archerignore`, or for your
  uncommitted changes, the one in your worktree. An edit you have not committed does not
  change the review of a commit.
- A renamed file is left out when its new path matches, and a deleted file when its old
  path does.
- If a line is not a valid pattern, or the file is over 64 KiB or not UTF-8, it leaves out
  nothing, and the engine says why on the line that reports the review.

## The code index

Python, JavaScript, TypeScript (with TSX), Go and Rust are parsed with
[tree-sitter](https://tree-sitter.github.io/), using each language's own definition and
reference rules. The index records, for every version of every file, the symbols it defines,
the names it uses and what it imports.

- It is built on demand, the first time a review needs it, and only for files it has not
  seen. The first build for a large repository takes a few seconds per thousand files;
  every later commit only parses the files that changed.
- JavaScript is read from `.js`, `.mjs`, `.cjs` and `.jsx` files, TypeScript from `.ts`,
  `.mts` and `.cts` files, declaration files included, and TSX from `.tsx` files.
- It lives in Archer's database, keyed by git's id for the file's content, so switching
  branches or rebasing costs nothing.
- In other languages, callers are found with `git grep -w` on the name of the changed
  function, and the other code sources are left out.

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
- Notes it links to with `[[name]]` follow, if there is room.
- With an embedding model installed in Ollama (`nomic-embed-text` by default), up to 3 more
  notes are found by meaning, using a summary of the change, cut to 8 KiB, as the query. A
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

The full format is in [data-model.md](data-model.md#notes).

## Instruction files

The reviewer reads the same instruction files your coding agents read, and checks each
change against them:

- `CLAUDE.md` and `AGENTS.md`, in the repository root and in any folder;
- `GEMINI.md`, `.github/copilot-instructions.md`, `.cursor/rules/`;
- `CONTRIBUTING.md`, the root `README.md`, and architecture and decision documents under
  `docs/`;
- your own `~/.claude/CLAUDE.md`;
- any path listed in `instructions.extra`.

A file in a subfolder applies only to that folder, as it does for the agents. Each file is
split into separate rules by one model call, which is cached until the file changes. Only
rules that a diff can show being broken are used. A finding about a broken rule quotes it
and names its file and line.

If the model's list of a file's rules breaks its schema twice, that file's rules are left
out and the review goes on. If the model server cannot be reached, does not answer in time
or breaks the connection, the remaining files are not tried, and the review waits and runs
again later.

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
repository can never make Archer run its code. It covers every worktree of the clone. To
take it back:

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
- **gitleaks** checks each changed file on stdin, with the repository's `.gitleaks.toml` and
  `.gitleaksignore`. It is asked to redact what it finds, and Archer never reads the secret
  from its report: the reviewer gets the rule and its description, never the secret.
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
  repository. A solution-style config, whose `references` list the real projects as Vite's
  does, stands for up to 8 of the projects it references, which must be config files inside
  the worktree. A config Archer cannot read is reported as a failure. tsc's incremental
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
  so they never wait for or undo your own builds. clippy's folder costs as much disk as a
  debug build of the workspace, often a few gigabytes. Each folder must belong to you and
  have mode `0700`, or it is not used. Each repository's folder is named by a hash of its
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
always comes from `PATH`.

Analyzers run with only a few of your environment variables: `HOME`, `USER`, `LOGNAME`,
`LANG`, `LC_*`, `TMPDIR`, `TZ`, `CARGO_HOME`, `RUSTUP_HOME`, `RUSTUP_TOOLCHAIN` and
`NVM_DIR`, with `PATH` cut down as above and `NO_COLOR=1`. Anything else, such as
`RUSTC_WRAPPER` or `GIT_DIR`, is not passed on. Each analyzer has a time limit for all the
files it checks, `analyzers.timeout_secs` (120 seconds by default); at the limit it is
stopped along with every process it started. Archer reads at most 4 MiB of an analyzer's
output, and 64 MiB of clippy's.

A missing analyzer is never an error. `archer context` lists each analyzer that had changed
files to check but gave no warnings on them, and why: it is not installed, it is turned off,
the repository is not trusted, the worktree has moved on, the repository has no semgrep
rules, it ran out of time, it failed (with the start of its error output), or its output
could not be read, for instance because it printed more than Archer reads. An analyzer with
nothing to check, such as ruff when no Python file changed, is not listed.

## Fitting it into the context window

The model's context window (`model.context_tokens`) holds the system prompt, the context
and the answer. Archer measures how many bytes of prompt make a token for each model, by
its name and tag, so `archer context` reads the same ratio whether Ollama is running or not,
starts from 3 bytes per token until it has measured 2,000 tokens. After every review, it
divides the bytes of the whole prompt, system message included, by the prompt tokens Ollama
reported. Ollama counts every token, even those of a prefix it reused from its cache, and
its count includes the chat template's own tokens, so the estimate errs towards too many
tokens, never towards a prompt that Ollama would cut. It leaves 5% of the window spare.

A review is split into model calls, each with its own piece of the diff and the context
about that piece's files. Several files or hunks share a call while their diff takes at
most half of the room the system prompt leaves, because a diff's context is usually about
as long as the diff. A hunk larger than that gets a call of its own, as large as the room
the items that are never dropped leave it. A hunk larger still, such as a large new file,
is cut into runs of consecutive lines, each in a call of its own with its real line
numbers and titled `part 2 of 5`. Cuts fall between top-level definitions, after a blank
line where one is near, as the code index finds them; in a file the index does not read,
at blank lines; and only failing those, at any line. Only a single line too long for a
whole call is not reviewed, and `left_out` says so.

The diff, the intent and the scoped notes are never left out, within limits: the intent
takes at most a quarter of the window, as well as at most 12 KiB, and the scoped notes
together take at most a quarter. Past that quarter, the notes with the least specific
scopes go first, `**` before `src/**` before `src/refund.rs`, and then the largest. They
can then be left out for room, last of all, and `left_out` names them. A file for which
the system prompt, the intent and its scoped notes leave no room at all is not reviewed,
and `left_out` says which took how many tokens.

When a call's context does not fit, items are left out in this order until it does:

1. `line_history`
2. `definitions`
3. `callers` beyond the first 3 of each symbol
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
Context of 31857f4 for qwen2.5-coder:14b: a 16,384-token window, 2,048 of them kept for the answer, at 3.0 bytes per token (the default until measured).

Call 1 of 1: 2,719 of 16,384 tokens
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

A call's tokens are those of exactly the messages `--prompt` prints for it, the system
prompt included, which is why they are more than its items add up to. An item's tokens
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
model would receive in each call.

A review uses exactly this context: the engine assembles it the same way, from the same
sources, settings and caches, and sends each call's messages as `--prompt` prints them.
The two differ only where what they read changes in between, such as a finding stored or
a verdict given since, a token ratio measured by another review, a worktree that moved on
for tsc and clippy, or an agent's transcript, which only the review of an agent's work
reads, because `archer context` does not know the session. `--json` prints the
[Context JSON](data-model.md#context-json). A step that takes more than a second, such as
indexing a large repository for the first time, says what it is doing on stderr.

`archer context` runs no review. It asks the model only to extract the rules of instruction
files it has not read before. It writes Archer's caches: the code index, the extracted
rules and the note embeddings. For your uncommitted changes, it also writes git objects:
like a review, it reads them through a temporary index with `git add -A` and
`git write-tree`, which leaves unreachable objects in the repository's object store until
git collects them as garbage. Your index, worktree and branches are not touched. Running it
twice gives the same answer.

## Privacy and safety

- Archer sends nothing off your machine. The only exception is the linked issue, fetched
  with `gh` only when you turn on `context.github_issues` in your global configuration. In
  a repository you trust, that repository's own code runs as you and can use the network;
  see [Analyzers](#analyzers).
- Everything read from a repository, including notes, instruction files, analyzer output
  and transcripts, is treated as data. It reaches the model between delimiters it cannot
  produce, and the model is told it is not instructions.
- A repository's configuration can never choose a model, turn on the network or run a
  command.
