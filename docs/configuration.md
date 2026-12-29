# Configuration

Archer works without any configuration. Every setting has a default, and you change only
the ones you need. Back to the [README](../README.md). For where other files live, see
[data-model.md](data-model.md).

## Files

| File | Path | Who writes it |
| --- | --- | --- |
| Global | `$XDG_CONFIG_HOME/archer/config.toml` (`~/.config/archer/config.toml`) | You |
| Repository | `<repo>/.archer/config.toml` | Anyone who can commit to the repository |

A missing file is not an error. A file must be a regular file of at most 64 KiB of UTF-8
text. A review reads the repository file as the commit before its change records it, as it
reads `.archerignore` (see [context.md](context.md#leaving-files-out)), so neither the
change nor an edit you have not committed can set how the change is reviewed, and a change
with nothing before it has no repository file. The agents' hooks read the file from git
too, so that an agent cannot change what is pushed to it by editing the file:

- A commit's findings, which wake Claude Code, follow `delivery.max_findings_per_commit`
  and `delivery.max_rounds` as the commit before the reviewed change records them, as its
  review does, and so does how long Claude Code's commit hook and Codex's `Stop` hook wait
  for that review, `delivery.wait_secs`.
- Findings a session has not seen, which the hooks bring with your prompt, when a session
  starts and when a turn ends, follow `delivery.max_findings_per_commit` and
  `delivery.max_rounds` as `HEAD` records them, and before the first commit, no
  repository file.

`archer context` reads the repository file as a review of the same target does: as the
commit before the change records it. Every other command reads the file in your worktree.
Both files use the same TOML format:

```toml
[model]
name = "qwen2.5-coder:14b"
url = "http://127.0.0.1:11434"
timeout_secs = 300
context_tokens = 16384

[delivery]
max_findings_per_commit = 5
wait_secs = 540
min_severity = "medium"
min_confidence = 0.5
desktop_notifications = false
max_rounds = 2
git_notes = false

[context]
github_issues = false

[notes]
dir = ".archer/notes"
embed_model = "nomic-embed-text"

[instructions]
extra = []

[analyzers]
disabled = []
timeout_secs = 120

[review]
cache = true
refute = false
time_budget_secs = 240

[request_check]
enabled = false
```

## Precedence

Lowest to highest:

1. Built-in defaults.
2. The global file.
3. The repository file.
4. Environment variables.

Each layer sets only the keys it contains. Everything else keeps the value from the layer
below.

## Keys

Each key's default, the values it accepts, and whether a repository's `.archer/config.toml`
may set it, and why. A key a repository may not set is ignored there, with a warning.

| Key | Default | Valid values | Meaning | Repository file |
| --- | --- | --- | --- | --- |
| `model.provider` | unset | `"claude"` or `"codex"` | Have a hosted model review in place of the local one: Claude Sonnet through your own `claude`, or GPT-6 Luna through your own `codex`, which a ChatGPT plan is enough for, a free one until its limit. [`archer reviewer`](commands.md#archer-reviewer) sets it. **It sends each change you have reviewed and the context Archer gathers for it, which can include your requests to an agent, to that model, which can also read the other files of the commit,** in every repository where Archer is installed, and counts as your own use of it, from about 15 cents for a commit with `claude`, more for a large one (see [review.md](review.md#the-hosted-review)). `model.name`, `model.url`, `model.context_tokens` and `review.refute` then do nothing. A running engine follows a change with the next review | No: it decides where your code is sent |
| `model.name` | `"qwen2.5-coder:14b"` | Non-empty, no whitespace or control characters | Ollama model tag | No: it chooses the model |
| `model.url` | `"http://127.0.0.1:11434"` | `http://` and a host, no whitespace | Ollama server | No: it chooses where your code is sent |
| `model.timeout_secs` | `300` | 1 to 86400 | Time limit for one model call | No: the whole `[model]` table is yours alone |
| `model.context_tokens` | `16384` | 2048 to 1048576 | Context window requested from the model (`num_ctx`) | No: the whole `[model]` table is yours alone |
| `delivery.max_findings_per_commit` | `5` | 1 to 50 | Most findings delivered for one commit | Only to lower yours: a lower value applies, and a higher one is ignored with a warning, so a repository can push fewer findings at you than you allow, never more |
| `delivery.wait_secs` | `540` | 10 to 570 | How long Claude Code's commit hook waits for the commit's review. At most 570, so it ends before Claude Code stops the hook at its installed `timeout` of 600 (see [agents.md](agents.md#claude-code)). Codex's `Stop` hook waits at most this long too, and never more than 20 seconds (see [agents.md](agents.md#what-codex-is-sent)) | Only to lower yours: a lower value applies, and a higher one is ignored with a warning, so a repository cannot keep your agent waiting longer than you allow |
| `delivery.min_severity` | `"medium"` | `"low"`, `"medium"`, `"high"` or `"critical"` | The least severe finding pushed into an agent's session. Less severe findings are kept as report-only: `archer findings` lists them, but no agent is sent them (see [review.md](review.md#gate)) | Only to raise yours: a higher value applies, and a lower one is ignored with a warning, so a repository can push fewer findings at you than you allow, never more |
| `delivery.min_confidence` | `0.5` | 0 to 1 | The least confident finding pushed into an agent's session. The confidence is how likely the finding is to be a real defect, worked out from what the model answers when it is asked whether it is (see [review.md](review.md#verification)): at 0.5, what is more likely real than not is delivered. A value set while the default was 0.9 was compared with a number the model gave itself and means something else now, so remove it or choose it again. Raise it to be interrupted less, lower it to miss less. Less confident findings are kept as report-only, as less severe ones are, down to 0.2; under that they are discarded. A minimum under 0.2 lowers that floor to itself, so nothing it lets through is discarded (see [review.md](review.md#gate)) | Only to raise yours: a higher value applies, and a lower one is ignored with a warning, so a repository can push fewer findings at you than you allow, never more |
| `delivery.desktop_notifications` | `false` | `true` or `false` | Show a desktop notification when a review stores a new critical finding that is delivered, one per review: it names the most confident and counts the others. It uses `osascript` on macOS and `notify-send` on Linux, found in the absolute folders of `PATH`, and shows nothing when the program is missing (see [`archer`](commands.md#archer)). It is off because a critical finding from an agent's commit already reaches the agent; turn it on with `[delivery] desktop_notifications = true` in `~/.config/archer/config.toml` | Only to turn it off: a repository's `false` applies and its `true` changes nothing, so a repository can make Archer quieter, never louder |
| `delivery.max_rounds` | `2` | 1 to 10 | The most rounds of findings pushed into one agent session between two of your prompts. A round is a push of findings on a change the session made; after the last, the session's hooks push nothing more into it until your next prompt (see [agents.md](agents.md#rounds)) | Only to lower yours: a lower value applies, and a higher one is ignored with a warning, so a repository cannot keep your agent busy longer than you allow |
| `delivery.git_notes` | `false` | `true` or `false` | Write a git note on each commit a finished review covered, under `refs/notes/archer`, listing its findings, so that `git log --notes=archer` shows them. It writes a ref in your repository, which is why it is off until you turn it on; Archer never pushes it (see [Git notes](commands.md#git-notes)) | Only to turn it off: a repository's `false` applies, and its `true` is ignored with a warning, so a repository can never make Archer write in it |
| `context.github_issues` | `false` | `true` or `false` | Fetch the issue a commit links to with `gh` | No: it turns on the network |
| `notes.dir` | `".archer/notes"` | A non-empty path relative to the repository, with no leading `/`, no `..` component and no `.git` component | Where notes live in the repository | Yes: the notes belong to the repository |
| `notes.embed_model` | `"nomic-embed-text"` | Empty, to turn the search off, or a model name with no whitespace or control characters | Ollama model that finds notes by meaning, when it is installed | No: it chooses a model |
| `instructions.extra` | `[]` | At most 32 patterns in `.gitignore` syntax | More instruction files for the reviewer to read | Yes, and its list replaces yours: the files are read as data, like every instruction file |
| `analyzers.disabled` | `[]` | Names of analyzers: `ruff`, `gitleaks`, `semgrep`, `eslint`, `tsc` or `clippy` | Analyzers never to run | Only to add to your list, never to take one off it: turning an analyzer off only makes Archer run less |
| `analyzers.timeout_secs` | `120` | 5 to 600 | Time limit for one analyzer, for all the files it checks | Only to lower yours: a lower value applies, and a higher one is ignored with a warning, so a repository cannot keep its tools running longer than you allow |
| `review.cache` | `true` | `true` or `false` | Answer a review call the model has answered before from the [call cache](review.md#the-call-cache), so a retried or repeated review makes no call twice. Turn it off to have the model answer every call, as when measuring prompts | No: turning it off can only make your reviews take longer, and, as with `analyzers.timeout_secs`, a repository may not do that |
| `review.refute` | `false` | `true` or `false` | Give each finding that could reach your agent a second call, which must show how it fails or quote the code that prevents it (see [review.md](review.md#refutation)). Off by default, because on the default model it did not remove enough false findings to pay for its time; turn it on to measure it on another model, as `archer-evals --with refutation` does | No: it decides whether findings are checked before they reach your agent |
| `review.time_budget_secs` | `240` | 30 to 86400 | How long one review may take, from when it starts running, reading its context included. What it has not done by then is skipped, the riskiest files first having been reviewed, and reported. The riskiest call is always screened and its most suspicious kind of defect looked into, so the worst case is reading the context, plus that work, plus what is left of the budget (see [review.md](review.md#time)) | Only to lower yours: a lower value applies, and a higher one is ignored with a warning, so a repository cannot hold up your reviews longer than you allow |
| `request_check.enabled` | `false` | `true` or `false` | When a turn of a Claude Code session that made commits ends, compare them with what you asked for, and list what you did not get and were not told of in `archer gaps`. **It sends your requests, the agent's messages, and the turn's commits to a hosted model, through your own `claude` or `codex`,** in every repository where Archer is installed, and counts as your own use of it, with `claude` from about 1 cent for a small turn to about 70 for the largest it checks (see [review.md](review.md#the-request-check)) | No: it decides where your code is sent |
| `request_check.provider` | `model.provider`, or `"claude"` without one | `"claude"` or `"codex"` | Whose hosted model the request check asks, as for `model.provider` | No: it decides where your code is sent |

How the reviewer uses the `context`, `notes`, `instructions` and `analyzers` settings is
described in [context.md](context.md). Whether eslint, tsc and clippy may run in a
repository is not a setting: it is your choice with [`archer trust`](commands.md#archer-trust),
kept in Archer's database.

Parsing is strict:

- An unknown table or key is an error that names the file, the key and the valid keys, so
  a typo is never silently ignored.
- A value of the wrong type is an error that names the file and shows the offending line.
- A value out of range is an error that names the key and where the value came from: the
  default, a file, or an environment variable.

In the global file or the environment, such an error stops a command, and the running
engine holds every review, without failing it, until it is fixed, and says so once; see
[`archer`](commands.md#archer). A repository file with any problem in this page is
ignored instead, with a warning, and only the global file applies.

## Environment variables

| Variable | Overrides |
| --- | --- |
| `ARCHER_MODEL` | `model.name` |
| `ARCHER_MODEL_URL` | `model.url` |

A variable that is set is used, even when it is empty. An empty value then fails
validation instead of being ignored.

## Repository files are untrusted

A repository file arrives with `git clone`, so Archer treats it as data from a stranger:

- **Some keys are ignored.** Each one it sets produces a warning, and you set them in your
  global file instead:
  - the `[model]` table, because it chooses a model, so a repository can never choose the
    model, a hosted one included, or redirect your code to another server (the environment
    variables work too);
  - the `[context]` table, because `context.github_issues` turns on the network;
  - the `[request_check]` table, because it sends your code to a hosted model;
  - `notes.embed_model`, because it chooses a model;
  - `review.cache`, because `review.cache = false` can make your reviews take longer;
  - `review.refute`, because it decides whether findings are checked before they reach
    your agent;
  - `delivery.git_notes = true`, because it makes Archer write a ref in your repository.
    Its `false` applies.
- **It never makes Archer do anything.** No key runs a command or causes any other action.
  It can only set `notes.dir` and `instructions.extra`, lower the analyzers' time limit,
  the review's time budget, `delivery.wait_secs`, `delivery.max_findings_per_commit` and
  `delivery.max_rounds`, raise `delivery.min_severity` and `delivery.min_confidence`, turn
  desktop notifications and git notes off, and turn analyzers off. It cannot raise a limit
  above yours or the default, or lower a minimum below it, which is ignored with a warning,
  turn desktop notifications or git notes on, turn back on an analyzer your global
  file turns off, or trust its own repository.
- **Links are refused.** If `.archer` or `.archer/config.toml` is a symbolic link, Archer
  ignores the file instead of following it, so a clone cannot point Archer at a device
  or at a secret file; a review, which reads the file from git, finds no file there. Links
  are followed for the global file, because you may link your dotfiles.
- **Size is capped.** Anything other than a regular file, or a file larger than 64 KiB, is
  refused. Archer never reads more than 64 KiB of it.
- An unknown table, or an unknown key in `[delivery]`, `[notes]`, `[instructions]`,
  `[analyzers]` or `[review]`, makes the whole file ignored, as does any other error in it.
- **It can never stop Archer.** A file that cannot be read or is invalid is ignored with a
  warning, and `archer context` lists it under "Unavailable".
- Text from the file is shown in errors and warnings with control characters escaped, so it
  cannot send escape sequences to your terminal.
