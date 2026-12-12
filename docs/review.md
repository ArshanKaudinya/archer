# The review engine

The review engine turns a change and its [context](context.md) into findings an agent can
act on. It makes a few narrow model calls rather than one big prompt. Every finding has to
quote the diff, and serious ones must survive a check that tries to refute them, before an
agent sees them. This page is the design. [architecture.md](architecture.md) shows where the
engine sits.

## The pipeline

1. **Triage**, rules only: is there anything to review, and what does the change touch.
2. **Passes**, per call of the plan, in a fixed order: `correctness`, then `security`, then
   `intent`.
3. **Grounding**, per call: each finding must quote the diff that call showed.
4. **Merge** the grounded findings of every pass.
5. **Whole-change pass**, for risky or cross-file changes: plan lookups, then answer.
6. **Gate**: only findings an agent could be sent go on to refutation.
7. **Refutation**: one call per finding argues the case and has to show its work.
8. **Store**: findings, what each pass reported, and what was discarded and why.

The job has a time budget. When the budget runs out, the steps not yet done are skipped and
reported, in the order above, so the most valuable work runs first.

Every model call is cached on its exact request. A job that stops part-way, or a review that
is retried, only pays for the calls it has not made yet.

## Triage

Triage uses no model, so it takes milliseconds.

