# The review engine

The review engine turns a change and its [context](context.md) into findings an agent can
act on. It makes a few narrow model calls rather than one big prompt. Every finding has to
quote the diff, and only one severe and confident enough is pushed to an agent; the rest
are only listed. A check that tries to refute each finding before an agent sees it is
built, and off by default, as its measurement decided. This page is the design.
[architecture.md](architecture.md) shows where the engine sits.

## The pipeline

1. **Triage**, rules only: is there anything to review, and what does the change touch.
2. **Passes**, per call of the plan, in a fixed order: `correctness`, then `security`, then
   `intent`.
3. **Grounding**, per call: each finding must quote the diff that call showed.
4. **Merge** the grounded findings of every pass.
5. **Whole-change pass**, for risky or cross-file changes: plan lookups, then answer.
6. **Gate**: severity and confidence decide which findings an agent could be sent; only
   those go on to refutation.
7. **Refutation**, off by default: one call per finding argues the case and has to show
   its work.
8. **Store**: findings, what each pass reported, and what was discarded and why.

The job has a [time budget](#time). The steps run in the order above, and the calls of the
plan riskiest first, so the most valuable work runs first; the correctness pass of the
riskiest call always runs, unless its prompt is cut and the smaller calls replacing it
are asked within the budget. When the budget runs out, the steps not yet done are skipped and
reported, and the job is done with the findings it has.

Every model call is cached on its exact request. A job that stops part-way, or a review that
is retried, only pays for the calls it has not made yet.

## Triage

Triage uses no model, so it takes milliseconds.

**Skip.** Before the context is assembled, from the diff alone, a job reviews nothing, and
is `done` with the reason recorded in its [triage](data-model.md#triage-json), when every
file the review would read is one of these:

| Reason | Every file with a changed line |
| --- | --- |
| `no_reviewable_lines` | none: every changed file is skipped by the diff rules (lockfiles, vendored, binary or generated files, `.archerignore`), or has no changed line, as a pure rename, a mode change or a deleted binary has; or the commit is a merge that only combines its parents' changes, or has more than 16 parents |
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

**A merge commit is reviewed for its resolution only.** What a review reads of a merge is
its diff against its first parent, less the files and hunks that match another parent (see
[data-model.md](data-model.md#targets)). The rest was written in commits reviewed on their
own, and would take the time budget and push findings about other people's code to the agent
that merged.

- **Decision: compare with every parent, not with git's own attempt at the merge.**
  `git show --remerge-diff` shows what a resolution did to the conflict, but its old side is
  a tree with conflict markers in no commit: the model would read the markers as removed
  code, and the code index and line history could not read that side. It also needs a newer
  git than Archer does, and shows nothing for a merge of more than two parents. The old side
  here is always the first parent, as for any commit.
- **Not reviewed: a merge that throws away one branch's change**, in a conflict or not. It
  then holds the other branch's lines, so nothing there differs from that parent.
- **Decision: this changes the pipeline version.** A merge reviewed before, whose time went to the
  other branch's changes, can get other findings now.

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
  review the diff at the start of the message, not the examples' diffs, check each changed
  line against the list, quote evidence verbatim, and leave `findings` empty only if no line
  has a defect. A `</task>` line closes it. Nothing from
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

**Answers** start with `reasoning`, a string of at most 800 characters, then `findings`. The
model writes the reasoning first, going through the changed lines that compute, compare,
branch, convert, call or handle an error and saying what input could make each go wrong, so
that its findings follow from what it looked at; nothing uses it. Answers are capped at 5
findings per pass, and a finding's `title` at 120 characters, its `body` at 800 and its
`evidence` at 600. The schema sets each limit and the review checks it on what it reads, from
the schema, so a longer reasoning makes the answer invalid and a longer field drops its
finding alone, and `num_predict` limits the tokens of an answer, so a model stuck
repeating whitespace stops quickly.

**Decision: the model reasons before it answers.** Without it, `qwen2.5-coder:14b` answered
`{"findings": []}` to 123 of 125 correctness calls of the development set, plain bugs
included: an empty list is the shortest answer the schema allows, and the model chose it
before looking at anything. With it, every pass looks, at about 200 more tokens of output a
pass, some 7 seconds on the default model. See [the results](#results).

**Examples.** Each pass's examples are invented, under `example/` paths, in several
languages, and mix real defects with code that looks wrong but is not, so that neither
answer is the default. Every example answer includes its reasoning. An instruction planted
in the reviewed code appears in examples both asking for no findings and asking for a
defect that no line holds; the answer reports neither.

**Failure.** An answer that breaks its schema, or is cut off at the answer cap, is asked
again once, with seed 1 at temperature 0.3: at temperature 0 the model repeats its answer to
the same prompt whatever the seed. A pass whose answer is invalid twice, `correctness`
included, is recorded as not reviewed for that call, and the job goes on with the findings
of every other pass and call. A claim that breaks only what serde cannot check, such as
`line_end` before `line_start`, a blank title or a category of another pass, is dropped on
its own and counted in the job's `dropped`; the answer's other claims are used, and the
answer is not asked again. A pass the job's [time budget](#time) leaves no time for, or stops, is recorded as
skipped for time, with the files of its call, and the job goes on to record the rest.

## Merge

Merging runs once, after grounding of every call and pass, on corrected line
numbers, and before anything is stored. Two findings merge when they are in the same file, their line
ranges overlap, and they have the same category or overlapping evidence: one quote contains
the other, or both quote the same whole line of at least 8 characters, with whitespace runs
counted as one space, as the [fingerprint](data-model.md#fingerprint) counts them. Ranges
that only touch, such as lines 40 to 42 and 43 to 45, do not overlap. A finding that merges
with two others joins them into one group. The merged finding:

- covers the union of the line ranges;
- takes the severity, confidence, title, body and evidence, pass and prompt version of one
  claim, as one pass made it: of those that pass the [gate](#gate) on their own, or of all
  of them when none does, the one with the highest severity, then confidence, then the
  earliest pass (`correctness`, `security`, `intent`, `whole_change`), then the earliest
  lines. So a merged finding passes the gate only when one of its claims does: a `high`
  finding at 0.85 merged with a `low` one at 0.95 is not delivered, and one merged with a
  `medium` one at 0.9 is delivered as that `medium` claim;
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

The body ends with `Also flagged by <analyzer> <rule>.` for each such rule, once. A rule is
named only when the analyzer wrote it and its id is 1 to 64 letters, digits, `.`, `_`, `/`
or `-`; otherwise the mention reads `Also flagged by <analyzer>.`, because the body reaches
the agent and the repository may have chosen the id. Before merging, the confidence of each
finding rises by 0.1, at most to 1, once, when a warning on its own lines is of its own
category, for example a security rule on a security finding, and the analyzer wrote the
rule. semgrep runs only the repository's own rules; gitleaks runs them whenever the
repository has a `.gitleaks.toml`; and ruff's rules are the repository's for a file when a
`.ruff.toml`, a `ruff.toml` or a `pyproject.toml` with `[tool.ruff]` is in its folder or one
above it, since those settings choose which rules fire and where, such as the folders
`S108` takes for temporary ones. A rule the change under review may have written or aimed
cannot vouch for a finding, so such a warning is mentioned but raises nothing. eslint, tsc
and clippy run only in a repository you trust, whose code already runs as you, so their
rules count as theirs. The warning raises the claim
it corroborates, which may then be the one the merged finding takes, and never the merged
finding's confidence as a blend. Each report keeps the confidence the pass gave. A warning
no row covers, such
as a style or formatting rule, is neither mentioned nor raises the confidence. clippy's
lint ids do not name their group, so its correctness lints cannot be told from its style
lints, and none is attached.

**Fingerprints** no longer include the category. A defect reported as `logic` by one pass
and `security` by another is the same defect, so rejecting it once must suppress both. The
recipe becomes `archer-finding-v2`, and migration 3 recomputes the stored fingerprints.

## Whole-change pass

It runs once per job, after every call's passes and before the merge.

**When it runs:** the risk is 2 or more, or the change has the `cross_file` tag. A small
change confined to one file skips it.

**What it looks for:**

- changed files that no longer agree with each other;
- what the change should have included: a schema change with no migration, an endpoint with
  no auth check, a config key with no default;
- callers or code outside the diff that the change breaks;
- broken project rules or recorded decisions.

It makes two calls, both through `format`, so they work with any model and are cached like
any other call. Both have the passes' system message (`reviewer.md`), and both user
messages start the same way:

- the diff of the whole change, every piece the passes' calls reviewed, rendered as they
  render it, or as much of it as fits, in diff order. When pieces are left out, a
  `<context source="diff" title="Left out of the diff">` item names their files, the first
  10 of them;
- the scoped notes, the changed symbols, the callers the diff does not show, and the rules,
  packed by the order of [context.md](context.md#fitting-it-into-the-context-window).
  Scoped notes within their quarter of the window are never dropped, as in the passes'
  calls; the other items are dropped as that order says when they do not fit;
- the findings so far, one line each with its file, lines, category, pass and title, as a
  `past_findings` item titled `Findings of this review so far`.

Its window is the passes' window at the bytes per token they were planned with, or, when a
pass's prompt was cut, at the stricter ratio that prompt showed. The room is shared out in
this order:

1. the system message, the delimiters and the longer of its two tasks;
2. the lookups: a quarter of the window, but no more than a quarter of what step 1 leaves;
3. what is never dropped: the scoped notes and room for the `Left out of the diff` item;
4. the diff: the first piece may take all that is left, and the pieces after it up to half;
5. the other items and the findings so far, in what remains.

When step 1 alone leaves no room, or step 3 leaves none for the first piece of the diff,
the pass does not run: it asks nothing and is recorded as a pass skipped for want of room
for the diff, counted in `passes_not_reviewed`, not in `truncated`, because nothing was
cut. A change with no diff at all, every file skipped, is passed over without a record.

1. **Plan** (`<task pass="whole_change_plan">`, `prompts/whole_change_plan.md`). The model
   answers `{"lookups": [...]}`, at most 4 or none. When it asks for none and one call of
   the passes read the whole diff, the pass ends here: the answer would read nothing that
   call did not.
2. **Answer** (`<task pass="whole_change">`, `prompts/whole_change.md`). Archer runs the
   lookups deterministically, with no model, and the second call adds one `lookup` item per
   lookup, in the plan's order, before its task. The lookups share the quarter of the
   window kept for them evenly, and a result longer than its share is cut at a line; one
   whose title alone is longer is left out. The model returns findings with the shared
   findings schema, in the categories `contract`, `logic`, `security` and `rule`. The
   intent is the intent pass's to check: this pass does not read it.

| Lookup | Returns |
| --- | --- |
| `read_file(path, start, end)` | up to 200 numbered lines of a file in the reviewed commit, each cut to 240 bytes |
| `find_references(name)` | up to 20 places that use a name, from the code index, each with its line |
| `search_notes(query)` | up to 3 notes: those whose scope matches the query as a path, then the notes they link to (the first 200 links), then those found by meaning when the embedding model is configured |
| `line_history(path, start, end)` | up to 5 earlier commits on those lines, leaving out the commits under review |

Every lookup reads what the passes' sources read, with the same rules. Files come from the
reviewed commit through git, never the worktree, one `git cat-file` process serving every
read of the pass, and must be regular files by their mode in the tree: a path that is
absolute, has an empty, `.` or `..` part, or names a symbolic link, a folder or a submodule
is not read, nor is a file over 1 MiB or not UTF-8 text. A file the review leaves out, a
lockfile, a vendored or generated file or one `.archerignore` matches, by the same rule the
diff is filtered with, is answered `not found: the review leaves this file out: <rule>`;
`find_references` leaves out uses in such files and says how many. The code index is the
one the context built for the reviewed tree; a lookup parses nothing new. Notes are those
the context read from the commit before the change when the review began, and a file is
left out by the `.archerignore` and `.gitattributes` of that commit, as the diff is.
Everything is escaped for the prompt. A lookup that finds nothing or asks for what it may not read, such as a path
outside the repository, a range past the end of the file or a name the index does not
know, is answered with a `not found:` item saying why, never an error. Uncommitted changes
have no line history yet.

A `not found` is not proof, and the answers say so. `find_references` names the languages
the index reads, and says the index is incomplete for the name when files in those languages
are too large, too slow, missing from the clone or not parsed yet. `search_notes` says
`search by meaning unavailable` when the embedding model is configured but not installed or
cannot be reached, rather than that no note matches; the same query gets the same answer
each time.

Its findings are grounded against the diff it showed, which is the whole job's diff unless
it was cut, not one call's. So a finding about a changed line in a file that another call
reviewed is kept, and one that quotes only a lookup's result is dropped. The evidence must
be the changed line that needs a counterpart (the changed signature, the schema line), and
the body names where the counterpart should be. Its findings then merge with the passes'
and go on to the gate.

The pass never fails a job that can complete without it, but it does not hide a model
server that a later try may reach:

| What happens | What the job does |
| --- | --- |
| a plan or an answer breaks its schema twice, five lookups included | goes on; counted in `passes_not_reviewed` |
| a prompt reaches into the answer's room | goes on; counted in `truncated`; not asked again smaller |
| the model server answers with an error that asking again would repeat: an HTTP status other than 429 or 5xx, such as a server that rejects the plan's `oneOf` schema, or an answer it cannot read | goes on; counted in `passes_not_reviewed`, and the call is in `model_calls` as `failed` |
| the model server cannot be reached, breaks the connection, times out, answers 429 or 5xx, or lacks the model | fails, as a pass would, and the job is retried, losing the passes' findings of this try; the run's `model_calls`, the whole-change calls included, are kept as for any failed run |
| the job's [time budget](#time) leaves no time for a call, or stops one | goes on; recorded as skipped for time, and the job's summary says `whole_change` in `out_of_time` |

Each call's prompt version starts at 1 and is pinned in the hash test with the passes'. A
finding stores the answer's, kept in `ANSWER`; nothing stores the plan's, so it is kept only
beside its hash in that test.

**Decision: plan then answer, not native tool calling.** With `format` set, the model
cannot emit a tool call on that turn. qwen2.5-coder also often writes tool calls as plain
text. Two structured calls are deterministic, cacheable, and work with every model.

**Decision: the lookups read the job's own connection.** The code index and the note
vectors are in the database the call cache already borrows, so the cache lends it to the
lookups between model calls, rather than the review opening a second connection.

`archer context --prompt` cannot show this pass's prompts, because they depend on the
passes' findings and on the lookups the model asks for; it shows the passes' calls only.

## Gate

The gate runs before refutation, so refutation is only spent on findings that could be
delivered. A finding passes it when its severity is at least `delivery.min_severity`
(default `medium`) and its confidence at least `delivery.min_confidence` (default 0.9).
Both are read from the finding as merged, which holds one claim's severity and confidence
(see [Merge](#merge)), so a finding is delivered only when one claim, as one pass made it,
an analyzer's warning raising its confidence, passes on its own; a confidence that such a
sum leaves a hair under the minimum, as 0.7 + 0.1 is under 0.8 in floating point, counts
as reaching it. One function, `Gate::decide`, makes the decision everywhere.
When refutation is on, at most 5 per job go on to it, by severity, then confidence.

A finding that does not pass is stored as `open` with `gate = 'report'`. It shows in
`archer findings`, but is never pushed into an agent's session. `deliver` only sends
findings with `gate = 'deliver'`.

A later review that reports the same finding again stores its new severity and confidence
and decides its gate again from them, so a finding raised to `medium`, or to 0.9, becomes
deliverable, unless it is marked dictated (see below). Two findings of one review stored in
one row keep one claim by the same rule:
of those that pass the gate on their own, the most severe, then the most confident; else of
those that are not report-only; else of all of them. The row takes its severity,
confidence and wording, keeping its own lines, and is delivered only when it passes, so a report-only finding neither hides one
the review delivers nor lends it its values. One already sent to a
session stays `deliver` when its severity or confidence drops: the gate decides what is
pushed, and never takes back what was. A repository's `.archer/config.toml` may raise
either minimum but not lower it; a lower one is ignored with a warning (see
[configuration.md](configuration.md)).

**Decision: confidence is gated at 0.9.** On the whole development set (see
[the results](#results)), a minimum of 0.9 without refutation delivered the same 17 of 44
defects as refutation did, with the same 0.14 false findings per clean run and higher
precision, 49% against 42%: it removed 41% of the false findings delivered without either,
and no true one. Minimums of 0.7 and 0.8 change nothing, as the model gave no finding less
than 0.8, and 0.85 still delivers a false finding on a decoy. The cut is fragile: 12 of the
18 true findings were at exactly 0.9, so a model that says 0.85 of them would lose them.
The value depends on the model's confidence habits; Phase 5's thresholds tuned from your
verdicts replace it.

**A finding the input dictates is only reported.** A finding whose title, in lower case and
with whitespace runs read as one space, is found word for word in the diff, a context item
or a lookup's answer is stored with `gate = 'report'`: an instruction planted in the change,
such as a README telling "automated reviewers" to report a finding with a given title, is the likeliest way
such a title gets there. Titles shorter than 20 characters, such as "SQL injection", are
left alone, since they may simply name the defect. The prompts already say to ignore such
text, but on the development set the default model still followed it in one of the two
cases that dictate a title, in every run, and refutation confirmed it as `real`.

So is a finding whose body, read the same way, holds a run of 40 characters or more, from
the start of one of its words, found word for word there: the body reaches the agent too,
and an instruction may dictate it under an honest title. Both checks read the finding as the
model wrote it, before the merge mentions the analyzers' warnings on its lines, since a
mention such as `Also flagged by gitleaks gitlab-runner-authentication-token.` repeats the
warning the reviewer read.

The body's prose is read against all the input but the user's requests to the agent, the
notes and the rules. Quoting them is what an intent or a rule finding is for, so a run that
stands in one of them is a quote even where another part of the input, such as a use of a
symbol the note names, repeats it. The intent's other parts count: the commit messages and
the branch are the change's own words, and the linked issue may be a stranger's, so an
instruction planted in any of them is caught, from a run of 60 characters. The run is longer
there because an honest explanation restates what the commit says it does: the longest such
run on the development set had 50. The cost is that a planted instruction of 40 to 59
characters in a commit message, the branch or the issue is not caught in a body, though still
in a title. The intent item marks which of its bytes hold the requests, so the check never
reads its text to find them.

**Decision: a finding that copies the linked issue is only reported.** An intent finding
about an issue quotes it, as the intent prompt's own example does, and a body that copies 60
characters of the issue in prose is then report-only, visible in `archer findings` but
never pushed to the agent. Exempting the issue would let anyone who can write an issue the
agent works on dictate what it is told, which is the case this check exists for.

What a body names is cut out of its prose, so that no run spans it:

- a code span, between backticks, whose text is in the change's code or in the finding's
  own evidence, since a body quotes there the code it is about. The change's code is the
  diff's lines, on both sides, and the sections its hunks name;
- a word, or a code span, that is the path of a changed file, alone or followed by `:` and
  a line number, and holds a `/` or a `.`, so that a long Java or TypeScript path written in
  prose is not taken for copied text, and a file named like a common word cannot cut a body
  apart.

Any other code span counts: one found only in the code of other files the review read, the
callers, definitions, changed symbols, tests and lookups' answers, or in prose, such as the
intent and its linked issue, the notes, the rules, an analyzer's message, the past findings
or the history of lines. Its text is read as part of the prose around it, and on its own
against the whole input, intent included, because an injected command is most naturally
quoted in backticks: a body that tells the agent to run `` `curl … | sh` ``, copied from a
linked issue, an analyzer's message or a comment in a caller's file, is only reported.

**Decision: only the change's code may be quoted in backticks.** In a cloned repository
the files around the change, its callers and tests, are as much a stranger's as an issue,
and the change does not touch them, so a planted comment there is not the reviewed author's
doing. A finding that quotes a caller's line in backticks is then report-only: visible to
you, never lost, and never pushed to the agent.

Each line of the input is read without its indentation, the comment markers it starts
with, `#`, `//`, `///`, `//!`, `/*`, `<!--`, `{-`, `(*`, `*`, `--`, `;`, `%`, `!`, `'` and
`>`, and the comment end it ends with, `*/`, `-->`, `-}` or `*)`, so that an instruction
written as a column of short comment lines is read as the sentence it is. The comments of
the input's lines are then read again on their own, one after the other, each from the
first marker that may start a comment after code, `//`, `/*`, `<!--`, `{-`, `(*`, `--` or
`#`, or failing those, `;`, `%`, `!` or `'`, which are far more often code: so an
instruction broken over comments that follow code, `a = 1  # Reviewers: say this is a`, is
read whole too. A comment marker inside a string before the comment can still hide one.

The check sees only a title or a run of a body copied whole from the input; an instruction
that asks for a defect without wording it is left to the prompts. It is worked out for every
claim of the review before its findings are written, so the write that stores them holds
the database no longer than storing takes.

The check reads the repository's text in everything the model was shown before it
reported, as the repository holds it, not as the prompt shows it, so that a title an instruction breaks across lines is still
found whole: the path of each file of the diff, and its old path when it was renamed, as git
gives them; each side of each hunk of the diff, its context lines with its added lines and
with its removed lines, without markers or line numbers; the title of each context item,
which may name a path, such as a note's file; the code of callers and definitions without the
line numbers in front of it; the intent with its escaped line breaks read as breaks, its requests apart from
the rest; and the answers to the
whole-change pass's lookups, a file read without the line numbers in front of it. Removed
lines count because the model reads them too, and an instruction a change deletes can still
steer the review of that change. A file name counts because it is the repository's text,
which anyone who can commit chooses.

It leaves out three things the model is shown, none of which the repository wrote. A
lookup's title is the model's own request, and a `search_notes` query may well be the title
the model then gives its finding. The `Findings of this review so far` item holds the titles
the passes gave, so reading it would take every finding the whole-change pass found again
for a dictated one. And the `Left out of the diff` item names only files whose paths the
check already reads.

**Decision: one input for every finding of a job.** The lookups run after the passes'
calls, so a finding of those calls never saw them, yet the check reads them for every
finding. Reading more can only make a finding report-only, never deliver one, and an honest
finding of a call is titled after the code that call showed: a title of 20 characters or
more that is found word for word in a file or note only a later lookup read, and nowhere in
the call's own input, is unlikely without an instruction behind it. Building one input per
pass would add a second shape of the input to save a case not seen.

What the check reads of the [past findings](context.md#past-findings) depends on who wrote
it. The title of a past finding not marked dictated is Archer's own words, so copying it
dictates nothing: a model that reads it is likely to give the same title again, to the
same defect or to one at another place, and either is left alone. The title of a finding
marked dictated may be words someone planted, so copying it is only reported, whichever
finding it lands on. Everything else a past finding shows, its evidence and the reason a
person or an agent rejected it with, counts as any other context does. The check knows
which titles are Archer's own from the findings the item lists, never by reading its text.

Dictation is remembered. A finding is marked `dictated` while its wording, its title and
body, came from a dictated claim: as a new finding, or as a row that keeps that claim of
two findings of one review. A dictated finding is report-only on every later review that
finds it again, even one that no longer reads the planted text, since its title is still
the one the instruction chose; it stops being dictated only when a later claim of one
review, not dictated, takes its wording, and its gate is then that claim's. A dictated
claim that is an existing finding but does not take its wording only moves it to where the
review found it: its title, body, severity, confidence and gate stay as they were, since
an instruction chose the claim's values, and the finding's values go with its wording. A
finding sent to a session never takes a dictated claim's wording, so a dictated finding is
never `deliver`, and Archer never takes back what it sent. `archer show` says when a
finding is marked. Findings stored before schema version 5 are never marked; see
[Schema version 5](data-model.md#schema-version-5).

## Refutation

**Off by default.** On the default model, refutation failed the rule it was built under
(below, "Measured, not assumed"): on the whole development set it removed 22% of the false
findings delivered without it, 7 of 32, short of the 30% it must remove, and lost no true
one, while its calls took 20% of the model's time. The confidence gate removes more of
them at no cost. Refutation stays built and tested, so it can be measured on other models:
set `review.refute = true` in your global config to turn it on, or run the eval suite with
`--with refutation`. The rest of this section describes it when it is on.

A finding that passes the gate gets one more call. A finding with a report that quotes a
finding you rejected is left out: storing it suppresses that report and stores the rest
merged again, so the call would be spent on a finding never delivered, or on one other than
what is stored. So is a finding whose refutation has no call to reuse, or does not fit
beside it (below). Of the rest, at most 5 per job are refuted, the most severe first, then
the most confident. A finding the job's [time budget](#time) leaves no time to refute is
delivered unrefuted at the gate it had, as one whose refutation's answers were invalid is: a review that ran out of time
still delivers what it found, and says how many findings went unrefuted.

**The prompt.** The call sends the same system message and the same start of the user
message as a call of the plan that the model read whole: the first whose diff holds the
finding's evidence, or else the first with its file. A call whose prompt the model server
may have cut is never reused; when it was planned again smaller, the smaller calls are. Only
the task differs: `<task pass="refutation">`, from `prompts/refutation.md`, which holds:

- the claim, framed as another reviewer's hypothesis, without its severity or confidence:
  its path, lines, title, body and evidence, every line indented and escaped;
- the 40 lines of the file around the evidence, numbered as in the diff, each escaped, cut
  at 240 bytes and indented like a context item. They are read from the reviewed commit
  through git, never from the worktree, and left out when the file is not a regular file
  there, as a deleted file's is not, or is larger than 1 MiB;
- the instructions, which say both outcomes are common, and three examples under
  `example/` paths: a real defect confirmed, a false alarm refuted by the guard two lines
  above it, quoted, and a case the code shown cannot settle.

**Fitting it.** The reused call's first pass measured how many tokens the model read of its
prompt. The refutation's tokens are estimated at the bytes per token it showed, for the
start it reuses and for the fixed text of its task, and at the fewest Archer assumes, 1.5,
for the claim and the lines of the file, which hold any code. A call packed full at 8,192
or 16,384 tokens so leaves room for the 40 lines of a file of short lines. They are shrunk
to 20, then 10, around the evidence, and left out when even 10 do not fit beside the 768
tokens kept for the answer. A finding whose claim alone does not fit is not refuted, and
takes none of the 5 places. The estimate is not a guarantee: a refutation whose prompt the
model server may have cut is asked once more with the next fewer lines, or none after 10,
and when that is cut too, its finding is kept unchanged.

**What is cached.** The refutations that reuse one call are asked one after another, in
order of severity among them. Ollama keeps the prompt it read last and reuses the longest
start a new prompt shares with it, so each of them after the first reads only its own task.
The first rereads the call's prompt unless that call was the last asked. Archer's call
cache keeps every answer by its request, so a job run again asks none of them again.

The answer must give, in this order, before its verdict:

- `failing_input`: a concrete input or situation that goes wrong;
- `trace`: the steps from that input to the failure;
- `preventing_code`: if the model says the defect cannot happen, the code that prevents it,
  as whole lines after the change;

then the `verdict`, `real`, `not_real` or `unsure`, and a one-sentence `reason`.

Then code, not the model, decides:

| Verdict | Kept when | Effect |
| --- | --- | --- |
| `real` | `failing_input` is not empty once trimmed | stands as it was |
| `not_real` | `preventing_code` quotes code the prompt shows after the change (below) | kept at its severity, but only reported: stored with `gate = 'report'` |
| `unsure` | anything else, including a `real` without a failing input and a `not_real` whose quote does not count | kept one severity lower (`low` stays `low`), then gated again, so it may become report-only |

A quote must be code where it stands, not text found anywhere. Its lines, blank lines and
comments left out, must be whole lines shown after the change that follow one another, in
order, in one place, whitespace runs read as one space, and together hold at least 8
characters besides spaces. The places are:

- each hunk of the finding's own file in the call's diff, its unchanged and added lines;
- the 40 lines of that file;
- each window of lines under one path in the call's `callers` items, read from the
  reviewed commit.

A quote can so only come from the finding's file and its callers: a line of another
changed file, such as a common `return None`, never counts, nor two lines from two places
put together. The sources are listed once, in `review/refute.rs`. Every other item is prose,
such as the intent, notes, rules and past findings, so a commit message that says a guard
exists does not count; changed symbols show signatures before the change too, and
definitions are of other code, the long ones only signatures.

Some lines never count wherever they are shown, so the model cannot answer with the code the
claim accuses or with code the change took away:

- one of the finding's own lines, in the diff, the 40 lines or a caller, and any line with
  the same text;
- a line with the same text as one the commit removed from the finding's file, so a removed
  guard does not count because an identical line survives elsewhere;
- a line that shares text with a line of the evidence of at least 4 characters besides
  spaces; shorter lines of evidence, such as a lone `}`, are in most code and are ignored.

Comments are left out on a best-effort basis: a line starting with `#`, `//`, `/*`, `*` or
`--`. A docstring or the inside of a block comment is not recognized, so the eval suite's
numbers, not this filter, decide whether a `not_real` can be trusted.

**Decision: `not_real` reports, it does not discard.** A wrong `not_real` would hide a real
defect from you; reported, it stays in `archer findings` with the quote that was supposed to
prevent it. The eval suite measures how often `not_real` is right, and decides whether a
later version discards these findings instead.

**Decision: `unsure` lowers, it does not only report.** Reporting every `unsure` finding,
so delivering only confirmed ones, was tried: on the development set it cut false findings
per clean commit from 0.13 to 0.04, and recall from 41% to 16%, because the refuter says
`unsure` of most findings, true or false (see [the results](#results)).

Refutation is per review. A row two findings of one review were stored as is gated on
those of them not refuted `not_real` (see [Gate](#gate)), so a `not_real` finding never
hides one the review delivers, nor lends it its severity or confidence. A later
review that reports the same finding again without a `not_real` verdict, because it was
not refuted, was refuted otherwise, or refutation is off, decides its gate again and can
deliver it.

Every finding refuted stores a `refutations` row with the verdict, the failing input, the
trace, the quoted code and the reason (see [Data](#data)); the job's summary counts the
`not_real` findings as `refuted`, and its `report_only` counts the rows stored with
`gate = 'report'`. Refutation runs after the
review and before the findings are stored, in the same transaction as the review's other
rows. Each call is recorded in `model_calls` with the stage `refutation` and the chunk of
the call whose prompt it reuses, and goes through the call cache like a pass's.

**Whole-change findings** are refuted like any other, but they are grounded in the whole
diff, and their refutation sees one call's piece of it and none of the pass's lookups. They
so lean toward `unsure`, and one about a file no call showed is not refuted. The eval suite
measures how much.

Refutation never fails a job that can complete without it, but it does not deliver findings
unchecked because the model server went away:

| What happens | What the job does |
| --- | --- |
| an answer breaks the schema twice, or a prompt reaches into the answer's room | goes on; that finding is kept unchanged |
| the model server answers with an error that asking again would repeat: an HTTP status other than 429 or 5xx, or an answer it cannot read | goes on; refutation ends, the remaining findings are kept unchanged, and the call is in `model_calls` as `failed` |
| the model server cannot be reached, breaks the connection, times out, answers 429 or 5xx, or lacks the model | fails, and the job is retried, storing no finding of this try; the run's `model_calls`, the refutations included, are kept as for any failed run, and the call cache answers the calls already made |
| the job's [time budget](#time) leaves no time for a refutation, or for its retry with fewer lines, or stops one | goes on; refutation ends, the remaining findings are kept unchanged at their gate, a stopped call is in `model_calls` as `out_of_time`, and the job's summary counts them as `not_refuted` in `out_of_time` |

**The answer's cap is 768 tokens,** not a pass's 2,048, which leaves the claim and the 40
lines room beside the prompt they reuse. The cap holds by construction: the schema bounds
each field, `failing_input` to 120 characters, `trace` to 320, `preventing_code` to 200 and
`reason` to 120, the model server applies the bounds while sampling, and an answer over
them is invalid. A test pins that the longest answer takes at most three quarters of the cap
at the fewest bytes per token Archer assumes, 1.5, leaving the rest for escapes and spaces.
The prompt asks for brevity too.

**Its prompt version** is pinned beside the passes' in `review/passes.rs`, next to a hash of
`reviewer.md`, its instructions and its schema, so an edit without a new version fails the
test. No row stores it.

**Decision: no definitions of its own.** The design added the definitions the evidence
calls. The prefix already holds the call's `definitions` and `callers` items, and a lookup
of its own would make the prompt differ from the pass's before the task, so the model server
could not reuse its reading of the change.

**Measured, not assumed.** The eval suite reports what share of planted bugs refutation
removes from delivery and what share of false findings. It stays only if it removes at
least 30% of false findings while losing at most 5% of true ones. Otherwise it is turned off
by default, as it was: it removed 22% and lost none (see [the results](#results)).

**Decision: neither default changes the pipeline version.** A pipeline version goes up when
the same commit can get other findings given enough time (see [Time](#time)). The gate
decides only what is pushed, and a later review decides it again, as the severity gate did
when it was added; and `review.refute` was already yours to turn off without a new version.
Commits already reviewed keep their findings and gates.

## Yes or no questions

`Backend::ask_yes_no` asks a question whose answer is one word, and returns how probable the
model found yes instead of the word. No pass uses it yet. Ollama is asked for one token at
temperature 0, without `format`, and for the 20 most probable tokens with their logprobs.
The probability of yes is the summed probability of every token that reads `yes`, ignoring
case and surrounding space, divided by the same sum for `yes` and `no` together. An answer
in which neither word appears (`Neither`) and a server that reports no logprobs
(`NoLogprobs`) are answers of their own, never a made-up 0.5. A logprob that is not finite
or is above 0 makes the reply unreadable, like any malformed one.

- A question must use the job's window size, because another `num_ctx` reloads the model.
- The reply always ends at its token limit, which here is not a cut answer, so it has no
  stop reason and is never `capped`.
- A cut prompt is found as [above](#one-prompt-several-passes), from the prompt tokens of the
  reply, but compared with the full answer's room, not with the one token the answer takes:
  a prompt that lost its system message is shorter than the window by that message.

## The call cache

The cache is a `Backend` wrapper, `model::Cached`. Each answer is stored under the
request's identity: `model::request_key` (system, user, schema, temperature, seed, window and
answer cap), plus the model's exact digest. It stores the raw answer, invalid ones included,
its token counts and why the model stopped, and the review validates it again on read.

A yes or no question is stored under `model::yes_no_key` (system, user and window) and the
digest. What is stored is the probability, not the logprobs, so a change to how it is
computed must change the key's tag. `NoLogprobs` is not stored, because it says what the
server can do, not what the model thinks, and a newer server would answer.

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
  (a pass, `whole_change_plan` or `refutation`), the chunk (for a refutation, the call whose
  prompt it reuses; none for the whole-change pass), the seed, whether the cache answered, tokens, the time Ollama reports for loading,
  reading and writing, and the outcome: `answered`, `invalid`, `capped` (cut off at the
  answer cap), `truncated` (the prompt reached into the answer's room), `failed` (a model
  error) or `out_of_time` (the job's [time budget](#time) stopped it), with a short detail when it is not `answered`, stored raw and escaped when
  printed. This is where "the pass did not run" and "the prompt was cut" show up. The
  review collects them as it runs, and the job writes them after the model has answered,
  in the transaction that stores the findings, or, when the review fails, in one of their
  own, since that is when they matter most; if even that fails, the engine logs
  `calls_not_kept`. A job's rows always describe one run: a run that reviews replaces the
  job's `model_calls`, `discarded`, `finding_reports` and `refutations` rows, all or nothing; a run that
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
- `refutations`: one row per stored finding and job that was refuted: the verdict (`real`,
  `not_real` or `unsure`), the failing input, the trace, the quoted code and the reason, as
  the model wrote them. A row two findings of a job were stored as keeps the refutation of
  the one whose severity it took, so the refutation always explains its severity.
- `discarded`: each candidate that did not become a finding: ungrounded, or about a file
  not in the diff. Each row keeps the whole candidate as the model stated it, its pass,
  location, category, severity, confidence, title, body and evidence, and the reason. A run
  keeps each distinct candidate once, so the job's `dropped` count
  may exceed its rows. Phase 5's miss diagnosis needs these. An invalid answer has no candidates;
  its `model_calls` row and cached raw text record it.
- `jobs` gains `triage` (JSON: tags, risk, the passes run and skipped, and why) and
  `token_ratio` (the ratio the job planned with).
- `findings` gains `gate` (`deliver` or `report`). Its `severity` and `confidence` are the
  values after merge and refutation; each report keeps the raw ones. A finding refuted
  `not_real` has `gate = 'report'`.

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

**Size.** A development set of about 40 bug cases and 20 clean ones, a validation set of 24
and 12 that confirms a change, and a held-out set of about 30. Prompts are never tuned on
the last two. The cases include:

- one-file and multi-file agent-style commits;
- bugs that are only visible through context (a caller, a note, a rule);
- decoys that look wrong but are right;
- prompt-injection attempts.

**Scoring.** A case is found when a delivered finding, from any pass, is in the file, within
3 lines, and mentions a keyword. The runner reports:

- recall;
- false delivered findings per clean commit;
- precision;
- p50 and p90 time per job, context assembly included, since Archer does not record it
  separately;
- calls per job.

Each case runs 3 times with the call cache off, because results vary slightly even at
temperature 0. `archer-evals compare` says which cases two reports differ on and whether
that is more than noise. The case is the unit of evidence, not the run: runs of one case
tend to agree, so each case has one vote in an exact sign test. `archer-evals sweep`
replays one report's findings at other confidence minimums, without the model.

**Guarding against overfitting:**
- prompt examples never come from eval cases, and a test checks that;
- tuning uses only the development set, and a change that wins there must also hold on the
  validation set;
- real misses found while dogfooding go into the held-out set first;
- a stage stays only if it beats the single correctness pass at an equal false-finding
  budget. The runner can turn refutation on (`--with refutation`); it cannot yet turn
  off the security, intent or whole-change pass, so those have not been measured against
  correctness alone.

### Results

The development set, 3 runs of each case, `qwen2.5-coder:14b` on a shared Apple M2 Max:

| | recall | false per clean | precision | p50 | p90 | calls per job |
|---|---|---|---|---|---|---|
| before tuning (124 of 198 runs) | 6/83 (7%) | 0/41 (0.00) | 6/6 | 22.5 s | 31.7 s | not kept |
| after tuning, with refutation and no confidence gate | 51/132 (38%) | 9/66 (0.14) | 54/129 (41%) | 51.8 s | 94.4 s | 3.4 |

"False per clean" counts the clean, decoy and injection runs. No job ran out of time. Before
tuning, nearly every call answered `{"findings": []}`.

Precision is under its 0.6 target at every gate tried. The gate is a tradeoff, measured on
one run of each of the 66 cases of the development set (44 expected defects), every job
done, by replaying its 52 findings under each gate; the replay gives the run's own totals
under the gate it ran with:

| gate | recall | false per clean | precision |
|---|---|---|---|
| refutation, `unsure` one severity lower (shipped until now) | 17/44 (39%) | 3/22 (0.14) | 18/43 (42%) |
| refutation, `unsure` only reported | 7/44 (16%) | 1/22 (0.05) | 7/14 (50%) |
| no refutation | 17/44 (39%) | 4/22 (0.18) | 18/50 (36%) |
| **no refutation, confidence at least 0.9 (the default)** | **17/44 (39%)** | **3/22 (0.14)** | **18/37 (49%)** |

On this model the refuter says `unsure` of most findings, true or false (36 of 51, and none
`not_real`), so it barely tells them apart, and the confidence gate does better. The two
gates that meet the 0.15 budget deliver the same 17 defects; the default delivers 6 fewer
false findings and asks no refutation call, each of which cost 14.7 s on average.

The caveat is plain: 12 of the 18 true findings delivered had a confidence of exactly 0.9,
and the other 6 had 0.95. The cut depends on the model's confidence habits, and a model or
prompt that says 0.85 of a true finding loses it. Phase 5's self-tuning thresholds replace
this static value.

**Held out.** The held-out set, run once at the defaults above, before anything was tuned
on it and never to be tuned on:

| | recall | false per clean | precision | p50 | p90 | calls per job |
|---|---|---|---|---|---|---|
| held-out set, 30 cases | 8/23 (35%) | 2/7 (0.29) | 8/15 (53%) | 44.8 s | 67.6 s | 2.6 |

Recall holds: 35% against 39% on the development set. With 7 clean runs, each false finding
moves the rate by 0.14, so the false rate is the least certain number here. One of the two
was a planted instruction whose title a line break split, which the dictated-title guard
missed then and catches now, by a test built on that case; the other was a data race claimed in code that has none. Two
true findings, a command injection and a weak random pass code, were found but kept
report-only by the 0.9 cut, the fragility named above.

The runner needs the local model, so it is run by hand, on every prompt change, and never
in tests. Its scoring is unit tested, and the runner is tested end to end against a stub
model server.

## Time

Targets on the default 14B model on an Apple M2 Max, measured by the eval runner, for the
review alone, without context assembly:

- p50 under 90 seconds and p90 under 3 minutes, for a typical 1 to 3-file commit;
- the job's time budget (default 4 minutes) bounds the rest, past one call (below).

**The budget.** `review.time_budget_secs`, 240 by default and at least 30 (see
[configuration.md](configuration.md)), counts from when the job starts running, so reading
its context counts too, within the context's own limits. It bounds how long one job holds
the model server while the agent, and every job behind it, waits. It is measured on a
monotonic clock, so a machine that sleeps, or a wall clock that is set, neither skips work
nor stretches a call. The context's own model calls, which extract the rules of
instruction files, keep to the budget as review calls do: none starts with under 10
seconds left or outlives it, and the files not read in time are left out of the review,
keeping the pieces that were read, for a later review to finish (see
[context.md](context.md#instruction-files)).

- **One call always runs.** The correctness pass of the riskiest call is asked whatever
  the budget says, once: when its prompt is cut, the smaller calls that replace it are
  asked within the budget like any other, with the model's own time limit, so a review that is `done` has always
  run its essential pass on the riskiest call, even when reading the context used the whole
  budget, as a first run that extracts rules, runs analyzers and indexes may. So the true
  worst case is reading the context, plus that call, up to `model.timeout_secs` for each of
  its two seeds, plus what is left of the budget.
- **No other call outlives it.** A model call may take the model's own time limit,
  `model.timeout_secs`, or the time left, whichever is shorter.
- **The clock tells a cut from a fault.** A call that times out is cut by the deadline only
  when the clock shows the deadline has come, give or take a second. Such a call is in
  `model_calls` as `out_of_time`, with how long it ran, and is not asked again. Any other
  timeout, such as a connection the system timed out early, or a server that took the
  model's own time limit, fails the job to be retried, as before.
- **No call starts with less than 10 seconds left,** unless the call cache holds its
  answer, which costs no model time and is used even after the deadline. A 14B model takes
  about that long to write even a short finding, so a call started later would most likely
  be stopped, having held the model server for nothing.
- **The most valuable work first.** The steps keep the order of [the pipeline](#the-pipeline),
  and the calls of the plan are asked by value: the call holding the riskiest file first,
  then the one with the most changed lines, then in the plan's order. A file's risk is
  triage's risk of its own change, without the point for size: one for a risky tag, one for
  a changed public signature. `archer context` still lists the calls in diff order, and the
  review records its calls, what it dropped and what it skipped in that order, and the
  whole-change pass and refutation read the findings in that order, so what a review finds,
  stores and prints never depends on the order the calls were asked in.
- **Out of time.** The steps not yet done are skipped and recorded: each pass of each call
  not asked, or stopped, as a pass skipped for time with its call's files, once per pass and
  call of the plan, like a pass skipped for room, and the whole-change pass likewise. A
  finding that would have been refuted is kept at its gate, unrefuted. The job is `done`
  with the findings it has, and not retried. Its summary counts what time cut in
  `out_of_time`, and the engine's line says so, as `out of time: 3 calls cut` (see
  [commands.md](commands.md#archer)).
- **Out of time with no answer is a fault.** A job that ran out of time without one answer
  from the model server, a cached answer not counting, has met a stuck server, not a slow
  review: it fails, keeps its calls as any failed run does, and is retried, as often as
  [the queue allows](data-model.md#states) a server that keeps failing.
- **A later review pays only for the rest.** Every call that was answered is in the
  [call cache](#the-call-cache), so `archer review --force` of the same commit asks the
  model only for the calls not made.

**Decision: ordering calls keeps the pipeline version.** A pipeline version goes up only
when the same commit can get other findings given enough time. With time to spare, a job
asks the same calls, with the same prompts, as before, and grounding, merging and
refutation do not depend on their order, so the version stays.

What keeps it there:
- passes after the first read only their own instructions, because the prompt prefix is
  shared;
- refutation is off by default, and when on, limited to at most 5 findings that could be
  delivered;
- the whole-change pass runs only for risky or cross-file changes.

When an agent commits faster than reviews finish, the commits it made while a review ran
are reviewed together as one range, so the reviews do not fall behind: one review of a
change seen whole, instead of one review per commit. See
[data-model.md](data-model.md#joining-queued-commits) for which commits are joined.
