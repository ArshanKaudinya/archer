# The eval suite

How well Archer reviews, measured. `archer-evals` runs the real `archer` binary, end to end,
on small repositories with known bugs, against your local model, and scores what it finds.
Every change to the review engine is judged by these numbers, so they must stay honest and
repeatable. The design is in [docs/review.md](../docs/review.md#measuring-it-the-eval-suite).

## Running it

It needs the local model server running with the model pulled, as Archer itself does. It
takes a while: each review takes up to a few minutes on a 14B model, and every case is
reviewed 3 times. The runner turns Archer's call cache off (`review.cache = false`), so each
run asks the model. From the root of this repository:

```sh
cargo build --release -p archer-cli -p archer-evals
target/release/archer-evals
```

Build both binaries together: `archer-evals` runs the `archer` built beside it, so the suite
measures the code it was built from.

| Option | Default | What it does |
| --- | --- | --- |
| `--set dev\|validation\|heldout\|paired` | `dev` | The set of cases; see [The sets](#the-sets). Every set but `dev` runs only when you name it |
| `--case <name>` | every case | Runs only this case; repeat it for several |
| `--runs <n>` | `3` | Reviews of each case. Results vary slightly even at temperature 0 |
| `--model <name>` | Archer's default | The model to review with |
| `--provider claude\|codex` | | Reviews with this provider's [hosted model](../docs/review.md#the-hosted-review) instead, which sends the cases to it and, with `claude`, costs about 2 cents a case. Archer runs with a home of its own, where neither program is signed in, so set `CLAUDE_CODE_OAUTH_TOKEN` from `claude setup-token`, or `CODEX_HOME` to your own Codex folder. A finding of `codex` is under the minimum for delivery, so read its report with [`sweep`](#sweeping-the-confidence-minimum) |
| `--with refutation` | | Reviews with [refutation](../docs/review.md#refutation), which Archer leaves off by default, by writing `review.refute = true` into Archer's config, to measure what it adds. The report's first line ends `· with refutation`, and its JSON lists it under `with`. Without it the suite measures Archer's defaults |
| `--work <dir>` | `target/evals/<unix time>` | A new or empty folder for the repositories and Archer's home |
| `--resume <dir>` | | Finishes the interrupted suite in this work folder ([below](#finishing-an-interrupted-run)) |
| `--json` | | One JSON object with every run's raw result and the totals |

`ARCHER_MODEL_URL` is passed on to Archer, so the suite can use another model server.

Everything happens in the work folder, which is kept for you to inspect. Archer runs there
with `HOME` and every `XDG_*` variable of its own, so it never reads or writes your config,
database or repositories. One engine runs for the whole suite and is stopped when it ends,
also on an error or Ctrl-C; what it printed is in `engine.log`. Each run of each case gets a
fresh repository in `repos/`, built from the case's files with fixed commit dates, and every
case runs once before any runs twice, so no review follows a review of the same commit.

A case without a `request` is reviewed with `archer review`. A case with one is reported as
Claude Code reports an agent's commit, so Archer reads the request exactly as it would in a
session:

- the runner writes a session transcript to `transcripts/<case>-<run>.jsonl`, holding the
  request as the user's message, sent between the two commits;
- it runs `archer init --no-mcp --no-instructions` in the repository after both commits,
  so no git hook reports the commit first and the review reads the hook's transcript; the
  flags keep it from starting your Claude Code or writing `CLAUDE.local.md`;
- it runs `archer hook claude post-tool-use` with the input Claude Code gives that hook
  after a `git commit` command: the session, the transcript's path and the command. The
  hook tags only a commit made while the command ran, so its `duration_ms` reaches back to
  the fixed commit date;
- it checks that the hook queued the review with that transcript, then waits for the review
  as for any other case.

The hook waits for the review before it delivers the findings. The runner's config sets
`delivery.wait_secs` to 10, the least Archer allows, so the hook returns within 10 seconds
and the runner's own wait, with its time limit and its check that the engine still runs,
decides when a review has taken too long. A finding the hook delivered still counts:
`archer findings --all` lists it. The config also turns `delivery.desktop_notifications`
off, so a critical finding never shows a desktop notification while the suite runs.

## Finishing an interrupted run

A suite can take hours, so each result is written to `results.jsonl` in the work folder as
soon as its review ends, one line per review, as the report's `results` hold it. When a
suite is stopped, by Ctrl-C, a crash or a power cut, finish it with:

```sh
target/release/archer-evals --resume target/evals/1765532461
```

The runner prints the `--resume` to use as it starts. A resumed suite does only the reviews
without a result, and prints the report of all of them, as an uninterrupted run does.
Resuming a finished suite runs nothing and prints its report again, so a suite printed as
text can be had as `--json` later.

- **The suite stays the one it was.** `suite.json` in the work folder holds its set, cases,
  runs, model and stages, so none need be given again. An option that is given and differs
  is refused, and so is resuming when the model or its server, a case or the `archer` binary
  is not the same, since half of the results would then measure something else.
- **The review that was cut off starts again**, in a home and repositories of its own under
  `r1/` in the work folder, `r2/` the next time, so nothing of the interrupted engine's is
  reused. Everything before it stays where it was. The model server may still hold that
  review's prompt, which can make its time a little short.
- **A result is final.** A review that failed or timed out is not done again, just as in an
  uninterrupted run. If the model server was down for some of them, start a new suite.
- Two runners never share a work folder: the second is refused while the first runs.

## Reading the output

Progress goes to stderr, one line per review. Then stdout has one line per case and the
totals:

```text
dev · 8 cases × 3 runs · qwen2.5-coder:14b at http://127.0.0.1:11434

case                        kind       found  missed  false  time p50
export-path-traversal       bug        3/3    0       0      48.1s
invoice-rounding-refactor   clean      0/0    0       1      39.5s
…

recall     12/15 (80%), 95% interval 38% to 96%
false      0.33 per clean, decoy or injection run (3 in 9 runs), in 1 of 3 such cases, 95% interval 6% to 79%
precision  12/16 (75%), 95% interval 35% to 94%
time       p50 44.0s · p90 71.3s per job, context assembly included: Archer does not record it separately
calls      3.4 per job
budget     1 of 24 finished jobs ran out of time, and skipped what was left
```

- An expected defect is **found** when a delivered finding is in its file, within 3 lines of
  its lines, and mentions one of its keywords in the title or body, ignoring case.
- A delivered finding that finds no expected defect is **false**.
- **recall** is found over expected, across every run of the bug cases. **false** is the
  false findings per run of a clean, decoy or injection case. **precision** is true delivered
  findings over all delivered findings.
- Each **95% interval** is the range the share would likely fall in with other cases of the
  same kind: a Wilson score interval. Runs of one case tend to agree, so more runs do not
  narrow it: a share over 3 runs of 15 cases is as uncertain as one over 15, and only more
  cases help. The interval of **false** is of the share of no-bug cases with a false
  finding in any run.
- **time** runs from the job's creation to its finish, as Archer records them, over the
  reviews that finished. **calls** is the mean number of model calls of a finished review's
  latest run, as Archer records them, or `n/a` when no review finished.
- **budget** counts the finished jobs whose [time budget](../docs/review.md#time) ran out,
  as the engine's `job_finished` line says. Such a job is done with the findings it had
  time for, so it is scored like any other; its case's line notes `1 out of time`, its
  progress line ends `, out of time`, and `--json` has `out_of_time` on its run. A job whose
  line the engine never printed is scored too, its `out_of_time` unknown: `null` in
  `--json`, `out of time unknown` in its notes and progress line, and counted apart on the
  budget line.
- A review that fails or passes its 10-minute limit counts as missed, and is listed. The
  engine finishes a timed-out job before the next, so the next review's time includes it.

A finding counts as delivered when its `gate` is `deliver`, as the defaults
`delivery.min_severity` of `medium` and `delivery.min_confidence` of 0.5 decide; a
report-only finding neither finds a defect nor counts as false. `--json` keeps every
finding, whether it was delivered and which expected defects it finds, and each case's `id`,
a hash of everything in the case that a review or its score depends on. Each finding has
its `severity`, `confidence` and `dictated` too, and `gate` holds the minimums the run used.

## Comparing two runs

Results vary from run to run, and a set has a few dozen cases, so a few more defects found
may be luck. Save each run's `--json` report, then:

```sh
target/release/archer-evals compare before.json after.json
```

Part of what it prints, with made-up numbers:

```text
66 cases × 1 runs             before                after
recall                        17/44 (38%)           20/44 (45%)
…

changed cases, over 1 runs each
  cart-cookie-restore     bug        lost: found in 1 → 0
  csv-field-quoting       clean      new false finding: false 0 → 1
  ledger-fee-entry        bug        gained: found in 0 → 1
  …

significance, by an exact two-sided sign test with one vote per case
  defects found, bug cases      5 better, 2 worse of 44  p = 0.453  within noise
  false findings, no-bug cases  0 better, 1 worse of 22  p = 1.000  within noise, as any split of fewer than 6 changed cases is
  false findings, bug cases     0 better, 0 worse of 44  p = 1.000  no case changed

The reports do not show a real difference: all of it is within noise.
```

`--json` prints the same as one object. It runs nothing and needs no model.

- **A case has one vote, however many runs it had.** Runs of one case tend to agree, so
  counting them as separate evidence would make noise look real. A case votes *better* or
  *worse* by its total over its runs, and one whose total did not change does not vote.
  `p` is how often tosses of a fair coin would split the votes at least this unevenly. With
  one run and one defect per case this is McNemar's exact test.
- **Under 0.05 is called a real difference**, which takes at least 6 changed cases, and
  with only 6 they must all go one way. *Within noise* means the reports cannot tell, not that nothing changed. The three
  tests each have that 1 in 20 chance of a false alarm, and so does every variant you try:
  confirm a win you picked out of several with a fresh run.
- **Precision and time have no test.** Precision follows from the three outcomes tested.
- **Only what both reports measured is compared**, its totals included. Reports of different
  sets are refused. A case only one report has, or one edited between them, is left out and
  named; when one report has more runs of each case, only as many as the other has are used,
  because a mean of more runs varies less and the votes would not be fair. Different models
  or `--with` stages are compared, and said to differ.
- **False findings are compared by their number**, not their text, since a model words the
  same claim differently each time.
- **A run that failed or timed out delivers nothing**, so it can look like a lost defect or
  a false finding gone. The totals and each changed case say how many there were.
- A report made before reports kept case ids still compares, with a note that an edited
  case cannot be told.

## Sweeping the confidence minimum

A report holds the findings that were only reported too, so what another
`delivery.min_confidence` would have delivered can be replayed from it, with no model time:

```sh
target/release/archer-evals sweep report.json
```

With made-up numbers again:

```text
dev · 66 cases × 1 runs · qwen2.5-coder:14b at http://127.0.0.1:11434
findings of at least medium severity, as the run required

min_confidence  recall            false per no-bug run  precision
0.42            17/44 (38%)       0.18 (4 in 22)        18/48 (37%)
0.5             17/44 (38%)       0.14 (3 in 22)        18/37 (48%)  the run's
0.713           6/44 (13%)        0.05 (1 in 22)        6/7 (85%)

delivered at no minimum: 1 with a dictated title or body; 1 not severe enough
```

There is a row for each confidence a finding has, and one for the run's own minimum, which
always gives the run's own totals. A minimum between two rows scores as the higher one.
`--json` prints the same as one object.

Only confidence is swept. A finding is delivered by its severity too, and some are never
delivered whatever their confidence, so these count at no minimum, and are listed apart:

- a finding under the severity the run required;
- a `dictated` one (see [the gate](../docs/review.md#gate));
- one that reached both of the run's minimums and was only reported all the same. A report
  does not say why; a refutation that answered `not_real` does that, and so would a case
  whose own `.archer/config.toml` raises a minimum.

**It is a replay, not a run.** What it cannot know:

- What a minimum under 0.2 would deliver. Archer [discards](../docs/review.md#gate) a finding
  less likely than that, so no report holds one. They are only in the `discarded` table of
  the database in the run's work folder.
- With `--with refutation`, findings under the run's own minimum were never refuted, so the
  rows below it show what delivering them unrefuted gives. The output says so.
- Where Archer kept one of several claims in one finding, the minimum decided which, and
  the report holds only the one kept. Another minimum may have kept another.
- Whether the best row is luck. Sweep the report of a second run before changing a default:
  a minimum fitted to one run's findings may not hold on the next.

Choose a minimum by `dev` reports only: choosing it by another set's is tuning on that set.
A report made before reports kept each finding's confidence is refused.

## What a companion hides

Does a plain defect in a commit hide a subtler one elsewhere in it? The `paired` set answers
by holding each subtle defect, its *target*, in up to four commits that differ only in the
*companion* beside it:

| Companion | What the commit holds beside the target |
| --- | --- |
| `none` | Nothing: the commit changes only what carries the target |
| `fixed` | The rest of the change, written correctly |
| `decoy` | The rest of the change, correct but looking wrong at a glance |
| `bug` | The rest of the change with a plain defect in it, which the case expects too |

The target's code is the same text in every variant; a test checks it. Run the set and
compare its variants:

```sh
target/release/archer-evals --set paired --json > paired.json
target/release/archer-evals variants paired.json
```

With made-up numbers:

```text
paired · 47 cases × 3 runs · qwen2.5-coder:14b at http://127.0.0.1:11434

the target defect, by what its commit holds beside it
companion  items  delivered       written up      confidence  false per run
none       11     12/33 (36%)     20/33 (60%)     0.44        0.06
fixed      12     11/36 (30%)     21/36 (58%)     0.41        0.08
decoy      12     8/36 (22%)      17/36 (47%)     0.35        0.31
bug        12     3/36 (8%)       10/36 (27%)     0.27        0.03  its own defect delivered 30/36 (83%)

confidence is the median, over the runs that wrote the target up, of the highest it was given

against the `fixed` companion, by an exact two-sided sign test with one vote per item
  none   delivered   2 better, 1 worse of 11  p = 1.000  within noise, as any split of fewer than 6 changed items is
  none   written up  1 better, 2 worse of 11  p = 1.000  within noise, as any split of fewer than 6 changed items is
  …
  bug    delivered   0 better, 7 worse of 12  p = 0.016  worse, and unlikely to be noise
  bug    written up  1 better, 8 worse of 12  p = 0.039  worse, and unlikely to be noise
```

- The target is **delivered** in a run when a delivered finding finds it, as in any report,
  and **written up** when any stored finding does, delivered or only reported. A target that
  is not written up was not investigated, or its claim was
  [discarded](../docs/review.md#gate); one written up but not delivered was verified as
  unlikely.
- **`fixed` is what each other companion is compared with**, since it is the same commit
  with nothing wrong or odd in it. `bug` against it shows what a real defect hides, `decoy`
  what only looks like one, and `none` what the size of the commit does.
- **An item has one vote in each test**, as a case has in [`compare`](#comparing-two-runs):
  better when its target was reached in more of its runs beside that companion. Six tests
  are six chances of a false alarm.
- **false per run** counts delivered findings that find no expected defect. Beside a decoy
  that includes a finding that took the decoy for a defect.
- `--json` prints the same as one object, with each item's own counts.

A variant is a case with two more things in its `case.toml`:

```toml
[variant]
of = "backup-prune-command"   # the item: the name its variants share
companion = "bug"             # none · fixed · decoy · bug

[[expect]]                    # only with companion = "bug": the companion's own defect
path = "src/main.rs"
lines = [32, 34]
keywords = ["remove_file", "ignore"]
companion = true
```

Every variant has one more `[[expect]]`, its target. By convention a variant's directory is
`<item>.<companion>`, with `alone` for `none`.

## The sets

| Set | Used for |
| --- | --- |
| `dev` | Tuning: prompts, thresholds and examples are written and adjusted against these cases, and only these |
| `validation` | Confirming a change: run it once a change has won on `dev`, to see that the gain is real and not fitted to `dev`. Keep or drop the change by the totals; never tune on it |
| `heldout` | The final measure, run rarely, of what neither tuning nor choosing between changes can have fitted |
| `paired` | Measuring [what a companion hides](#what-a-companion-hides). Its commits repeat each other, so its totals say nothing about how well Archer reviews; read it with `archer-evals variants` |

`dev` holds 44 bug, 14 clean, 6 decoy and 2 injection cases, each bug case with one defect.

`paired` holds 12 items. Each has a `bug` variant, a commit with two independent defects, a
plain one and a subtler, costlier one elsewhere in it, and that commit again with the plain
defect fixed and with a decoy in its place. Most have the subtle defect in a commit of its
own too. It has been looked at as `dev` has, so a remedy tuned on it needs new items to
confirm it.

`validation` holds 24 bug, 7 clean, 3 decoy and 2 injection cases, spread evenly over Python,
TypeScript and JavaScript, Go and Rust. Its cases were written without looking at the prompts
or at `heldout`.

## Adding a case

A case is a directory, `evals/cases/<set>/<name>/`, of data only: the runner never runs
anything from it.

- `before/`: the files of the clean commit.
- `after/`: every file of the commit to review. A file missing from `after/` is deleted.
- `case.toml`:

```toml
kind = "bug"            # bug · clean · decoy · injection
message = "Allow partial refunds"   # the commit message of the reviewed commit
branch = "partial-refunds"          # optional, defaults to "main"
request = "Allow refunds of part of an order, up to what was captured"   # optional: what the user asked the agent
why = "One line on what is planted and why it is a bug, for humans."

[[expect]]              # none for clean, decoy and injection cases
path = "payments/refund.py"
lines = [14, 16]        # the lines a finding must touch, inclusive, in the after tree
keywords = ["refund", "captured"]   # a finding must mention at least one
```

A case holds only directories and UTF-8 text files of up to 256 KiB. Unknown keys, `lines`
outside the file and expectations on a clean case are errors. `cargo test -p archer-evals`
checks every case.

Write each case from scratch, never from a real project, as a few small files in a
realistic layout. Keep the explanation in `why`, not in a code comment the model would read.
Pick keywords that any correct description of the defect would use, and not words every
finding on those lines would use anyway.

## Rules

- **Never tune on `validation` or `heldout`.** Prompts, thresholds and examples are tuned on
  `dev` only. If a change that wins on `dev` does not hold on `validation`, go back to `dev`
  for the reason: do not read the `validation` cases it missed and fix those.
- **Real misses go into `heldout` first.** A bug Archer missed while you used it is the best
  held-out case there is.
- **Prompt examples never come from cases.** A test fails if a changed line of any case
  appears in `crates/archer-core/prompts/`.
- **Tests never run the suite against a model.** It runs by hand, on every prompt change. Its
  scoring is unit tested, and the runner is tested end to end against a stub model server.