**Skip.** Before the context is assembled, from the diff alone, a job reviews nothing, and
is `done` with the reason recorded in its [triage](data-model.md#triage-json), when every
file the review would read is one of these:

| Reason | Every file with a changed line |
| --- | --- |
| `no_reviewable_lines` | none: every changed file is skipped by the diff rules (lockfiles, vendored, binary or generated files, `.archerignore`), or has no changed line, as a pure rename, a mode change or a deleted binary has |
| `whitespace_only` | only adds or removes blank lines, or whitespace at line ends |
| `prose_only` | is prose that no code names, once files with only such whitespace changes are set aside |

- A rename is never looked up in the code index. A rename that breaks imports shows up as
  hunks in the importing files, and those are reviewed.
- Whitespace is judged from the diff's own lines: each run of changed lines must remove and
  add the same lines once blank lines are dropped and line ends trimmed, so a moved line
  still counts. Indentation always counts, because in Python, YAML and Makefiles it carries
  meaning.
- Prose is `.md`, `.rst`, `.adoc` and `.txt`, but never `requirements*.txt`,
  `CMakeLists.txt` or a file under a `prompts/` folder, which programs read. A prose file is
  code when a file in a programming language names it, as `include_str!`, `//go:embed` or
  an `import` does. That takes one `git grep` of the reviewed tree for the prose files'
  names, and only when every other file is skipped. A name found only in a comment counts
  too, and so does a search that fails, stops after 5 seconds, or finds a name more than
  1,000 times: each costs a review, never a finding.

**Tags** are hints, not gates. They come from added *and removed* lines, and from the
signatures of the changed symbols where the language is indexed; comment-only lines and
prose files are left out. Each tag has one rule, kept in one table in the code
(`review/triage.rs`): whole words of a line, text in it, and for `config` file paths:

| Tag | Set when the changed lines |
| --- | --- |
| `auth` | touch names about auth, sessions, tokens, permissions, roles or passwords |
| `input` | parse or decode outside input: requests, arguments, files, environment, deserializers |
| `db` | contain SQL or call a database client |
| `shell` | build a command line or call a shell, `eval` or `exec` |
| `paths` | join or resolve file paths from variables |
| `crypto` | call hashing, signing, encryption or random-number functions |
| `web` | set cookies, CORS, headers, TLS verification, or render raw HTML |
| `config` | change CI workflows, Dockerfiles, or deployment and security settings |
| `cross_file` | change a symbol that another changed file references, as the code index finds the symbol's uses |
| `public_api` | change or remove the signature of an exported or public symbol: `pub` in Rust (not `pub(crate)`), a capital letter in Go, a top-level name without a leading `_` in Python, a top-level `export` or `exports.` in JavaScript and TypeScript |

**Risk** is 0 to 3: one point for a large change (more than 200 added and removed lines, or
more than 5 files with changed lines), one for any of `auth`, `db`, `shell`, `paths`,
`crypto`, `web` or `config`, and one for `public_api`.

A tag never stops a pass from running. It adds a focused line to the `security` pass's
task, after its checklist, and decides whether the whole-change pass runs. A missed tag
therefore costs focus, never a finding.

**Decision: rules, no model.** The product plan allows a small model here. Rules are
instant, deterministic and testable, and a wrong tag only changes focus. A model can sit
behind the same `Triage` value later, if the evals show rules are too coarse.

## Passes

| Pass | Runs when | Requires | Looks for |
| --- | --- | --- | --- |
| `correctness` | always | the diff | wrong results and mishandled errors: conditions, bounds, empty and null cases, units, ignored or swallowed errors, leaked resources |
| `security` | a changed file is neither a test nor prose | the diff | injection, missing or weakened authorization, path traversal, SSRF and open redirects, unsafe deserialization, leaked secrets, weak crypto, insecure settings, CI workflows that run untrusted input |
| `intent` | the intent holds a request from the agent's user or a linked issue, or a scoped note covers a changed file | the intent, or a scoped note | code that contradicts the request, or breaks a recorded decision in the scoped notes or a project rule. Never "not done yet": agents commit in steps |

A pass that requires sources runs on a call that reads an item of one of them. When every
such item that applies to a call was left out of it for room, the pass is skipped for that
call and the skip is recorded. A call that no such item applies to is not reviewed by the
pass, and nothing is recorded: there was nothing for it to check the call against.

A pass is data, not a code path: its instructions, its answer schema, the categories it may
report, its prompt version, the sources it requires, whether a review is worth anything
without it, the changes it reviews, and its focus lines, in one ordered list in
`review/passes.rs`. All three passes are in the list; a pass without an entry never runs. Each finding stores the prompt version of the
pass that found it, which covers the shared system prompt too. A test pins each pass's
version next to a hash of `reviewer.md`, its instructions, its schema and its focus lines,
so a prompt edit without a new version fails it.

**Which changes `security` reviews.** Any file with a changed line that is neither prose
nor a test, by the conventions of `context/test_paths.rs`. That takes in CI workflows,
Dockerfiles and settings files, not only programs, because insecure settings and workflows
that run untrusted input live there. A change to tests or prose alone skips it, and the job
records no skip: there was nothing for it to look at.

**What `intent` reviews against.** A request the user sent the agent, as the transcript
holds it, or the linked issue, and the scoped notes. Commit messages and the branch name
alone do not run it: an agent writes them itself, and they rarely say anything the code
could contradict. So the intent counts as a source of the pass only when it holds a request
or an issue. Without one, the pass runs only on the calls that read a scoped note. It
reports two categories: `intent`, for code that contradicts the request or the issue, and
`rule`, for code that breaks a decision recorded in a note or a project rule in a way that
is a defect. It reports contradictions only, never a part of the request that is not done
yet, because agents commit in steps. Its evidence still comes from the diff, and the body
names the request or note it contradicts.

**Focus lines.** For each of the tags `auth`, `input`, `db`, `shell`, `paths`, `crypto`,
`web` and `config` that triage set, the security task gains one line under "This change
touches:", after its checklist and before its closing line. The lines are one table in
`review/passes.rs`. Triage runs once per job, while its context is assembled, so every call
of a job sends the same task, and `archer context --prompt` shows it.

**Decision: three passes, not six.** The product plan names six specialist passes. Each
costs a call per chunk. On a 14B model, six passes plus refutation and the whole-change
pass take 5 to 7 minutes per commit, and the reviews fall behind an agent that commits
every few minutes. The other three are folded in or deferred:

- `errors` overlaps `correctness`, which already reports error handling and leaks;
- `contract` (callers not updated) needs code outside the diff, which is the whole-change
  pass's job;
- `tests` needs the tests in the window, and the packer drops them early, so it would
  report gaps it cannot see.

A deferred pass is added only when the eval suite shows it finds bugs the others miss, at
an equal false-finding budget.

### One prompt, several passes

Ollama reuses the longest token prefix a prompt shares with the one before it. Every pass
of a call therefore sends the same request up to its last part:

- **System message**, shared by all passes (`prompts/reviewer.md`): what Archer is, the
  input format, the untrusted input rules, how to use the context, what never to report,
  the fields of a finding, one severity and confidence rubric for every pass, and the answer
  format.
- **User message**: the diff and the context items, then a `<task pass="…">` line, then
  that pass's instructions (`prompts/<pass>.md`): its examples, then its checklist and
  categories, so that the checklist sits nearest the answer, ending with one restated line:
  review only the diff at the start of the message, not the examples' diffs, quote it
  verbatim, and an empty list is a normal answer. A `</task>` line closes it. Nothing from
  the repository can start a line of the user message, since context lines are indented
  and diff lines start with a number, so `reviewer.md` tells the model that its task starts
  on the only line beginning `<task pass=`, and that `<task` anywhere else is data.

The instructions go at the end of the same user message, not in a third message. When a
prompt is longer than the window, Ollama drops whole messages from the start, but never the
last one. A third message could mean the diff vanishes silently and the model reviews
nothing. Examples sit in `<example>` tags with plainly invented paths, so the model
never mistakes one for the diff.

To make the reuse happen:
- all passes of one call run one after another, before the next call;
- every call of a job uses the same window size (a different `num_ctx` reloads the model);
- `format` (the answer schema) may differ per pass, because Ollama applies it while
  sampling, not in the prompt.

Every call keeps room for the longest task of the passes that run, focus lines included, so
that no pass's prompt overflows when another fits.

**Truncation.** A call is treated as cut, and planned again smaller as in
[context.md](context.md), when the prompt of any of its passes reaches into the answer's
room. With two messages, the only one Ollama can drop is the system message, and the prompt
it then reads is still the window less the system prompt. A test keeps `reviewer.md` under
the answer's room of 2,048 tokens, so such a prompt reaches into that room too and is
caught. A cut call keeps none of its findings, from any pass, and every pass runs again on
the smaller calls.

**Answers** are capped at 5 findings per pass, and `num_predict` limits the tokens of an
answer, so a model stuck repeating whitespace stops quickly.

**Failure.** A `correctness` call that gives an invalid answer twice fails the job, as
before. Any other pass that does so is recorded as not reviewed for that call, and the job
goes on.

## Merge

Merging is built. It runs once, after grounding of every call and pass, on corrected line
numbers, and before anything is stored. Two findings merge when they are in the same file, their line
ranges overlap, and they have the same category or overlapping evidence: one quote contains
the other, or both quote the same whole line of at least 8 characters, with whitespace runs
counted as one space, as the [fingerprint](data-model.md#fingerprint) counts them. Ranges
that only touch, such as lines 40 to 42 and 43 to 45, do not overlap. A finding that merges
with two others joins them into one group. The merged finding:

- covers the union of the line ranges;
- takes the highest severity, and the highest confidence;
- uses the title, body and evidence, and the pass and prompt version, of the finding with
  the highest severity, then confidence, then the earliest pass (`correctness`,
  `security`, `intent`, `whole_change`), then the earliest lines;
- takes its category by a fixed precedence: `security` > `intent` > `error_handling` >
  `resource_leak` > `contract` > `logic` > `test_gap` > `rule`.

The result never depends on the order the findings came in. The merged finding keeps each
pass's own report, for `finding_reports` (see [Data](#data)), and the job's summary counts
the findings `merged` away.

**Analyzer warnings.** A static-analysis warning on a line the merged finding covers is
attached when one row of a table in `review/merge.rs` gives its kind:

| Analyzer | Rules | Kind |
| --- | --- | --- |
| gitleaks, semgrep | every rule | `security` |
| ruff | `S` (bandit) | `security` |
| ruff | `B` (bugbear), `F` (pyflakes) | `logic` |
| ruff | `BLE` (blind except) | `error_handling` |
| eslint | `security/…` | `security` |
| tsc | every diagnostic | `logic` |
| clippy | rustc's error codes, `E…` | `logic` |
| clippy | `unused_must_use` | `error_handling` |

The body ends with `Also flagged by <analyzer> <rule>.` for each such rule, once, and the
confidence rises by 0.1, at most to 1, once, when a warning's kind is the finding's
category, for example a security rule on a security finding. A warning no row covers, such
as a style or formatting rule, is neither mentioned nor raises the confidence. clippy's
lint ids do not name their group, so its correctness lints cannot be told from its style
lints, and none is attached.

**Fingerprints** no longer include the category. A defect reported as `logic` by one pass
and `security` by another is the same defect, so rejecting it once must suppress both. The
recipe becomes `archer-finding-v2`, and migration 3 recomputes the stored fingerprints.

## Whole-change pass

**When it runs:** the risk is 2 or more, or the change has the `cross_file` tag. A small
change confined to one file skips it.

**What it gets:** the changed symbols, the callers, the rules, the scoped notes and the
findings so far.

**What it looks for:**

- changed files that no longer agree with each other;
- what the change should have included: a schema change with no migration, an endpoint with
  no auth check, a config key with no default;
- callers or code outside the diff that the change breaks;
- broken project rules or recorded decisions.

It makes two calls, both through `format`, so they work with any model and are cached like
any other call:

1. **Plan.** The model asks for at most 4 lookups.
2. **Answer.** Archer runs the lookups deterministically. The model then gets their
   results as context items, and returns findings.

| Lookup | Returns |
| --- | --- |
| `read_file(path, start, end)` | up to 200 lines of a file in the reviewed commit |
| `find_references(name)` | up to 20 places that use a name, from the code index |
| `search_notes(query)` | up to 3 notes |
| `line_history(path, start, end)` | up to 5 earlier commits on those lines |

**Decision: plan then answer, not native tool calling.** With `format` set, the model
cannot emit a tool call on that turn. qwen2.5-coder also often writes tool calls as plain
text. Two structured calls are deterministic, cacheable, and work with every model.

Its findings are grounded against the whole job's diff, not one call's. The evidence must be
the changed line that needs a counterpart (the changed signature, the schema line), and the
body names where the counterpart should be.

## Gate

The gate runs before refutation, so refutation is only spent on findings that could be
delivered. A finding passes it when its severity is at least `delivery.min_severity`
(default `medium`). At most 5 per job go on to refutation, by severity, then confidence.

A finding that does not pass is stored as `open` with `gate = 'report'`. It shows in
`archer findings`, but is never pushed into an agent's session. `deliver` only sends
findings with `gate = 'deliver'`.

A later review that reports the same finding again decides its gate again from the new
severity, so a finding raised to `medium` becomes deliverable. One already sent to a
session stays `deliver` when its severity drops: the gate decides what is pushed, and never
takes back what was. A repository's `.archer/config.toml` may raise `delivery.min_severity`
but not lower it (see [configuration.md](configuration.md)).

**Built:** the threshold, each finding's stored `gate`, delivery of `deliver` findings only,
and the count of report-only findings in each review's summary. The cap of 5 on refutation
comes with refutation.

**Confidence is not gated yet.** The prompts already tell the model not to report below
0.7, so a threshold of 0.6 would do nothing. Phase 5 calibrates confidence from your
verdicts, and only then gates on it.

## Refutation

A finding that passes the gate gets one more call. That call reuses its chunk's prompt
prefix, and adds the claim, the 40 lines around the evidence, and the definitions it calls.

The claim is framed as another reviewer's hypothesis, without its severity or confidence,
and the prompt says both outcomes are common. The answer must give, before its verdict:

- `failing_input`: a concrete input or situation that goes wrong;
- `trace`: the steps from that input to the failure;
- `preventing_code`: if the model says the defect cannot happen, the code that prevents it,
  quoted verbatim.

Then code, not the model, decides:

| Verdict | Kept when | Effect |
| --- | --- | --- |
| `real` | `failing_input` is not empty | delivered |
| `not_real` | `preventing_code` is found in the prompt, as grounding matches quotes | discarded, with the reason stored |
| `unsure` | anything else, including a `not_real` whose quote is not found | kept, one severity lower, then gated again |

**Measured, not assumed.** The eval suite reports what share of planted bugs refutation
removes and what share of false findings. It stays only if it removes at least 30% of false
findings while losing at most 5% of true ones. Otherwise it is turned off by default.

## The call cache

The cache is a `Backend` wrapper, `model::Cached`. Each answer is stored under the
request's identity: `model::request_key` (system, user, schema, temperature, seed, window and
answer cap), plus the model's exact digest. It stores the raw answer, invalid ones included,
its token counts and why the model stopped, and the review validates it again on read.

As a result:
- a prompt edit changes the request, so only the calls it touches are made again;
- a change to validation or grounding needs no new key;
- a job retried after a crash makes no call twice, seed retries included.

Only review calls are cached. The engine wraps the model where a job reviews, not
everywhere: extracting the rules of instruction files has its own cache, by the file's
hash, and `archer context` makes no review calls. The setting `review.cache = false` in your
global config turns the cache off; the eval runner does, so every run asks the model.

A cached answer says so (`AnsweredBy::Cache`) and carries no timings. It never feeds the
bytes-per-token ratio again, because the call that measured it already did. A review counts
the calls the cache answered, and the engine's line for the job shows them.

**The ratio a job plans with.** A job stores in `jobs.token_ratio` the bytes per token it
planned its calls with, the first time it plans them. A job run again, retried after a
failure or a crash or revived by `archer review` without `--force`, plans with that ratio rather than the
shared one, which other reviews have moved since, so it sends the same prompts and the cache
answers them. Every ratio is rounded to a multiple of 2^-20 before planning, which a float
holds exactly, so the stored ratio plans exactly the same calls, and `archer context` plans
as a new job would.

**Decision: a forced review plans afresh.** `archer review --force` clears the ratio of a
job that ended, `done`, `failed` or `cancelled`, so it plans with the current shared one. You asked for a
new review, and every other input, the config, the prompts, the context, is read afresh too;
a ratio measured since plans calls that fit better. The cache still answers every call whose
prompt is unchanged, so on a small change the forced review usually makes no call at all. A target's own findings are
left out of its `past_findings`, so a second review of an unchanged commit sends the same
prompts.

The cache only saves time, so it never fails a review. A read that fails asks the model, and
a write that fails leaves the answer out of the cache but still uses it. Both are counted in
the job's summary as `cache_errors`. Model errors are never cached.

**The job's own connection.** The wrapper borrows the database connection the job already
holds, behind a lock, for the length of the review. A second connection would be one more
thing to open and fail, and the job does not touch the database while the model answers.

Rows record their model and use. A hit sets `used_at` at most once a day, as the code index
does, and a row unused for 30 days is pruned with the code index, when the engine starts and
then once a day.

**Decision: pruned by age only.** The design also pruned rows whose model is no longer
installed. Knowing that means asking the model server for its models, a call the prune
does not otherwise need, and a model removed and pulled again keeps its digest, so its rows
are still good. A row of a removed model costs only its few kilobytes until it ages out.

## Data

Schema version 3:

- `call_cache`: one row per answered request.
- `model_calls`: one row per call a job made or found in the cache. It records the stage
  (a pass, `whole_change_plan` or `refutation`), the chunk (none for the whole-change
  pass), the seed, whether the cache answered, tokens, the time Ollama reports for loading,
  reading and writing, and the outcome: `answered`, `invalid`, `capped` (cut off at the
  answer cap), `truncated` (the prompt reached into the answer's room) or `failed` (a model
  error), with a short detail when it is not `answered`, stored raw and escaped when
  printed. This is where "the pass did not run" and "the prompt was cut" show up. The
  review collects them as it runs, and the job writes them after the model has answered,
  in the transaction that stores the findings, or, when the review fails, in one of their
  own, since that is when they matter most; if even that fails, the engine logs
  `calls_not_kept`. A job's rows always describe one run: a run that reviews replaces the
  job's `model_calls`, `discarded` and `finding_reports` rows, all or nothing; a run that
  fails writes its `model_calls` only when no run of the job ended `done` before, and otherwise
  leaves every table as it is, its error recorded on the job. A job forced again and
  answered by the cache has rows with `cached = 1`.
- `finding_reports`: one row per pass and job that reported a stored finding. It holds that
  pass's own category, severity, confidence, title and prompt version. A finding merged from
  two passes has two rows; a pass that reported it twice in one run, from two overlapping
  calls of a split file, keeps its stronger report, by severity then confidence. A review
  by another job adds rows rather than losing the old values. A finding is matched to the
  stored one by the fingerprint of any of its reports' evidence, against every fingerprint
  the stored one was ever reported under (`finding_fingerprints`), so a merge worded by
  another pass than last time is still the same finding. A report that quotes a rejected
  finding is taken out of its merged finding, which the other reports still store; see
  [Storing a finding](data-model.md#storing-a-finding).
- `refutations`: one row per finding and job that was refuted and kept: the verdict (`real`
  or `unsure`), the failing input, the trace and the reason.
- `discarded`: each candidate that did not become a finding: ungrounded, about a file not
  in the diff, or refuted `not_real`. Each row keeps the whole candidate as the model
  stated it, its pass, location, category, severity, confidence, title, body and evidence,
  and the reason. A run keeps each distinct candidate once, so the job's `dropped` count
  may exceed its rows. Phase 5's miss diagnosis needs these. An invalid answer has no candidates;
  its `model_calls` row and cached raw text record it.
- `jobs` gains `triage` (JSON: tags, risk, the passes run and skipped, and why) and
  `token_ratio` (the ratio the job planned with).
- `findings` gains `gate` (`deliver` or `report`). Its `severity` and `confidence` are the
  values after merge and refutation; each report keeps the raw ones.

`Pass` gains `security`, `intent` and `whole_change`.
[data-model.md](data-model.md) holds the exact schema.

## Measuring it: the eval suite

`evals/` holds cases, each a small repository declared as files, never a script, so the
runner runs nothing from a case. [evals/README.md](../evals/README.md) says how to run the
suite and add a case. Each case has:

- a clean commit, then a commit to review;
- its intent: the commit message, and optionally the request the user gave the agent, which
  reaches Archer through Claude Code's commit hook and a session transcript, as it would
  in a real session;
- what is expected: the bug's file and lines, and a few keywords the finding must mention,
  or nothing, for a clean case.

**Size.** A development set of about 40 bug cases and 20 clean ones, plus a held-out set of
about 30 that prompts are never tuned on. The cases include:

- one-file and multi-file agent-style commits;
- bugs that are only visible through context (a caller, a note, a rule);
- decoys that look wrong but are right;
- prompt-injection attempts.

**Scoring.** A case is found when a delivered finding, from any pass, is in the file, within
3 lines, and mentions a keyword. The runner reports:

- recall;
- false delivered findings per clean commit;
- precision;
- p50 and p90 time per job, with context assembly reported separately;
- calls per job.

Each case runs 3 times with the call cache off, because results vary slightly even at
temperature 0.

**Guarding against overfitting:**
- prompt examples never come from eval cases, and a test checks that;
- tuning uses only the development set;
- real misses found while dogfooding go into the held-out set first;
- the runner can turn off any stage (`--without refutation`, `--passes correctness`), and a
  stage stays only if it beats the single correctness pass at an equal false-finding
  budget.

The runner needs the local model, so it is run by hand, on every prompt change, and never
in tests. Its scoring is unit tested, and the runner is tested end to end against a stub
model server.

## Time

Targets on the default 14B model on an Apple M2 Max, measured by the eval runner, for the
review alone, without context assembly:

- p50 under 90 seconds and p90 under 3 minutes, for a typical 1 to 3-file commit;
- the job's time budget (default 4 minutes) bounds the worst case.

What keeps it there:
- passes after the first read only their own instructions, because the prompt prefix is
  shared;
- refutation is limited to at most 5 findings that could be delivered;
- the whole-change pass runs only for risky or cross-file changes.

When an agent commits faster than reviews finish, the commits it made while a review ran
are reviewed together as one range, so the reviews do not fall behind: one review of a
change seen whole, instead of one review per commit. See
[data-model.md](data-model.md#joining-queued-commits) for which commits are joined.
