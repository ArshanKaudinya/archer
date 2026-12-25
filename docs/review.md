# The review engine

The review engine turns a change and its [context](context.md) into findings an agent can
act on. It asks the model many short, narrow questions rather than one big one: how likely
the change has each kind of defect, what the most suspicious ones are, and whether each claim
is real. Every finding has to quote the diff, its confidence is measured rather than reported
by the model about itself, and only one severe and confident enough is pushed to an agent;
the rest are only listed. This page is about the local model, but for [the hosted
review](#the-hosted-review), which asks one question instead. A check that tries to refute each finding before an agent sees it is
built, and off by default, as its measurement decided. This page is the design.
[architecture.md](architecture.md) shows where the engine sits.

## The pipeline

1. **Triage**, rules only: is there anything to review, and what does the change touch.
2. **Screening**, per call of the plan: one yes or no question for each kind of defect, and
   the answers rank the kinds by suspicion.
3. **Investigation and verification**, for the 3 most suspicious kinds of the call, one kind
   after another: write the one finding of that kind the change most likely has, check that it
   quotes the diff (**grounding**), then ask whether it is real, which gives its confidence.
4. **Merge** the grounded findings of every pass.
5. **Whole-change pass**, for risky or cross-file changes: plan lookups, then answer.
6. **Gate**: severity and confidence decide which findings an agent could be sent; only
   those go on to refutation.
7. **Refutation**, off by default: one call per finding argues the case and has to show
   its work.
8. **Store**: findings, what each pass reported, and what was discarded and why.

The job has a [time budget](#time). The steps run in the order above, and the calls of the
plan riskiest first, so the most valuable work runs first; the screening of the riskiest
call and the investigation and verification of its most suspicious kind always run, unless
its prompt is cut and the smaller calls replacing it are asked within the budget. When the
budget runs out, the steps not yet done are skipped and reported, and the job is done with
the findings it has.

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

A tag never stops a kind of defect from being asked about. It sets the order in which the
calls are asked, through the risk, and decides whether the whole-change pass runs.

**Decision: rules, no model.** The product plan allows a small model here. Rules are
instant, deterministic and testable, and a wrong tag costs little. A model can sit
behind the same `Triage` value later, if the evals show rules are too coarse.

## Kinds of defect

A review looks for 13 kinds of defect. Each belongs to a **pass**, which says when it is
asked about and is stored with its findings:

| Kind | Pass | Category of its findings | Looks for |
| --- | --- | --- | --- |
| `condition` | `correctness` | `logic` | a wrong or inverted condition, comparison, index or bound |
| `value` | `correctness` | `logic` | an empty, zero, null or missing value mishandled |
| `units` | `correctness` | `logic` | wrong units or arithmetic |
| `swallowed` | `correctness` | `error_handling` | an error or partial result ignored, hidden or reported as success |
| `cleanup` | `correctness` | `error_handling` | a resource left open or blocked when something fails |
| `race` | `correctness` | `logic` | shared state used outside its lock, or a check and an update that can interleave |
| `repeat` | `correctness` | `logic` | an action with an effect that a retry or a repeated event does twice |
| `state` | `correctness` | `logic` | a cache key, cursor or stored state that misses something it depends on |
| `contract` | `correctness` | `contract` | a changed meaning that a caller, test, schema or setting shown still relies on |
| `injection` | `security` | `security` | a hostile value that reaches SQL, a shell, a path, a URL or a deserializer |
| `access` | `security` | `security` | an action or record open to someone who should not have it |
| `secret` | `security` | `security` | a secret logged, guessable, or compared in variable time |
| `intent` | `intent` | `intent`, or `rule` | code that contradicts the request, the commit message, a comment, a note or a rule |

A kind is data, not a code path: its description, its pass and its category, in one closed
set in `review/kinds.rs`. When each pass runs is one list in `review/passes.rs`:

| Pass | Runs when |
| --- | --- |
| `correctness` | always |
| `security` | a changed file is neither a test nor prose |
| `intent` | the call reads an intent that says what the change is for, or a scoped note |

**Which changes `security` reviews.** Any file with a changed line that is neither prose
nor a test, by the conventions of `context/test_paths.rs`. That takes in CI workflows,
Dockerfiles and settings files, not only programs, because insecure settings and workflows
that run untrusted input live there. A change to tests or prose alone skips it, and the job
records no skip: there was nothing for it to look at.

**What `intent` reviews against.** A request the user sent the agent, as the transcript
holds it, a commit message or the linked issue, and the scoped notes. The branch name alone
does not run it, because it rarely says anything the code could contradict. A finding of the
kind is a `rule` when its body names the file of a note or of a project rule that the call
read, and an `intent` otherwise.

When every item a pass needs was left out of a call for room, the pass is skipped for that
call and the skip is recorded. A call that no such item applies to is not reviewed by the
pass, and nothing is recorded: there was nothing to check the call against.

**Decision: one question per kind, not one prompt per pass.** Until pipeline version 9 each
pass was one prompt that asked for every defect it could find, with a confidence the model
gave itself. That confidence said little: `qwen2.5-coder:14b` gave no finding, true or false,
less than 0.8. A probability can be compared with what the same question is usually answered,
which turns it into a rank and a measured share, and a question costs one token of output.

## One call of the plan

### Screening

For each kind of the passes that apply, `prompts/screening.md` asks whether the change has
such a defect, as a [yes or no question](#yes-or-no-questions). The model has habits: it says
yes to some kinds far more easily than to others. So the probability `p` of yes is compared
with what that kind is usually answered:

    suspicion = (log_odds(p) - mean of the kind) / standard deviation of the kind
    log_odds(p) = ln((p + 0.0001) / (1 - p + 0.0001))

A suspicion of 0 is the usual answer, and 2 is two standard deviations above it. The means
and deviations are measured, and live in one place, `review/calibration.rs`.

### Investigation

The 3 most suspicious kinds are investigated, the most suspicious first; kinds as suspicious
as each other keep the order of the table. `prompts/investigation.md` asks for exactly one
finding of the kind: the model does not get to say there is none, because verification
decides that. The answer follows `prompts/investigation.schema.json`: `analysis` first, at
most 400 characters, so that the finding follows from what the model worked out, then `path`,
`evidence`, `line_start`, `line_end`, `title`, `body` and `severity`. Nothing uses the
analysis. The model gives no confidence and no category.

The schema bounds the text of an answer, the model server applies the bounds while sampling,
and the review checks each one again on what it reads. The answer cap is 700 tokens: the
longest answer the schema allows takes about 400, so a model stuck repeating itself stops
quickly.

**Decision: 3 kinds.** Each kind investigated costs one long answer. Three is what the
development set was measured with. One glaring defect can look suspicious in several ways and
take all three, so looking further was tried and dropped. Going on to a fifth kind while every
finding was about the same lines took 32 more investigations on 16 development cases and found
nothing new, and it never applied to the 12 commits with two defects each of the `paired` set. Investigating the
fourth and fifth kinds of those 12 anyway found nothing that would be delivered. What loses
their second defect is the verification: see [Results](#results).

**Decision: each kind is investigated once.** Asking three times and trusting what comes back
more than once was tried and dropped. A script outside the suite investigated each kind of 78
commits, the development set and the 12 `paired` commits with the correct change beside the
defect, once as the engine does and twice more at temperature 0.7, and grounded and verified
every answer as usual. The commits hold 56 defects.

- **The model repeats itself, right or wrong.** The three answers of a kind were about the
  same lines for 155 of 202 kinds. The 23 places only a sampled answer reached were all false.
- **Nothing more is noticed that would be delivered.** The first answers noticed 38 of the 56
  defects and all three 41. Of the 3 more, one was the first answer in other words, one got a
  confidence of 0.15, and one the first answer had made too and then lost to its quote, as
  below.
- **How often a place comes back says less than the one confidence.** Of the 115 places a
  first answer reached, 42 are real. The score is how often a real one ranks above a false one:

| Score of a place | Rank | Found and false at 0.5, of 138 places |
| --- | --- | --- |
| the confidence of the first answer, as now | 0.877 | 21 and 4 |
| the mean confidence of its answers | 0.812 | 8 and 1 |
| the highest confidence of its answers | 0.834 | 26 and 12 |
| the share of the 9 answers that are about it | 0.773 | |

Weighing the share together with the confidence, on cases the weights were not fitted to,
changed the rank over all 138 places by 0.00 (95% interval −0.04 to +0.03). Of seven such fits
the best found 26 defects where the confidence alone finds 24, both at 5 false places, with an
interval of −7 to +10. Two more answers per kind add about a minute to a review that takes 44 seconds.
Only temperature 0.7, three answers and the default model were tried.

**Decision: a quote may leave lines out.** Until pipeline version 11 the evidence had to be
consecutive lines of the change. Of the 12 first answers above that failed grounding, 3 quoted
whole lines of one hunk, among the lines they claimed, and left out what is between. One was a real defect, the only one in these 78 commits that asking again recovered.
Such a quote now counts, as the code from its first line to its last: see
[Grounding](data-model.md#grounding). On the development set the 3 answers were verified
instead of dropped, 189 claims against 186: the real defect is delivered at 0.84, and the
other two merged into findings already on those lines. Nothing changed on the 47 commits of
the `paired` set. On the validation set one more claim was verified, and what was delivered
did not change.

### Verification

A finding whose evidence is in the diff the call showed gets one more yes or no question,
from `prompts/verification.md`: another reviewer claims this defect, is it real? The claim is
shown in a `<claim>` block, its path, lines, evidence, title and body, every line escaped and
indented, so that nothing in it can close the block or start a task. Its severity is left
out, because it would sway the model.

**Confidence** is how likely the finding is to be real, from 0 to 1. It is worked out from the
probability `p` that the model answers yes and from the suspicion of the finding's kind in
the same call:

    confidence = 1 / (1 + e^-(1.354 * log_odds(p) + 0.72 * suspicion - 0.322))

rounded to thousandths, with the suspicion held between -3 and 3. The three numbers are a
logistic regression of whether a finding was real, measured, and in `review/calibration.rs` too. So 0.5 means that about half of the
findings like it are real. A finding of the whole-change pass has no suspicion, and counts
as 0.

**Decision: a suspicion counts for at most 3 deviations.** Text in the change can sway a
screening as easily as a verification. Without the limit, a sentence that swayed only the
screening could make up for a verification that said no. With it, a verification answered with
2% is never delivered at the default minimum. Only the confidence is limited: the ranking of
the kinds uses the suspicion as it is.

**An unverified finding is never delivered, nor stored as a finding.** When the model
answers neither yes nor no, its prompt may have been cut, or the time runs out first, the claim goes to `discarded` with
the reason `unverified`.

**Decision: one plain question.** Seven other ways to check a finding were tried on 133
findings of the development set, 41 of them real. The score is how often a real finding ranks
above a false one, where 0.5 is chance. Each was weighed together with the suspicion, on cases
its weights were not fitted to:

| Check | Score |
| --- | --- |
| the question above | 0.915 |
| after the model wrote what goes wrong at those lines without seeing the claim | 0.911 |
| whether that blind opinion and the claim describe the same defect | 0.897 |
| a choice between "right" and "false alarm", in both orders | 0.887 |
| after the model argued both sides | 0.882 |
| after the model traced an input through the code | 0.880 |
| with the code around the lines repeated beside the claim | 0.876 |
| with the title of the claim but not its body | 0.869 |

Adding any of them to the question scored no higher than the question alone, and those that
write something first take seconds more per finding. A lower minimum is no way out either: at
0.25 instead of 0.5, 34 real findings and 16 false ones are delivered instead of 27 and 2.
So a subtle defect that gets 0.2 to 0.3 is more likely a limit of the default model than of
the question. These checks were not tried on another model.

### One prompt prefix

Ollama reuses the longest token prefix a prompt shares with the one before it. Every question
about a call therefore sends the same request up to its last part:

- **System message**, shared by all (`prompts/reviewer.md`): what Archer is, the input
  format, the untrusted input rules, how to use the context, what never to report, and the
  fields of a finding.
- **User message**: the diff and the context items, then the task: a `<task pass="…">` line,
  with `question`, `finding` or `verify`, the prompt, and a `</task>` line. Nothing from the
  repository can start a line of the user message, since context lines and claims are
  indented and diff lines start with a number, so `reviewer.md` tells the model that its task
  starts on the only line beginning `<task pass=`, and that `<task` anywhere else is data.

The task goes at the end of the same user message, not in a third message. When a prompt is
longer than the window, Ollama drops whole messages from the start, but never the last one. A
third message could mean the diff vanishes silently and the model reviews nothing.

To make the reuse happen:
- all questions of one call are asked one after another, before the next call;
- every call of a job uses the same window size (a different `num_ctx` reloads the model);
- `format` (the answer schema) may differ, because Ollama applies it while sampling, not in
  the prompt.

Every call keeps room for the longest task, that of a verification with the longest claim the
schema allows, so that no question overflows when another fits.

**Truncation.** A call is treated as cut, and planned again smaller as in
[context.md](context.md), when the prompt of a screening or an investigation reaches into the
room every prompt leaves free, 1,920 tokens. With two messages, the only one Ollama can drop is the
system message, and the prompt it then reads is still the window less the system prompt. A
test keeps `reviewer.md` under that room, so such a prompt reaches into it too and is caught:
that is why the room is larger than the longest answer needs. A cut call keeps none of its
findings, and every question is asked again on the smaller calls. A verification whose prompt
reaches into the room costs only its claim, dropped as `unverified`: the call was read whole,
and only the claim was too long.

**Failure.**

| What happens | What the job does |
| --- | --- |
| a screening is answered with neither yes nor no | the kind is not investigated; recorded in `passes_not_reviewed` for its pass |
| every screening of the review is answered with neither | the job fails for good, with an error that names the model, since a review without them would read as clean; `archer status` shows it |
| an investigation breaks its schema, or is cut off at the answer cap | asked again once, with seed 1 at temperature 0.3, because at temperature 0 the model repeats itself whatever the seed; after a second invalid answer the kind is recorded in `passes_not_reviewed` for its pass |
| a finding's evidence is not in the diff of the call | dropped, and stored in `discarded` |
| a verification is answered with neither yes nor no, or its prompt may have been cut | dropped, and stored in `discarded` as `unverified` |
| the job's [time budget](#time) leaves no time for a question, or stops one | the pass of every kind left out is recorded as skipped for time on the call's files, and a finding not verified yet is dropped as `unverified` |
| the model server reports no probabilities | the job fails for good, with an error that says to update Ollama; `archer status` shows it |

A pass is counted as not run on a call when one of the kinds it asks about could not be
screened, or when a kind that was to be investigated was not finished. A kind that was
screened and found unsuspicious was reviewed.

**Prompt versions.** Each finding stores the version of the prompts that found it, one number
for screening, investigation and verification, which covers the shared system prompt too. A
test in `review/pins.rs` pins each version next to a hash of all that is sent but the diff and
its context, so a prompt edit without a new version fails it. Another, in
`review/calibration.rs`, pins the hash of the prompts the measured numbers belong to, so a
prompt edit without a new measurement fails too. See [Tuning](#tuning).

## Merge

Merging runs once, after every call and the whole-change pass, on corrected line
numbers, and before anything is stored. Two findings merge when they are in the same file, their line
ranges overlap, and they have the same category or overlapping evidence: one quote contains
the other, or both quote the same whole line of at least 8 characters, with whitespace runs
counted as one space, as the [fingerprint](data-model.md#fingerprint) counts them. Ranges
that only touch, such as lines 40 to 42 and 43 to 45, do not overlap. A finding that merges
with two others joins them into one group. The merged finding:

- covers the union of the line ranges;
- takes the severity, confidence, title, body and evidence, pass and prompt version of one
  claim, never a mix of two. Of the claims that pass the [gate](#gate) on their own, it is
  the most severe, then the most confident; when none passes, it is the most confident, then
  the most severe. The earliest pass (`correctness`, `security`, `intent`, `whole_change`),
  then the earliest lines settle a tie. So a merged finding passes the gate only when one of
  its claims does: with the default minimums, a `high` finding at 0.4 merged with a `low`
  one at 0.95 is not delivered, and one merged with a `medium` one at 0.6 is delivered as
  that `medium` claim;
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
the agent and the repository may have chosen the id. A warning no row covers, such as a style
or formatting rule, is not mentioned. clippy's lint ids do not name their group, so its
correctness lints cannot be told from its style lints, and none is attached.

**Decision: agreement does not raise the confidence.** An analyzer's warning once added 0.1.
The confidence is now a measured share of real findings, and a fixed sum on top of it would
make it a number that was never measured. The model reads the warnings before it answers, so
they already count.

**Fingerprints** no longer include the category. A defect reported as `logic` by one pass
and `security` by another is the same defect, so rejecting it once must suppress both. The
recipe becomes `archer-finding-v2`, and migration 3 recomputes the stored fingerprints.

## Whole-change pass

It runs once per job, after every call of the plan and before the merge.

**When it runs:** the risk is 2 or more, or the change has the `cross_file` tag. A small
change confined to one file skips it.

**What it looks for:**

- changed files that no longer agree with each other;
- what the change should have included: a schema change with no migration, an endpoint with
  no auth check, a config key with no default;
- callers or code outside the diff that the change breaks;
- broken project rules or recorded decisions.

It makes two calls through `format`, so they work with any model and are cached like any
other call, then verifies each finding. Both have the shared system message (`reviewer.md`),
and both user messages start the same way:

- the diff of the whole change, every piece the calls of the plan reviewed, rendered as they
  render it, or as much of it as fits, in diff order. When pieces are left out, a
  `<context source="diff" title="Left out of the diff">` item names their files, the first
  10 of them;
- the scoped notes, the changed symbols, the callers the diff does not show, and the rules,
  packed by the order of [context.md](context.md#fitting-it-into-the-context-window).
  Scoped notes within their quarter of the window are never dropped, as in the
  calls of the plan; the other items are dropped as that order says when they do not fit;
- the findings so far, one line each with its file, lines, category, pass and title, as a
  `past_findings` item titled `Findings of this review so far`.

Its window is the window of the plan's calls at the bytes per token they were planned with,
or, when a prompt was cut, at the stricter ratio that prompt showed. The room is shared out
in this order:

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
   whose title alone is longer is left out. The model returns its `reasoning`, then at most
   5 findings, in the categories `contract`, `logic`, `security` and `rule`. The intent is the
   intent pass's to check: this pass does not read it.
3. **Verification**. Each grounded finding gets the same question as any other
   ([above](#verification)), after the answer's own prompt, lookups included, so that the
   model server reuses it and the model judges the claim with what it was made from.

| Lookup | Returns |
| --- | --- |
| `read_file(path, start, end)` | up to 200 numbered lines of a file in the reviewed commit, each cut to 240 bytes |
| `find_references(name)` | up to 20 places that use a name, from the code index, each with its line |
| `search_notes(query)` | up to 3 notes: those whose scope matches the query as a path, then the notes they link to (the first 200 links), then those found by meaning when the embedding model is configured |
| `line_history(path, start, end)` | up to 5 earlier commits on those lines, leaving out the commits under review |

Every lookup reads what the context's sources read, with the same rules. Files come from the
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
the body names where the counterpart should be. Its findings then merge with the others
and go on to the gate.

The pass never fails a job that can complete without it, but it does not hide a model
server that a later try may reach:

| What happens | What the job does |
| --- | --- |
| a plan or an answer breaks its schema twice, five lookups included | goes on; counted in `passes_not_reviewed` |
| a prompt reaches into the answer's room | goes on; counted in `truncated`; not asked again smaller |
| a finding cannot be verified, for any reason in this table | the finding is dropped, and stored in `discarded` as `unverified` |
| the model server answers with an error that asking again would repeat: an HTTP status other than 429 or 5xx, such as a server that rejects the plan's `oneOf` schema, or an answer it cannot read | goes on; counted in `passes_not_reviewed`, and the call is in `model_calls` as `failed` |
| the model server cannot be reached, breaks the connection, times out, answers 429 or 5xx, or lacks the model | fails, as in any other call, and the job is retried, losing the findings of this try; the run's `model_calls`, the whole-change calls included, are kept as for any failed run |
| the job's [time budget](#time) leaves no time for a call, or stops one | goes on; recorded as skipped for time, and the job's summary says `whole_change` in `out_of_time` |

Each call's prompt version is pinned in `review/pins.rs` with the others. A finding stores the
answer's, which covers its verification; nothing stores the plan's, so it is kept only beside
its hash.

**Decision: plan then answer, not native tool calling.** With `format` set, the model
cannot emit a tool call on that turn. qwen2.5-coder also often writes tool calls as plain
text. Two structured calls are deterministic, cacheable, and work with every model.

**Decision: the lookups read the job's own connection.** The code index and the note
vectors are in the database the call cache already borrows, so the cache lends it to the
lookups between model calls, rather than the review opening a second connection.

`archer context --prompt` cannot show this pass's prompts, because they depend on the
findings so far and on the lookups the model asks for; it shows the calls of the plan only.

## Gate

The gate runs before refutation, so refutation is only spent on findings that could be
delivered. A finding passes it when its severity is at least `delivery.min_severity`
(default `medium`) and its confidence at least `delivery.min_confidence` (default 0.5).
Both are read from the finding as merged, which holds one claim's severity and confidence
(see [Merge](#merge)), so a finding is delivered only when one claim passes on its own. One
function, `Gate::decide`, makes the decision everywhere.
When refutation is on, at most 5 per job go on to it, by severity, then confidence.

A finding that does not pass is stored as `open` with `gate = 'report'`. It shows in
`archer findings`, but is never pushed into an agent's session. `deliver` only sends
findings with `gate = 'deliver'`.

**An unlikely finding is not kept.** One whose confidence, as merged, is under 0.2 is
discarded: each claim in it goes to `discarded` with its confidence and the reason `unlikely`,
and counts as `dropped`. Every review investigates 3 kinds and the model may not answer that
there is no defect, so a sound change leaves up to 3 such claims, which would sit in every
list and count of findings to act on. Of the findings under 0.2, 6 of 58 were real on the
development set and 5 of 37 on the validation set; from 0.2 up to 0.5, 8 of 28 and 3 of 17,
often enough to list. The number is in `review/calibration.rs`.

- The floor applies after merging, so an unlikely claim still joins a likely one about the same
  defect, and no finding that would be delivered is lost.
- **A `delivery.min_confidence` under 0.2 lowers the floor to it.** What you ask to be
  delivered is never discarded, and nothing under your own minimum is kept either.
- Only new findings are held to it. When a later review finds a stored finding again and
  judges it unlikely, the row takes the new confidence and is no longer to be delivered, as
  below. Discarding the claim instead would leave the earlier, higher confidence in force.

A later review that reports the same finding again stores its new severity and confidence
and decides its gate again from them, so a finding raised to `medium`, or to 0.5, becomes
deliverable, unless it is marked dictated (see below). Two findings of one review stored in
one row keep one claim as a [merge](#merge) does: of those that pass the gate on their own, the
most severe, then the most confident; else the most confident, then the most severe, of those
that are not report-only, or of all of them when every one is. The row takes its severity,
confidence and wording, keeping its own lines, and is delivered only when it passes, so a
report-only finding neither hides one the review delivers nor lends it its values. One already
sent to a session stays `deliver` when its severity or confidence drops: the gate decides what is
pushed, and never takes back what was. A repository's `.archer/config.toml` may raise
either minimum but not lower it; a lower one is ignored with a warning (see
[configuration.md](configuration.md)).

**Decision: confidence is gated at 0.5.** The confidence says how likely a finding is to be
real, so the default delivers what is more likely real than not. It is one constant,
`MinConfidence::DEFAULT`. A finding under it, down to 0.2, is stored as report-only: you see
it, and no agent is interrupted by it. Findings stored before pipeline version 10 keep the number the
model gave itself, which was nearly always 0.9 or more and is not comparable.

**Decision: one cut for every commit, not the best few of each.** Delivering the one or two
most confident findings of a commit, down to a lower floor, was replayed on the findings of
the development and paired runs of pipeline version 11 (66 and 47 commits, 44 and 59
defects), leaving severity and the dictated check as they are:

| Delivered | Development: found, false | Paired: found, false |
| --- | --- | --- |
| **0.5 or more** | **22, 1** | **5, 8** |
| 0.3 or more | 25, 11 | 10, 20 |
| 0.2 or more | 30, 20 | 18, 32 |
| the best one, 0.3 or more | 24, 8 | 9, 18 |
| the best one, 0.2 or more | 27, 14 | 15, 23 |
| the best two, 0.2 or more | 30, 19 | 18, 30 |

- There is rarely a few to choose from: 94 of the 113 commits have at most one finding that
  could be delivered.
- Being first in its commit says little: from 0.2 to under 0.5, 15 of 43 first findings are
  real and 6 of 21 later ones.
- Over both sets, the best one at 0.3 or more finds 3 more defects than the best single cut
  that delivers no more false findings (95% interval −2 to +7).
- Any lower cut costs more than it finds: going from 0.5 to 0.2 on the development set finds
  8 more defects and delivers 19 more false findings, 7 of them on commits without a defect.
  Someone who wants that trade lowers `delivery.min_confidence`.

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

**Decision: one input for every finding of a job.** The lookups run after the plan's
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

**Off by default.** On the default model, with the engine before pipeline version 10,
refutation failed the rule it was built under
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
the call whose prompt it reuses, and goes through the call cache like any other.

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

**The answer's cap is 768 tokens,** which leaves the claim and the 40
lines room beside the prompt they reuse. The cap holds by construction: the schema bounds
each field, `failing_input` to 120 characters, `trace` to 320, `preventing_code` to 200 and
`reason` to 120, the model server applies the bounds while sampling, and an answer over
them is invalid. A test pins that the longest answer takes at most three quarters of the cap
at the fewest bytes per token Archer assumes, 1.5, leaving the rest for escapes and spaces.
The prompt asks for brevity too.

**Its prompt version** is pinned beside the others in `review/pins.rs`, next to a hash of
`reviewer.md`, its instructions and its schema, so an edit without a new version fails the
test. No row stores it.

**Decision: no definitions of its own.** The design added the definitions the evidence
calls. The prefix already holds the call's `definitions` and `callers` items, and a lookup
of its own would make the prompt differ from the call's before the task, so the model server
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
model found yes instead of the word. Screening and verification ask such questions. Ollama
is asked for one token at temperature 0, without `format`, and for the 20 most probable
tokens with their logprobs. The probability of yes is the summed probability of every token
that reads `yes`, ignoring case and surrounding space, divided by the same sum for `yes` and
`no` together. An answer in which neither word appears (`Neither`) and a server that reports
no logprobs (`NoLogprobs`) are answers of their own, never a made-up 0.5. A logprob that is
not finite or is above 0 makes the reply unreadable, like any malformed one.

- A question must use the job's window size, because another `num_ctx` reloads the model.
- The reply always ends at its token limit, which here is not a cut answer, so it has no
  stop reason and is never `capped`.
- A server without logprobs is an error the review stops on, as Ollama had none in older
  versions. A review without them would find nothing and look clean.
- A cut prompt is found as [above](#one-prompt-prefix), from the prompt tokens of the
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
  (`screening`, `investigation`, `verification`, `whole_change_plan`, `whole_change` or
  `refutation`), the kind of defect it asked about, the probability of yes it was answered
  with, the chunk (for a refutation, the call whose prompt it reuses; none for the
  whole-change pass and the verification of its findings), the seed, whether the cache
  answered, tokens, the time Ollama reports for loading, reading and writing, and the
  outcome: `answered`, `invalid`, `capped` (cut off at the answer cap), `truncated` (the
  prompt reached into the answer's room), `failed` (a model error) or `out_of_time` (the
  job's [time budget](#time) stopped it), with a short detail when it is not `answered`,
  stored raw and escaped when printed. This is where "the pass did not run" and "the prompt
  was cut" show up. The review collects them as it runs, and the job writes them after the
  model has answered, in the transaction that stores the findings, or, when the review
  fails, in one of their own, since that is when they matter most; if even that fails, the
  engine logs `calls_not_kept`. A job's rows always describe one run: a run that reviews
  replaces the job's `model_calls`, `discarded`, `finding_reports` and `refutations` rows,
  all or nothing; a run that fails writes its `model_calls` only when no run of the job
  ended `done` before, and otherwise leaves every table as it is, its error recorded on the
  job. A job forced again and answered by the cache has rows with `cached = 1`.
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
- `discarded`: each claim that did not become a finding: ungrounded, about a file not in the
  diff, not verified, or judged [unlikely](#gate). Each row keeps the whole claim as the model
  stated it, its pass, kind, location, category, severity, title, body and evidence, and the
  reason; an unlikely one also its confidence, but not its kind. A run
  keeps each distinct candidate once, so the job's `dropped` count
  may exceed its rows. Phase 5's miss diagnosis needs these. An invalid answer has no candidates;
  its `model_calls` row and cached raw text record it.
- `jobs` gains `triage` (JSON: tags, risk, the passes run and skipped, and why) and
  `token_ratio` (the ratio the job planned with).
- `findings` gains `gate` (`deliver` or `report`). Its `severity` and `confidence` are the
  values after merge and refutation; each report keeps the raw ones. A finding refuted
  `not_real` has `gate = 'report'`.

`Pass` gains `security`, `intent`, `whole_change` and `hosted`.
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
- a 95% interval for each of those shares, as wide as one run of the cases allows;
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
- a stage stays only if it earns its time at an equal false-finding budget. The runner can
  turn refutation on (`--with refutation`); it cannot turn off the whole-change pass, so that
  has not been measured on its own.

### Results

The development set, 66 cases with 44 expected defects, one run of each at the defaults,
`qwen2.5-coder:14b`:

| | recall | false per clean | precision | p50 | calls per job |
|---|---|---|---|---|---|
| previous engine, minimum 0.9 | 17/44 (39%) | 3/22 (0.14) | 18/37 (49%) | 51.8 s | not kept |
| **this engine, minimum 0.5** | **22/44 (50%)** | **0/22 (0.00)** | **23/24 (96%)** | **44.0 s** | **19.4** |

**The numbers in `review/calibration.rs` were tuned on these same cases**, so this says how well
they fit, not how well the engine does on code it has not seen. The time is that of the run
before pipeline version 11, which asked the same investigations and got answers as long; on
the run counted here the model server was slower and wrote a token in 56 ms instead of 38.

The two sets nothing was tuned on say that. Each was run once at the defaults with pipeline
version 10, and nothing was changed afterwards because of them. The validation set, run
once more with version 11, gave the same totals:

| | recall | false per clean | precision | p50 | calls per job |
|---|---|---|---|---|---|
| validation, 36 cases, previous engine | 6/24 (25%) | 3/12 (0.25) | 6/13 (46%) | 39.7 s | 3.2 |
| **validation, this engine** | **5/24 (21%)** | **0/12 (0.00)** | **5/7 (71%)** | **45.7 s** | **19.7** |
| held out, 30 cases, previous engine | 8/23 (35%) | 2/7 (0.29) | 8/15 (53%) | 44.8 s | 2.6 |
| **held out, this engine** | **8/23 (35%)** | **0/7 (0.00)** | **8/9 (89%)** | **40.7 s** | **19.2** |

On unseen code the engine finds about as many defects as the previous one, 13 of 47 against 14,
and is wrong far less often: 13 of the 16 findings it delivered were real, against 14 of 28, and
it raised none on the 19 changes without a defect, against 5. The sets are small, so on the
validation set alone `archer-evals compare` calls the difference noise.

The confidence can be read as a share. In groups of rising confidence, on the development run
of pipeline version 10:

| confidence stated | share that were real |
|---|---|
| 0.05 | 0.11 |
| 0.10 | 0.00 |
| 0.16 | 0.17 |
| 0.24 | 0.33 |
| 0.41 | 0.28 |
| 0.72 | 0.94 |
| 0.96 | 1.00 |

The two groups above 0.5 are nearly all real and those under it mostly not, which is why the
default minimum is 0.5.

**A commit with two defects** is much harder, and not because one hides the other. The
`paired` set holds 12 subtle defects, each in up to four commits that differ only in what is
beside it: nothing, the same change written correctly, a decoy, or a plain defect. One run of
each at the defaults, counted in items:

| beside the subtle defect | items | delivered | written up | false findings delivered |
|---|---|---|---|---|
| nothing | 11 | 1 | 2 | 2 |
| the change, correct | 12 | 1 | 4 | 1 |
| a decoy | 12 | 0 | 4 | 4 |
| a plain defect | 12 | 0 | 4 | 1 |

- **Most subtle defects are never noticed, whatever is beside them**: 8 of the 12 were written
  up in no variant.
- **A plain defect beside one hid nothing that could be measured.** The same 4 items were
  written up beside it as beside the correct change, and no row differs from another by more
  than noise. With 1 item delivered beside the correct change, the set could not have shown a
  loss in delivery; in what was written up it could, and showed none.
- **Most of those noticed fail verification.** Outside the one item delivered, the real
  findings had a confidence of 0.21 to 0.39, the range the false ones beside them had, so no
  lower minimum lets them through alone.
- **A decoy was delivered as a defect** in 2 of the 12 commits that hold one, and the plain
  defect itself in 3 of 12.
- Three runs of each commit gave the same findings in all 47, so one run measures this set.

**One prompt, for comparison.** A script outside the suite gave the model each development
commit once, as its message and diff, asked for every defect, and counted each answer as
delivered. It found 18 of the 44 defects against this engine's 22, 13 of them the same, in a
seventh of the time. It also raised a finding on each of the 22 commits without a defect, and
18 of its 90 findings were real, against 23 of 24. Before its gate this engine wrote up 34 of
the 44. What the pipeline adds is being right when it speaks; what it loses, it loses at the
gate. On the `paired` set the one prompt found 1 of the 47 subtle defects.

**The rest of this section was measured with the previous engine**, up to pipeline version 9:
three free-form passes, each finding with a confidence the model gave itself, gated at 0.9. It
is kept for comparison and says nothing about the engine this page describes.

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

### Tuning

`review/calibration.rs` holds every measured number: for each kind, the mean and the standard
deviation of the log odds of yes to its screening question, how many kinds are investigated,
the three numbers of the confidence, and the least confidence a finding is kept at. They belong to one model and one wording of the
prompts, so measure them again after any change to `reviewer.md`, a kind's description, or
the prompt or schema of screening, investigation or verification. A test fails until you do.

1. Run the development set with `--work <folder>`, as
   [evals/README.md](../evals/README.md) says, and open the database it leaves there.
2. Read what each kind was answered, and take the mean and the standard deviation of
   `ln((p + 0.0001) / (1 - p + 0.0001))` for each kind:

   ```sql
   SELECT kind, probability FROM model_calls
   WHERE stage = 'screening' AND outcome = 'answered';
   ```

3. Read each verification with the screening of its kind in the same call, and mark by hand,
   or from the report of the run, which findings were real. Then fit a logistic regression of
   that mark on `log_odds(verified)` and the suspicion of `screened`, held between -3 and 3 as
   the confidence holds it:

   ```sql
   SELECT v.job_id, v.chunk, v.kind, v.probability AS verified,
          (SELECT s.probability FROM model_calls s
           WHERE s.job_id = v.job_id AND s.chunk = v.chunk AND s.kind = v.kind
             AND s.stage = 'screening' AND s.outcome = 'answered' AND s.id < v.id
           ORDER BY s.id DESC LIMIT 1) AS screened
   FROM model_calls v
   WHERE v.stage = 'verification' AND v.outcome = 'answered';
   ```

   A row with no `kind` verified a finding of the whole-change pass, whose suspicion is 0.
4. Look at how many of the least confident findings were real, in the findings of the run and
   among the claims it judged unlikely, to choose the least confidence kept:

   ```sql
   SELECT confidence, path, line_start, title FROM discarded WHERE reason = 'unlikely';
   ```

5. Put the numbers in `review/calibration.rs`, and the hash the failing test prints in
   `MEASURED_WITH`.

A change to these numbers changes what the same commit finds, so raise the pipeline version.

**Known.** `reviewer.md` still describes the free-form findings of the previous engine: it
says to report at most 5, and explains a `confidence` that no answer has any more. The numbers
were measured with those sentences, so they go with the next measurement.

## The hosted review

`model.provider`, unset by default, has a hosted model review in place of the local one: Claude
Sonnet with `"claude"`, or GPT-6 Luna with `"codex"`. The queue, the context, the grounding, the
merge, the gate, the store and the delivery stay as they are; steps 2, 3, 5 and 7 of [the
pipeline](#the-pipeline) become one question.

[`archer reviewer`](commands.md#archer-reviewer) sets it. It is made for one use above all: an
agent of one vendor writes the code, and a model of another looks for its bugs.

**It sends your code to a hosted model,** through the `claude` or `codex` you are already signed
in to, and counts as any other use of it. [Asking a hosted model](#asking-a-hosted-model) says
how. It sends what `archer context` shows for the change: the diff, what it touches, the
commit message, your requests to the agent that made it, notes, past findings and analyzer
warnings. **The model can also read any other file the reviewed commit holds.** Files left out of
a review, such as those in `.archerignore`, are left out of this too, as are files over 1 MiB,
links and everything in `.git`. Only your global config turns it on.

**It reads the project itself.** Most bugs of an agent show only next to code the diff leaves
out. So Archer copies the files of the reviewed commit to a folder of its own, the model searches
and opens them there, and the folder is deleted after the review. It sees the commit, never what
you have changed since, and it can neither run nor change anything.

**One question per call.** It asks for every defect the change introduces, at most 10, in the
[schema](../crates/archer-core/prompts/hosted.schema.json) Archer checks the answer against. For
each, the model must first write down the `trace` of files and lines it followed to the wrong
result, what shows the behaviour is `meant`, if anything does, and how it `happens`. A defect the
model itself calls `contrived` is dropped. The kinds, the screening and the verification exist
because a small model needs narrow questions and the probability of its answers; a hosted one
does not need the first and its program does not give the second. A call is planned for 100,000
tokens, so almost any commit is one call.

**It is made to use little of your plan.** Each step of a hosted model's search sends again all it
has read, so what a review costs is mostly what goes in, times its steps:

- **It is shown the change, not its surroundings:** 10 unchanged lines on each side of a change,
  where the local model gets whole functions, and none of the callers, definitions and tests
  Archer finds. Of the diffs it was sent before, 77% was unchanged lines.
- **What it opens is capped** at 5,000 tokens a step with `codex` and a read with `claude`, and its
  instructions ask it to search first, open only the lines it needs, and stop when no suspicion is
  left.
- **Each change is paid for once.** The end of a turn does not have uncommitted changes reviewed, as
  it does with the local model: they are when they are committed, or when `archer review` asks. A
  review that runs out of time fails at once, since every try would cost as much, and so does one
  whose answer cannot be read. An answer that breaks the schema is not asked for again.

On the same 12 commits, one review each, `codex` read 0.92 million tokens where it had read 1.18
million, 22% less. 11 of 12 reviews of 8 commits that put back a bug found it, and 4 ordinary
commits got no finding. On 2 commits, `claude` cost 32 cents where it had cost 51.

Callers and definitions were still sent in those reviews. Without them, 6 of 8 reviews of 4 of the
commits found the bug, where 7 of 8 had, and each commit's bug was found at least once. They read
about 5% less on average, which is within the spread between two reviews of one commit.

**No other model is asked.** Refutation was measured only on a local model's findings, so it does
not run. Neither do the rules of instruction files and the search for notes by meaning, which ask
Ollama, so a hosted review works without it. Notes that name a changed file or symbol are still
read.

**Confidence.** The model gives none that means anything, so every finding has the share that held
up when findings on ordinary commits of this repository were read against the code:

| Provider | Commits | Findings | Held up | Confidence |
| --- | --- | --- | --- | --- |
| `claude` | 65 | 34 | 28 | 0.8 |
| `codex` | 55 | 6 | 4 | 0.7 |

For `codex` those are the findings of medium severity or higher, which can be pushed, from asking
its program directly with this prompt and the same files, without the rest of Archer's context. One of the
other two was trivial and one was wrong. Before it could read files and had to trace each defect,
5 of its 23 findings on 23 commits held up, and none was pushed. The 0.8 of `claude` is from
before it could read files. Both counts are small, so take them as rough.

**When the program fails,** because it is not signed in, reached a usage limit or timed out, the job
is tried again a few times and then fails, and `archer status` says why. Archer never falls back
to the local model or to the other provider, whose findings are not comparable. Without the
program at all, reviews wait until there is one. A new Claude Code or Codex session starts with a
line that tells you when nothing is being reviewed, and why, because otherwise it would look the
same as commits without bugs.

**Measured** on commits of this repository, one review each, with a built Archer:

| Provider | Commits | Got a finding | Notes |
| --- | --- | --- | --- |
| `codex` | 23 that put back a bug this project had fixed | 22 | 20 name the bug. About 17 would be pushed: the others are of low severity or marked [dictated](#gate) |
| `codex` | 8 ordinary ones | 3 | None would be pushed |
| `claude` | 2 that put back a bug | 2 | Both pushed |
| `claude` | 4 ordinary ones | 2 | 1 of them would be pushed: 3 findings, 2 on the same defect, all true of that commit |

Commits that put back a bug are easier than ones where a bug hides among other work: some also take
out the comment that explained the fix. A free ChatGPT plan ran out during these measurements,
which is why there are not more ordinary commits. They were made before the savings
[above](#the-hosted-review).

**Time and cost.** A review with `codex` took 18 to 42 seconds, and with `claude` half a minute to
three minutes. Reading files costs: the 6 commits above cost 21 cents to $1.12 with `claude`, 32
cents at the median, before the savings, and 6 cents before it read files. `codex` does not say what it
costs, but each review reads tens of thousands of tokens, and **a free ChatGPT plan covers a
limited number of reviews**. Once it is used up, nothing is reviewed until it renews. A commit
refused meanwhile is tried 8 times over about 11 minutes, which costs nothing, then waits as failed.
Once the hosted model answers a later review, it is queued again, for one try each time, up to 4
times.

**Before it could read files**, `archer-evals --provider` gave, with one run of each case:

| Set | Provider | Defects found | False findings | Cases without a defect that got one |
| --- | --- | --- | --- | --- |
| Development | `claude` | 41 of 44 | 9 | 1 of 22 |
| Development | `codex` | 38 of 44 | 12 | 7 of 22 |
| Validation | `claude` | 23 of 24 | 2 | 1 of 12 |
| Validation | `codex` | 23 of 24 | 4 | 4 of 12 |

It has not been run again since. Its cases are small projects of a few files, where there is
little more to read.

**Decision: a hosted model is not asked to check its own findings.** On the development set and 25
ordinary commits, a second question that shows `codex` the findings and has it look for what rules
each out kept 62 of 67, most of the false ones among them. Having it trace each defect while it
can still open the files did what the second question did not.

### Asking a hosted model

Archer holds no key and opens no connection of its own: it runs the provider's program, which you
installed and signed in to. It is looked for on Archer's `PATH`, only outside the repository, and
`codex` also in the ChatGPT app for macOS, which comes with one. Nothing in the prompt can make it
do more than read the folder of files it is given and answer:

- **`claude`** runs in that folder with three tools, which read, search and list files, and without
  settings, hooks, MCP servers or a saved session. It refused to read outside the folder.
- **`codex`** runs in that folder without your settings, rules, hooks, plugins, web search or saved
  session. It reads files with shell commands, which its sandbox lets read only the folder and the
  system's own programs. They see none of your environment. Reading your home folder or `/tmp`,
  writing anywhere and using the network were each tried and refused, with version 0.179.0 on
  macOS; Linux was not tried. A `codex` too old for this sandbox refuses to start rather than run
  without it.

The [request check](#the-request-check) gives no files: its model runs in an empty folder, `claude`
without any tool and `codex` without its shell.

`codex` also sends your own `AGENTS.md` in the Codex folder, if you have one, because it cannot be
told not to. It says nothing about cost, so Archer reports none.

**What the provider keeps is between you and it.** On a free, Plus or Pro ChatGPT plan, OpenAI may
train on what is sent unless you turn off **Improve the model for everyone** under Settings, Data
controls. Do that before you point Archer at code that is not public.

**Two providers, not any model.** Each program needs its own way to be kept from acting, and each
model its own measurement, so a provider is added in code once both are done, and `model.name`
does not choose a hosted model.

## The request check

A review asks whether the code is right. The request check asks another question: did you get
what you asked for, and if not, did anyone tell you? It is off by default. With
`request_check.enabled` on in your global config, it compares each finished turn of a Claude
Code session that made commits with your request, and raises only what the commits do not do
and neither the commit messages nor the agent's last message admits.

**It sends your work to a hosted model,** whichever model reviews: `request_check.provider`
chooses it. Without it, the hosted model that reviews your commits is asked, or Claude when a
local one does. [Asking a hosted
model](#asking-a-hosted-model) says how it is asked. What it sends is listed below; a repository
can never turn it on. The local model was not good enough at it. Choosing the provider that did
not do the work gives you a second opinion on it.

**A turn, not a commit.** Whether you were told is known only once the agent has written its
last message, which comes after its commits. So the check runs when the turn ends, 30 seconds
later, on a thread of its own: no review waits for it. It is made of:

- what you sent in the turn, whole;
- the agent's last message before it, because "yes" or "fix both" means nothing without it;
- the messages and the joint diff, with 3 unchanged lines on each side of a change, of the commits
  that lead to `HEAD` and were made during the turn, with what a review leaves out, such as files `.archerignore` matches, left out;
- the names, never the contents, of those files and of files with uncommitted changes, so that
  a gap they might close is not raised;
- the agent's last message of the turn.

**What counts.** The model must quote your words, or those of the agent's message you agreed to,
and Archer drops a gap whose quote is not there. It counts only if you plainly asked for it, the
diff shows it was not done, nobody said so, and you would send the work back for it. A different
name, an extra limit or a missing test does not count.

**What it cannot check.** Archer says so in `archer gaps`, and asks nothing, when the turn made
a merge or the repository's first commit, or when its requests and changes together are over
400 KiB, since a part of a change cannot show what the whole leaves undone. The model has 3
minutes to answer. A request made in an earlier turn is not seen, so a gap from it is missed.

**It is safe to point at any repository.** The model can do nothing but answer, Archer's own hooks
do not run because of it, and each part of the prompt sits between marks it cannot contain.

**Measured** with `claude`. On 50 large commits of this repository made from written task
briefs, none of them used to tune the question, it raised 19 gaps on 16 commits. Reading each
against the code, 10 were worth knowing, 8 true but small, and 1 had been told. That cost about
27 cents a commit. On 17 turns of the kind people type, such as "fix both", it raised 1, at
about 8 cents a turn. Both were measured with a script that asks the same question. Archer
itself, on 10 turns that partly overlap those, raised none on the 8 it could check, at 2 to 66
cents each, and found the other 2 too large. The gap the script raised has not been confirmed
as real. How many gaps it misses has not been measured.

With `codex`, Archer raised none on 8 such turns and found 4 more too large. On a made-up turn whose
commit leaves out half the request, it raised that gap in 3 of 3 runs, and none in 3 of 3 where the
agent had said so. That shows that it works, not how often it is right.

`archer gaps` lists what it found ([commands.md](commands.md#archer-gaps)), and your next prompt
in the same session brings it to Claude ([agents.md](agents.md#gaps)).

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

- **The riskiest call always gets its essential work.** Its screening, and the investigation
  and verification of its most suspicious kind, are asked whatever the budget says, with the
  model's own time limit. When a prompt of it is cut, the smaller calls that replace it are
  asked within the budget like any other. So a review that is `done` has always done this for
  its riskiest call, even when reading the context used the whole budget, as a first run that
  extracts rules, runs analyzers and indexes may. The true worst case is reading the context,
  plus that work, up to `model.timeout_secs` for each of its answers, plus what is left of the
  budget.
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
- **Out of time.** The steps not yet done are skipped and recorded. A call whose screening
  was not finished records every pass that applies to it as skipped for time, with its files.
  A call that was screened records the passes of the kinds it had no time to investigate or
  verify. Each is recorded once per pass and call of the plan, like a pass skipped for room,
  and the whole-change pass likewise. A finding not verified in time is dropped. A finding
  that would have been refuted is kept at its gate, unrefuted. The job is `done`
  with the findings it has, and not retried. Its summary counts what time cut in
  `out_of_time`, and the engine's line says so, as `out of time: 3 calls cut` (see
  [commands.md](commands.md#archer)).
- **Out of time with no answer is a fault.** A job that asked the model server, ran out of
  time on it and got not one answer from it, a cached answer not counting, has met a stuck
  server, not a slow review: it fails, keeps its calls as any failed run does, and is retried,
  as often as [the queue allows](data-model.md#states) a server that keeps failing. A job that
  asked it nothing, because reading its context took the time and the cache answered the
  essential questions, says nothing about the server: it is `done` with what it has.
- **A later review pays only for the rest.** Every call that was answered is in the
  [call cache](#the-call-cache), so `archer review --force` of the same commit asks the
  model only for the calls not made.

**Decision: ordering calls keeps the pipeline version.** A pipeline version goes up only
when the same commit can get other findings given enough time. With time to spare, a job
asks the same calls, with the same prompts, as before, and grounding, merging and
refutation do not depend on their order, so the version stays.

What keeps it there:
- every question of a call after the first reads only its own task, because the prompt prefix
  is shared, and a yes or no question writes one token;
- only 3 kinds of a call are investigated;
- refutation is off by default, and when on, limited to at most 5 findings that could be
  delivered;
- the whole-change pass runs only for risky or cross-file changes.

When an agent commits faster than reviews finish, the commits it made while a review ran
are reviewed together as one range, so the reviews do not fall behind: one review of a
change seen whole, instead of one review per commit. See
[data-model.md](data-model.md#joining-queued-commits) for which commits are joined.
