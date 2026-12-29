# Evaluating an LLM bug-finding reviewer, and what one independent developer can publish (state as of 23 December 2026)

Reading notes for the report writer:

- "Fetched" means the page itself was opened. "Snippet" means the fact comes from a search-result summary only and should be re-checked before it is quoted in anything public.
- Vendor posts are marked "vendor". Treat their rankings as marketing; their methods and dataset descriptions are still useful.
- All confidence intervals and sample sizes for the tool's own numbers (13/47 and so on) were computed for these notes with standard formulas. They sit under "Inferences", not "Cited Findings".

---

## A1. Existing benchmarks and datasets for code-review bug detection (late 2026)

### Takeaway
There is now a crowded field of review benchmarks, and on every one built from real defects the best systems find roughly a quarter to a half of known bugs. A blind recall of 28% with 81% precision from a local 14B model is therefore in the normal range for the task, but it was measured on easy-to-contaminate-free yet synthetic, hand-planted cases, and synthetic bugs are known to be easier than real ones.

### Cited Findings

Academic benchmarks (review-comment or defect-centred)

- **SWR-Bench** (FSE 2026). 1,000 real GitHub PRs from 12 Python projects, balanced: 500 "Change-PRs" and 500 "Clean-PRs", with a repository snapshot per PR. Ground truth is "change-points": reviewer suggestions that led to a later code change (mean 1.90 per Change-PR), extracted by Gemini-2.5-Pro with three consistent runs, SZZ filtering, and manual verification by five graduate students. Matching is an LLM judge (Gemini-2.5-Flash) that checks whether each change-point is "hit"; hit agreement with humans was 89.2–94.9%. Best overall F1 was 19.38% (precision 16.65%, recall 23.18%); best F1 on functional change-points was 26.26%; most tools had precision below 10%. Licence shown as CC BY 4.0. Stated limits: Python only, judge validated on only 100 reports, detections unstable across runs. (Fetched.) — [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1); [FSE 2026 listing](https://conf.researchr.org/details/fse-2026/fse-2026-research-papers/78/SWR-Bench-Assessing-LLM-Performance-in-Real-World-Code-Review-Comment-Generation)
- SWR-Bench's "Multi-Review" strategy (run the reviewer n times, aggregate with one more LLM call) raised Gemini-2.5-Flash F1 to 21.91% and recall to 30.44% at n=10; Qwen-2.5 7B rose to 14.67% F1 and 32B to 16.41% F1. This is the closest published score for small open models on a real-PR review benchmark. (Fetched.) — [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1)
- **CR-Bench / CR-Bench-v2** (Nutanix; ICLR 2026 listing for v1; v2 posted 2 Nov 2026). SWE-Bench issues recast as PR-review tasks with full repository context: 584 instances, of which 174 form CR-Bench-Verified. Each instance has one known defect, the ground-truth fix, and a taxonomy label (category, impact, severity). Metrics: Known-Defect Detection Rate (KDDR) and Usefulness Rate, scored by three independent LLM judges. Across eight review agents on four backbones, the strongest find about one-third of known defects; commercial Gemini Code Assist finds 8.1%. (Abstract page fetched.) — [arXiv 2611.02566](https://arxiv.org/abs/2611.02566); [arXiv 2603.11078](https://arxiv.org/abs/2603.11078)
- A vendor write-up of the first CR-Bench version reports a top KDDR of 40%. (Snippet.) — [Nutanix blog](https://www.nutanix.com/blog/the-state-of-ai-report)
- **SWE-PRBench** (single author, March 2026). 350 PRs with human-annotated ground truth; LLM-judge framework validated at κ = 0.75. Eight frontier models detect only 15–31% of human-flagged issues in the diff-only setting, and all eight get worse as more context is added. (Abstract page fetched.) — [arXiv 2603.26130](https://arxiv.org/abs/2603.26130)
- **Codit-Bench** (1 Dec 2026). 516 bug-finding tasks from 39 repositories, built from real issues and linked PRs; a task passes only if the prediction names exactly the faulty functions and the explanation matches the hidden root cause. Mean pass rate over 11 LLMs is 25.83% (range 12.02–48.06%); the same models score about 50 points higher on fixing than on finding. (Abstract page fetched.) — [arXiv 2612.01110](https://arxiv.org/abs/2612.01110)
- **CodeFuse-CR-Bench** (Ant Group). 601 instances from 70 Python projects, each with PR, issue, commit history and full patch; evaluation mixes rule-based and model-based judgement. (Snippet.) — [arXiv 2509.14856](https://arxiv.org/html/2509.14856v3)
- **ContextCRBench** (ByteDance). 67,910 entries, three tasks: hunk-level quality assessment, line-level defect localisation, line-level comment generation. Finding: textual context helps more than code context. (Snippet.) — [arXiv 2511.07017](https://arxiv.org/html/2511.07017v1)
- **AACR-Bench** (Alibaba, Jan 2026). 200 PRs, 1,505 review comments, 50 repositories, 10 languages; comments tagged by context needed (754 diff-level, 518 file-level, 233 repo-level); "AI-assisted, human expert-verified" labels. (Snippet.) — [arXiv 2601.19494](https://arxiv.org/html/2601.19494)
- "Bigger Isn't Always Better" (April 2026): 150 samples (100 mutation-injected bugs, 50 real bug-fix PRs from eight repositories), five hosted models. Best F1 on real PRs was 0.066 against 0.847 on synthetic samples; F1 was 0.657 for diffs under 10 lines and 0.043 for diffs over 150 lines; all models had near-zero recall on performance bugs. (Abstract page fetched.) — [arXiv 2606.15689](https://arxiv.org/abs/2606.15689)
- A survey accepted at Empirical Software Engineering analysed 104 code-review papers (60 pre-LLM, 44 LLM era) and reports reliance on "misaligned or uncalibrated evaluation metrics" and "limited use of execution-grounded assessment". (Abstract page fetched.) — [arXiv 2602.13377](https://arxiv.org/abs/2602.13377)

Industry and vendor benchmarks (lower reliability)

- **GitHub ReviewBench** (5 Oct 2026, research preview). 219 PRs from 187 public repositories, 19 languages (TypeScript 68, Python 41, C# 25, Go 19, JavaScript 15, other 51). Ground truth pooled from human reviewers, author follow-up commits, static tools and several frontier LLMs, then de-duplicated and validated; independent senior engineers agreed with labels 96.6% of the time. Judge: an LLM grader. Metrics: "grounded" precision/recall/F1 (only gold issues count) and "augmented" (judge also rates unmatched comments); adjustable F-beta; submission through a container image, 25-PR test set for iteration, three final rounds. No licence stated in the post. (Fetched.) — [GitHub blog](https://blog.github.com/ai-and-ml/reviewbench-an-open-benchmark-for-ai-code-review/)
- Critique of ReviewBench by a competing vendor: 2,565 known issues, mostly found by other AI reviewers; 7% high severity and 59% low; unmatched comments do not lower grounded scores, so posting more raises recall cheaply; matching is per file; the high-severity view is only 175 issues across 63 PRs and that vendor's own three rounds varied by about five points; all 219 PRs are public so teams can tune on them. That vendor's default configuration had 24.4% recall on known issues. (Fetched; vendor.) — [Qodo blog](https://www.qodo.ai/blog/how-much-should-a-code-reviewer-say-qodo-on-githubs-reviewbench/)
- **Greptile benchmark** (July 2025; vendor). 50 bugs across 5 repositories in 5 languages (Sentry/Python, Cal.com/TypeScript, Grafana/Go, Keycloak/Java, Discourse/Ruby). Ten real bug-fix PRs per repository were traced back to the introducing commit and the change was re-opened as a fresh PR on clean forks. A catch needs "an explicit line-level PR comment that points to the faulty code and explains the impact". Catch rates: Greptile 82%, Cursor Bugbot 58%, Copilot 52%, CodeRabbit 44%, Graphite 6%. False positives were not scored. PRs are public under one GitHub organisation. (Fetched.) — [Greptile benchmarks](https://www.greptile.com/benchmarks.md)
- **Qodo benchmark** (vendor). 100 real merged PRs with 580 injected issues (compliance violations injected "using an LLM", then 1–3 functional bugs per PR), languages include TypeScript, Python, JavaScript, C, C#, Rust, Swift. LLM judge; a hit needs an accurate description and correct file and line. Vendor's own F1 60.1%. No clean-PR arm; licence not stated. (Fetched.) — [Qodo blog](https://qodo.ai/blog/how-we-built-a-real-world-benchmark-for-ai-code-review)
- **Martian Code Review Bench** (launched Feb 2026, MIT licence). Offline track: 50 PRs from 5 repositories with human-verified golden comments (sources give 136 or 173 golden comments), LLM judge for precision and recall. Online track: whether developers act on bot comments on public PRs. Martian said its offline results diverged from real-world use and made the online metric the headline. A competing vendor notes that the Greptile, Augment and Martian-offline sets share the same 50-PR ancestry. (Snippets.) — [The New Stack](https://thenewstack.io/github-reviewbench-code-review/); [Qodo glossary](https://www.qodo.ai/glossary/what-is-ai-code-review-benchmarks/)
- Martian's paper version, **CodeReviewBench** (20 Nov 2026): 500K+ judged PRs across 18 tools; ground truth is revealed preference ("if a developer acts on a bot's suggestion, we treat it as useful"). (Abstract page fetched.) — [arXiv 2611.26942](https://arxiv.org/abs/2611.26942)
- Figures quoted on a vendor's own page for its Martian results: F1 65.1%, precision 84.3%, recall 53.0%. (Snippet; vendor; not checked against the leaderboard.) — [Greptile vs CodeRabbit page](https://greptile.com/greptile-vs-coderabbit)
- **Kodus open-model benchmark** (11 Dec 2026, updated 21 Dec; vendor). 30 real PRs from the same five repositories, 250 confirmed bugs, one LLM judge that is also a contestant, single run per model. The post itself says confidence intervals on recall are roughly 10–20 points. Small open models listed: a 27B dense model at 18.4% recall and 69.7% precision; a 35B (3B active) model at 24.4% recall and 61.6% precision. Hosted reference points range from 26.4% recall at 83.5% precision to 30.8% recall at 92.8% precision; the top open model reaches 50.8% recall. No 14B model was tested. (Fetched.) — [Kodus on dev.to](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)

Bug datasets that can be turned into review tasks

- Defects4J: about 854 Java bugs from 17 projects; BugsInPy: 493 bugs from 17 Python projects; GitBug-Java: 199 recent Java bugs from 55 repositories; BugSwarm: 1,795 artifacts, with one citation saying 96.4% are unsuitable for repair or localisation studies. (Snippets; counts vary by snapshot.) — [defect dataset survey, arXiv 2504.17977](https://arxiv.org/pdf/2504.17977); [GitBug-Java, arXiv 2402.02961](https://arxiv.org/pdf/2402.02961)
- A single-author study ran two locally deployed models (LLaMA 3.2 and Mistral) zero-shot on 349 BugsInPy bugs at function level with keyword-based scoring and reports 43–45% accuracy, with many "partially correct" answers. (Abstract page fetched.) — [arXiv 2604.23361](https://arxiv.org/abs/2604.23361)
- Rust: Panic4R has 102 real panic bugs with fixes from the 500 most-downloaded crates, built in the Defects4J style; a memory-safety study collected 60 bugs from the RustSec advisory database and the Trophy Case; RustMizan covers 42 memory-safety CVEs yielding 173 compilable variants and is described as contamination-aware. (Snippets.) — [Panic4R, arXiv 2408.03262](https://arxiv.org/pdf/2408.03262); [arXiv 2003.03296](https://arxiv.org/pdf/2003.03296); [RustMizan, arXiv 2607.04729](https://arxiv.org/pdf/2607.04729)
- Vulnerabilities: on PrimeVul, the authors report that larger models and advanced training gave "results akin to random guessing in the most stringent settings"; later papers report paired accuracy for re-run LLM baselines of 8.28–10.57%. (Snippets.) — [PrimeVul, arXiv 2403.18624](https://arxiv.org/abs/2403.18624); [arXiv 2605.09461](https://arxiv.org/pdf/2605.09461)

### Inferences
- The tool's blind numbers (recall about 28%, precision about 81%, no false alarm on 19 clean commits) look respectable beside real-PR results (best recall 23% on SWR-Bench, about one-third on CR-Bench-v2, 15–31% on SWE-PRBench, 18–24% for 27–35B open models on the Kodus set). They are **not comparable**, because the tool's cases are hand-planted and small, and "Bigger Isn't Always Better" shows a 13-fold F1 drop from synthetic to real samples for hosted models.
- The honest framing for any write-up: "on our own planted-bug suite"; and, if possible, one external anchor. The cheapest external anchors are CR-Bench-Verified (174 instances, one known defect each, CC BY 4.0 paper) and SWR-Bench (already has 7B and 32B open-model baselines, and a clean-PR arm).
- The five-repository, 50-PR family (Greptile, Martian offline, Kodus) is over-used and public; it is useful as a sanity check but poor as a headline.
- No benchmark found reports a 14B-class local model; SWR-Bench (7B, 32B) and Kodus (27B, 35B) bracket it.

### Gaps
- "SecBench" and CVEfixes sizes, licences and scores were not retrieved; the name SecBench refers to more than one dataset and was not disambiguated.
- Licences of Greptile's, Qodo's and GitHub's datasets are not stated in the posts read. Licences of Defects4J, BugsInPy, GitBug-Java and BugSwarm were not found in search results.
- Current leaderboard top scores for ReviewBench and Martian were only seen through competing vendors' posts (one says the top row is 83.0 grounded F1 on high-severity issues; another search summary says a 40.1% grounded F1 leads the full set). These conflict in scope and were not reconciled.
- A link for "Rust-SWE-bench" (500 tasks from 34 repositories, per a search summary) could not be tied to a specific verified URL.
- FineCR (arXiv 2612.01019) and MCR-Bench (arXiv 2608.27442) were seen only in search summaries.

---

## A2. Ground-truth construction: planted bugs, real bug-introducing commits, real review comments, and the clean-control problem

### Takeaway
Each source of ground truth fails in a known way: planted bugs are too easy and too local, SZZ-traced "bug-introducing" commits are noisy, and review comments are incomplete. The defensible design is a mix, with the synthetic part used for controlled experiments and a smaller real part used to show the direction holds.

### Cited Findings
- Synthetic is easier than real. In RTL (hardware) review, reviewers missed 28 of 504 real bugs but only 9 of 504 synthetic mutants on the same designs; the authors conclude synthetic benchmarks understate missed-bug risk. (Snippet.) — [RTLReviewBench, arXiv 2611.21678](https://arxiv.org/pdf/2611.21678)
- BigIssue reports that synthetic bugs are easier to detect than real ones. (Snippet.) — [arXiv 2207.10739](https://arxiv.org/pdf/2207.10739)
- For hosted LLM reviewers, best F1 fell from 0.847 on mutation-injected samples to 0.066 on real bug-fix PRs. (Fetched abstract.) — [arXiv 2606.15689](https://arxiv.org/abs/2606.15689)
- Mutants and real faults: in a study of 357 real faults from five Java programs and about 230,000 mutants, a coupling effect existed for 73% of real faults, 17% were not coupled to any mutant, and about 10% needed new or stronger operators. A later study with a stricter definition found only 9.92% of mutants strongly coupled to real faults. (Snippets.) — [Just et al., FSE 2014](https://homes.cs.washington.edu/%7Emernst/pubs/mutation-effectiveness-fse2014.pdf); [Chalmers study](https://research.chalmers.se/en/publication/?id=536348)
- Mutation-based generation "often yield[s] trivial or unrealistic bugs" according to SWE-Synth; synthetic bugs are typically short and single-file according to BugPilot. (Snippets.) — [SWE-Synth, arXiv 2504.14757](https://arxiv.org/pdf/2504.14757); [BugPilot, arXiv 2510.19898](https://arxiv.org/pdf/2510.19898)
- SZZ noise. One study cited in the literature found only 24% of SZZ-identified inducing changes were true positives; an Empirical Software Engineering paper reports F-scores of 0.44–0.77 with true positives not above 63%; up to 44% of changes labelled bug-introducing by the original SZZ are false positives relative to the latest variant. Whitespace, comment and blank-line edits are a common cause. (Snippets; percentages not checked in the originals.) — [arXiv 1911.08938](https://arxiv.org/pdf/1911.08938); [EMSE 2019](https://link.springer.com/10.1007/s10664-019-09781-y); [SZZ developer-informed oracle, arXiv 2102.03300](https://ar5iv.arxiv.org/html/2102.03300)
- Review comments as ground truth are incomplete: ReviewBench's authors add "augmented" metrics because "a fixed golden set can become incomplete as reviewers find new issues". (Fetched.) — [GitHub blog](https://blog.github.com/ai-and-ml/reviewbench-an-open-benchmark-for-ai-code-review/)
- Developer-action ground truth is confounded: labels are "shaped by contextual and organizational factors". (Snippet.) — [arXiv 2604.24525](https://arxiv.org/html/2604.24525v1)
- The clean-control problem appears in multi-vulnerability injection: "valid detections of pre-existing bugs in the original code are incorrectly penalized as False Positives". (Snippet.) — [arXiv 2512.22306](https://arxiv.org/html/2512.22306)
- How others build clean controls: SWR-Bench uses SZZ filtering to drop PRs with later-discovered issues and resamples Clean-PRs to match Change-PR statistics; Qodo selects PRs "merged without reverts or immediate fix commits" and manually adds naturally occurring issues to the ground truth after injection. (Fetched.) — [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1); [Qodo blog](https://qodo.ai/blog/how-we-built-a-real-world-benchmark-for-ai-code-review)
- Pure "known-defect" designs avoid the clean-control problem by scoring only recall on one known defect per instance (CR-Bench's KDDR) and measuring comment usefulness separately. (Fetched abstract.) — [arXiv 2611.02566](https://arxiv.org/abs/2611.02566)

### Inferences
- Hand-written bug-free commits are a stronger clean control than real "clean" commits, because the author knows what is in them. This is a real advantage of the existing suite and worth stating in a write-up. The cost is realism.
- Every false alarm on a clean case should be read by a human before it is counted: some will be true findings about pre-existing code. Report "false alarms after adjudication" and keep the adjudication notes in the artefact.
- A two-tier design fits a solo author: (tier 1) planted cases for controlled manipulations such as "same subtle bug with and without an obvious companion"; (tier 2) 30–60 real bug-introducing changes re-created from fix commits, used only to check that the tier-1 direction holds.
- Planted-bug realism can be improved cheaply by copying the *shape* of real fixes: take a real fix commit, revert it inside a fresh, unrelated feature commit, so the bug arrives with normal surrounding change.

### Gaps
- No study was found that measures the synthetic-versus-real gap for general software code review with small local models; the evidence is from hardware review, bug localisation and hosted models.
- No head-to-head comparison of hand-planted versus LLM-planted versus mutation-tool bugs for review difficulty was found.

---

## A3. Matching findings to ground truth, and which metrics to report

### Takeaway
The field has converged on "hit-style" matching: for each known bug, ask whether any finding names the right place and the right problem, with an LLM judge validated against humans (reported agreement around κ 0.6–0.75, or about 90–95% raw). Report recall per bug, precision per finding, false alarms per clean commit, and cost, each with intervals; treat ranking and calibration numbers as fragile below a few hundred findings.

### Cited Findings
- Hit-style judging matches humans better than free scoring. In SWR-Bench, a judge that checks each ground-truth issue reached Cohen's κ of 52.8–62.0 against human preferences, on par with human–human agreement (56.3–62.6); plain LLM scoring reached only 31.0–44.9. (Snippet.) — [arXiv 2509.01494](https://arxiv.org/pdf/2509.01494)
- In MCR-Bench, hit-judge variants scored 0.67–0.73 quadratic-weighted κ against human hit rates, LLM scoring 0.55–0.60, ROUGE-L 0.21 and BLEU-4 0.27. (Snippet.) — [arXiv 2608.27442](https://arxiv.org/pdf/2608.27442)
- SWE-PRBench validates its judge at κ = 0.75 and cross-checks with a second judge (κ = 0.616). (Fetched abstract and snippet.) — [arXiv 2603.26130](https://arxiv.org/abs/2603.26130)
- The EMSE-accepted survey found that most benchmarks using an LLM judge do not report judge–human correlation and recommends reporting agreement on a held-out calibration set. (Snippet.) — [arXiv 2602.13377](https://arxiv.org/pdf/2602.13377)
- Deterministic first pass used by one comparative study before any LLM judging: normalised file-path match, ±5-line overlap tolerance, and compatible comment type. (Snippet; the paper was not identified with certainty, it appeared alongside arXiv 2606.15689.) — [arXiv 2606.15689](https://arxiv.org/pdf/2606.15689)
- Strict vendor rules: Greptile requires a line-level comment that points at the faulty code and explains impact, and summary-only mentions do not count; Qodo requires an accurate description and the correct file and line. (Fetched.) — [Greptile](https://www.greptile.com/benchmarks.md); [Qodo](https://qodo.ai/blog/how-we-built-a-real-world-benchmark-for-ai-code-review)
- Strictest academic rule found: Codit-Bench passes a task only when the prediction "identifies exactly the faulty functions" and the explanation semantically matches the root cause. (Fetched abstract.) — [arXiv 2612.01110](https://arxiv.org/abs/2612.01110)
- Metric gaming: when unmatched comments do not lower a score, posting more comments raises recall at little cost; per-file matching lets repetition inflate scores. (Fetched; vendor.) — [Qodo on ReviewBench](https://www.qodo.ai/blog/how-much-should-a-code-reviewer-say-qodo-on-githubs-reviewbench/)
- F-beta is used with both leanings: ReviewBench lets beta be adjusted; Martian and Kodus report F2 (recall-weighted). (Fetched / snippet.) — [GitHub blog](https://blog.github.com/ai-and-ml/reviewbench-an-open-benchmark-for-ai-code-review/); [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)
- Cost as a first-class metric: Kodus reports cost per PR and cost per bug found; "Bigger Isn't Always Better" reports cost per review (a 3.2× difference between two models); SWR-Bench reports that judging 1,000 PRs cost about $1.57. (Fetched.) — [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503); [arXiv 2606.15689](https://arxiv.org/abs/2606.15689); [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1)
- Energy on Apple Silicon: there is no RAPL- or NVML-style API; one paper used the `powermetrics` command through a subprocess and integrated power over runtime. Published work reports energy per token or per query, not per coding task. (Snippets.) — [arXiv 2511.07885](https://arxiv.org/html/2511.07885v2); [GreenBench, arXiv 2608.28667](https://arxiv.org/pdf/2608.28667)
- Calibration with small n: the binned ECE estimator is biased, most severely for well-calibrated models; with n = 200 and 15 equal-width bins the estimate scatters widely; equal-mass bins have lower bias than equal-width bins. (Snippet.) — [Roelofs et al., arXiv 2012.08668](https://arxiv.org/pdf/2012.08668)
- Raw yes/no token probabilities are not calibrated by default; a calibration step on the "yes" and "no" logits at the first generation step is proposed and reported to beat temperature scaling in one setting. (Snippet.) — [arXiv 2407.01122](https://arxiv.org/pdf/2407.01122)
- Token-probability scores "depend heavily on how the answer is scored and read out", so method comparisons can be unstable. (Snippet.) — [arXiv 2605.27752](https://arxiv.org/pdf/2605.27752.pdf)
- Diff size is the strongest predictor of review quality in one study (F1 0.657 under 10 lines, 0.043 over 150 lines). (Fetched abstract.) — [arXiv 2606.15689](https://arxiv.org/abs/2606.15689)

### Inferences
- Recommended matching rule for the planted suite: a finding hits a planted bug if (a) it cites a line inside the planted hunk, with a small tolerance, and (b) its stated mechanism matches the planted one. Step (a) is mechanical; step (b) can be an LLM judge **only if** 50–100 judge decisions are hand-labelled and agreement is reported. With about 100 findings in total, hand-labelling everything is feasible and stronger than any judge.
- Report at three levels, because they answer different questions: per planted bug (recall), per finding (precision), per commit ("did the review raise at least one false alarm", and for clean commits "any alarm at all").
- Report "false alarms per clean commit" as a rate with an upper bound, not as "zero".
- Stratify recall by diff size and by bug class; the single strongest confounder in the literature is diff length.
- For ranking verifiers (experiment 2), AUROC is the right headline but also give precision at a fixed recall (for example "precision when keeping 80% of real findings") because that is the operating decision. AUPRC depends on the base rate of real findings, so state the base rate.
- With fewer than about 200 scored findings, do not report ECE to two decimals. Show a 3–5 bin equal-mass reliability table with counts and Wilson intervals per bin, plus the Brier score.
- Time per review and energy per review are differentiators for a local tool: no benchmark found reports joules per review. Wall-clock seconds, tokens generated and `powermetrics`-integrated energy on a named machine would be new, cheap data.

### Gaps
- No source was found that validates AUROC/AUPRC confidence intervals specifically for LLM review findings at n < 100.
- No published per-review energy figure for local code review was found.

---

## A4. Statistics with small samples

### Takeaway
At the current sizes the blind numbers carry intervals of roughly ±13 points on recall and ±18 on precision, "0 of 19" is compatible with a true false-alarm rate up to about 17%, and a 10-point recall gain cannot be detected without roughly 80–230 paired bug cases. Each blind set has given its one honest reading; further use turns it into a development set.

### Cited Findings
- Evaluations should be treated as experiments: report a standard error with every score, use clustered standard errors when items are grouped, and compare two systems through question-level paired differences rather than two separate summary numbers. — [Miller, "Adding Error Bars to Evals", arXiv 2411.00640](https://arxiv.org/abs/2411.00640)
- CLT-based intervals "substantially underestimate uncertainty" on benchmarks with fewer than a few hundred items; simple frequentist and Bayesian alternatives are recommended (ICML 2025 position paper, with a Python library). — [Bowyer et al., arXiv 2503.01747](https://arxiv.org/pdf/2503.01747); [PMLR](https://proceedings.mlr.press/v267/bowyer25a.html)
- A PyPI package implements clustered confidence intervals, paired tests and multiple-comparison correction for LLM evals. (Snippet.) — [errorbars on PyPI](https://pypi.org/project/errorbars/)
- Under-powered comparisons are common in NLP; for several GLUE tasks the test sets are too small for most comparisons with the state of the art to be adequately powered; post-hoc power analysis is discouraged; larger test sets and prospective power analysis are recommended. — [Card et al., EMNLP 2020, arXiv 2010.06595](https://arxiv.org/pdf/2010.06595)
- Temperature 0 with a fixed seed does not give reproducible scores; ten identical agent runs showed substantial min-to-max ranges; batch size, GPU count and GPU version can change outputs. The recommended remedy is several runs and a reported variance. (Snippets.) — [arXiv 2408.04667](https://arxiv.org/html/2408.04667v5); [arXiv 2602.07150](https://arxiv.org/pdf/2602.07150); [arXiv 2506.09501](https://arxiv.org/html/2506.09501v2)
- Review-specific instability: on SWR-Bench, detections were unstable across models and across runs (only 36 and 27 overlapping change-points respectively). (Fetched.) — [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1)
- A single run per model on 30 PRs gives intervals of about 10–20 points on recall, per the benchmark's own authors. (Fetched.) — [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)
- Adaptive reuse: "reusing a holdout set adaptively multiple times can easily lead to overfitting to the holdout set itself". With the reusable-holdout mechanism (access only through a noise-adding, differentially private procedure), the number of permissible adaptive uses "grows roughly as the square of the number of collected data points in the holdout". — [Dwork et al., arXiv 1506.02629](https://arxiv.org/abs/1506.02629); [Google Research blog](https://research.google/blog/the-reusable-holdout-preserving-validity-in-adaptive-data-analysis/)
- Empirical counterweight: on CIFAR-10 and ImageNet, new test sets showed accuracy drops of 3–15% and 11–14%, but the authors attribute the drops to slightly harder images rather than to adaptive overfitting, and relative rankings carried over. Those test sets have 10,000 or more items. — [Recht et al., arXiv 1902.10811](https://arxiv.org/abs/1902.10811)
- Forking paths and pre-registration: without pre-registration researchers end up in "a garden of forking paths"; pre-registration separates exploratory from confirmatory work. A later two-sided discussion lists costs, including a bias toward confirmatory research. — [van Miltenburg et al., arXiv 2103.06944](https://arxiv.org/pdf/2103.06944); [Søgaard et al., arXiv 2302.10086](https://arxiv.org/pdf/2302.10086)
- Registered reports (protocol reviewed before results exist) are run by MSR, SANER, ESEM and ICSME tracks with the Empirical Software Engineering journal. — [MSR 2027 Registered Reports](https://2027.msrconf.org/track/msr-2027-registered-reports); [SANER 2027 Registered Reports](https://conf.researchr.org/track/saner-2027/saner-2027-registered-report-track)

### Inferences
Computed for these notes (Wilson score and Clopper–Pearson exact, 95%):

| Reported number | Point | Wilson 95% | Clopper–Pearson 95% |
|---|---|---|---|
| Planted bugs found, 13 of 47 | 27.7% | 16.9% – 41.8% | 15.6% – 42.6% |
| Findings real, 13 of 16 | 81.3% | 57.0% – 93.4% | 54.4% – 96.0% |
| Clean commits with a false alarm, 0 of 19 | 0% | 0% – 16.8% | 0% – 17.6% |
| Subtle bug found beside an obvious one, 3 of 24 | 12.5% | 4.3% – 31.0% | 2.7% – 32.4% |

- "Rule of three" check for 0 of 19: upper bound about 3/19 = 15.8%. The honest sentence is "no false alarm in 19 clean commits; the true rate is probably below about 17%".
- Findings are clustered inside commits, so the precision interval above is optimistic. Use a bootstrap that resamples commits, not findings.
- Sample size for a recall gain from 28% to 38% at 80% power, two-sided α = 0.05:
  - Two independent sets (unpaired): about 346 bugs per arm.
  - Same cases, both pipelines (paired, McNemar): depends on how often the two pipelines disagree. About 76 bugs if 10% of cases are discordant, 115 at 15%, 155 at 20%, 233 at 30%.
  - With the 47 blind bugs that exist, a paired test can only detect gains of roughly 20 points (needs 37–56 cases depending on discordance).
- Exact McNemar has a hard floor: if every disagreement goes one way, at least 6 discordant cases are needed for p < 0.05 (two-sided p = 0.031 at 6-0; 0.0625 at 5-0).
- Interval half-width for a recall near 30%: about ±13 points at n = 47, ±9 at 100, ±6 at 200, ±4.5 at 400.
- AUROC of 0.92 (Hanley–McNeil approximation): standard error about 0.07 with 13 real and 3 false findings, 0.037 with 30 and 30, 0.029 with 50 and 50, 0.02 with 100 and 100. Claiming "seven methods are no better than one yes/no question" needs paired AUC differences with a bootstrap over commits, and enough findings that a difference of 0.05 could have been seen: on the order of 100 real and 100 false findings.
- Preferred tests: Wilson or Clopper–Pearson for single proportions; exact McNemar or a paired permutation test for two pipelines on the same cases; paired bootstrap (resampling commits) for precision, F-beta and AUROC differences; Holm correction when several variants are compared with one baseline.
- Variance from the model: run each configuration at least 3–5 times even at temperature 0 and report the spread per case ("found in k of 5 runs"). A mixed view (case-level bootstrap nested with run-level resampling) separates "which cases" variance from "which run" variance.
- Holdout reuse, practical reading: the theory says a 30–36-case set supports essentially one honest estimate; anything beyond that needs noise-adding discipline that would swamp a set this small. The sets used once are still valid for the engine version that was measured, as long as the paper reports that single reading and nothing was tuned afterward. For any new engine, they become validation data. A fresh, larger held-out set is required for the next confirmatory claim.
- Cheap pre-registration that costs a solo author an hour: before opening a new held-out set, commit a dated file stating the pipeline hash, the primary metric, the matching rule, the test and the stopping rule; then tag the commit. A public timestamp (for example OSF or a signed git tag) makes it checkable.
- Forking-paths control for the dev set: keep a log of every variant tried (the commit history already does this) and report the count; state which comparisons were planned.

### Gaps
- No source gives a numeric "tolerable number of reuses" for a holdout of about 30 items; the quadratic rule is asymptotic and assumes the noise mechanism.
- The sources read do not treat McNemar or paired bootstrap in detail (a standard reference is Dror et al., ACL 2018, "The Hitchhiker's Guide to Testing Statistical Significance in NLP", not opened in this session).
- The Ladder mechanism (Blum and Hardt, 2015) was seen only as a mention in lecture slides, not opened.

---

## A5. Contamination and leakage

### Takeaway
Public-repository benchmarks are measurably contaminated for hosted models, and hand-written cases are the simplest defence. The tool's remaining exposure is self-inflicted: prompt examples or tuning decisions that echo dev cases.

### Cited Findings
- "The SWE-Bench Illusion": given only the issue text, models identify the buggy file path with up to 76% accuracy on SWE-Bench but only up to 53% on repositories outside it; across ten models performance is consistently higher on SWE-Bench than on external repositories, with drops of up to 47 points in other languages. The authors separate instance-specific memorisation from repository-bias memorisation and call the evidence indirect. (Snippet.) — [arXiv 2506.12286](https://arxiv.org/html/2506.12286v4)
- Live benchmarks as the response: SWE-rebench continuously extracts fresh tasks (over 21,000 Python tasks initially); SWE-bench-Live started with 1,319 tasks from issues created since 2024 across 93 repositories, and the same agent–model pairs score lower there than on static SWE-bench. (Snippets.) — [SWE-rebench, arXiv 2505.20411](https://arxiv.org/html/2505.20411v2); [SWE-bench-Live, arXiv 2505.23419](https://arxiv.org/html/2505.23419v2)
- GitBug-Java was built from recent bugs specifically to reduce training-data overlap. (Snippet.) — [arXiv 2402.02961](https://arxiv.org/pdf/2402.02961)
- Public test sets invite tuning: all 219 ReviewBench PRs are public, and one vendor says it tuned on them so "its test split was not held out". (Fetched; vendor.) — [Qodo on ReviewBench](https://www.qodo.ai/blog/how-much-should-a-code-reviewer-say-qodo-on-githubs-reviewbench/)
- Benchmark lineage leakage: three widely quoted review benchmarks share the same 50-PR collection. (Snippet; vendor.) — [Qodo glossary](https://www.qodo.ai/glossary/what-is-ai-code-review-benchmarks/)
- CR-Bench is derived from SWE-Bench, so it inherits SWE-Bench's exposure. (Fetched abstract.) — [arXiv 2611.02566](https://arxiv.org/abs/2611.02566)

### Inferences
- Hand-written commits cannot be in a model's training data when the model's weights pre-date them. State the model's release date and the creation dates of the cases. This is a genuine strength to claim.
- Once cases are published, they are contaminated for future models. Keep a private held-out slice and publish only its hash, or publish a generator plus a frozen public slice.
- Self-leakage checklist: (1) no few-shot example in any prompt is derived from a validation or held-out case; (2) no dev case shares a bug template with a held-out case (near-duplicate check by diffing planted hunks); (3) the calibration set for the verifier is disjoint from the set used to report calibration; (4) record the engine commit hash used for each blind reading.
- If real bug-fix commits are mined for the real-bug tier, prefer fixes dated after the model's training cutoff, and report results split by before and after cutoff when both exist.
- For a hosted "ceiling" model, the planted suite is the only set with a credible no-contamination claim; that is one more reason to keep it as the primary instrument.

### Gaps
- No study was found that measures contamination specifically for code-review benchmarks (as opposed to issue-resolution benchmarks).
- Training cutoffs of the local 14B model family were not looked up.

---

## A6. Growing the eval cheaply and honestly

### Takeaway
Three routes scale for one person: re-introducing real fixed bugs (the Greptile and CR-Bench recipe), tool-driven mutation filtered by failing tests, and LLM-written bugs validated by execution. Published pipelines give recipes and scale, but none gives a cost per case.

### Cited Findings
- Re-introduction recipe: pick real bug-fix PRs, trace back to the introducing commit, exclude extremely large or single-file changes, and re-open the original change as a fresh PR; ten per repository. (Fetched.) — [Greptile](https://www.greptile.com/benchmarks.md)
- Conversion recipe: take issue-resolution instances with known fixes (SWE-Bench), filter for defects detectable at review and tied to one originating PR, and attach a taxonomy label. Result: 584 instances, 174 verified. (Fetched abstract.) — [arXiv 2611.02566](https://arxiv.org/abs/2611.02566)
- Execution-validated synthetic bugs at scale: SWE-smith builds an execution environment per repository and synthesises hundreds to thousands of instances that break existing tests, using LM-based function edits and procedural AST edits; 50k instances from 128 repositories. (Snippet.) — [arXiv 2504.21798](https://arxiv.org/html/2504.21798v2)
- BugPilot has agents add features and keeps the result when tests fail, which yields more natural, multi-step bugs than deliberate injection. (Snippet.) — [arXiv 2510.19898](https://arxiv.org/pdf/2510.19898)
- LLM injection with human double-checking: Qodo injected compliance violations with an LLM, added 1–3 functional bugs per PR, ran a double verification and manually added naturally occurring issues to the ground truth. (Fetched.) — [Qodo blog](https://qodo.ai/blog/how-we-built-a-real-world-benchmark-for-ai-code-review)
- Rust mutation tooling: cargo-mutants is a Rust mutation-testing tool whose README warns of significant false positives and false negatives; each mutant needs an incremental build. (Snippets.) — [cargo-mutants](https://WWW.GITHUB.COM/sourcefrog/cargo-mutants); [Thoughtworks Radar](https://www.thoughtworks.com/en-us/radar/tools/cargo-mutants)
- Ready-made real Rust bugs: Panic4R's 102 panic bugs with before and after commits and minimised triggering tests. (Snippet.) — [arXiv 2408.03262](https://arxiv.org/pdf/2408.03262)
- Judge cost is negligible relative to authoring: about $1.57 to judge 1,000 PRs with a small hosted model. (Fetched.) — [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1)
- Licence care when mining: every code dataset examined in one FORGE 2024 study contained licence inconsistencies despite being selected by repository licence; The Stack's permissive subset relies on the licence the repository owner set. (Snippets.) — [arXiv 2403.15230](https://arxiv.org/html/2403.15230v1); [The Stack, arXiv 2211.15533](https://arxiv.org/pdf/2211.15533)

### Inferences
- Ranked by value per hour for this project:
  1. **Paired variants of existing cases.** Each existing subtle bug becomes two or three cases (alone; with an obvious companion; with a harmless but eye-catching distractor). Near-zero authoring cost and exactly the data the masking study needs.
  2. **Real-fix re-introduction.** 30–60 cases from permissively licensed repositories (MIT, Apache-2.0, BSD), fixes dated after the model cutoff where possible. Keep the upstream licence file and commit hash with each case.
  3. **Mutation plus test filter.** Use a mutation tool on well-tested permissive projects, keep only mutants killed by tests (so the bug is real), then hand-pick the non-trivial ones. Expect many trivial mutants.
  4. **LLM-written bugs checked by tests.** A hosted model proposes a bug inside a plausible feature commit; keep it only if an existing or added test fails. Risk: the generator's bugs may be systematically easy for the reviewer model family; use a different family for generation than for review.
  5. **Community cases.** Only worth it after a public release; require a failing test and a licence statement per contribution.
- Honesty rules that cost nothing: freeze the matching rule before adding cases; assign new cases to dev or held-out by a hash of the case identifier, not by choice; never edit a held-out case after first use; keep a changelog of the suite.
- A realistic target that changes what can be claimed: about 150 single-bug cases and 80–100 two-bug pairs, with at least 60 clean commits. That brings recall half-width to about ±7 points and the clean false-alarm upper bound to about 5–6% if none fire.

### Gaps
- No source states a cost or time per case for any construction method. This would itself be a small, useful thing to report.
- No coupling study for Rust mutation operators against real Rust faults was found.
- No evidence was found on whether LLM-written planted bugs are easier for a same-family reviewer model.

---

## B1. Prior work close to the four experiments (novelty check)

### Takeaway
The self-verification negative result and the refuter trade-off have strong precedents; the logprob screening pipeline is a new combination of known parts; the "obvious bug hides a subtle one" effect is the least-covered. No paper was found that names or cleanly measures satisfaction of search in LLM code review, although multi-bug degradation is documented in neighbouring tasks.

### Cited Findings

Self-verification and self-critique (experiment 2, experiment 4)

- LLMs "did poorly in all three roles" in self-critique loops on planning and reasoning tasks, with stacked errors often making the loop worse than a single guess; the verifier's false-negative rate (rejecting correct solutions) is significant; gains appear with an external sound verifier. (ICLR 2025; snippet.) — [Stechly et al., arXiv 2402.08115](https://arxiv.org/pdf/2402.08115)
- "LLMs struggle to self-correct their responses without external feedback, and at times, their performance even degrades after self-correction"; the bottleneck is self-evaluation. (ICLR 2024; snippet.) — [Huang et al., arXiv 2310.01798](https://arxiv.org/abs/2310.01798)
- A survey notes that negative self-correction results exist and that earlier positive studies often did not define their research questions precisely. (Snippet.) — [arXiv 2406.01297](https://arxiv.org/pdf/2406.01297v3)
- In code review specifically: LLMs often misclassify correct code as defective when judging against requirements, and prompts that require explanations and proposed corrections "lead to higher misjudgment rates". (Feb 2026 preprint; abstract fetched, no numbers in abstract.) — [arXiv 2603.00539](https://arxiv.org/abs/2603.00539)
- A reflector that sees the same context as the reviewer can carry the same bias; one system instead filters with a checker that sees only the diff. (Snippet.) — [OpenCodeReview, arXiv 2608.09290](https://arxiv.org/html/2608.09290v1)
- The precision–recall cost of a validator stage is documented in industry: in one system the issue collector alone had about 13.5% precision and 9.3% recall; adding a validator agent raised precision to about 78% and cut recall to about 1.2%. (Snippet.) — [Code Quality Score, arXiv 2508.02732](https://arxiv.org/pdf/2508.02732)
- Two-stage "detect then filter" is deployed at scale: BitsAI-CR pairs a fine-tuned RuleChecker with a ReviewFilter and reports peak precision of 75.0%, serving over 12,000 weekly active users. (Snippet.) — [arXiv 2501.15134](https://arxiv.org/abs/2501.15134)
- Sean Heelan's widely read o3 write-up reports, for a known kernel bug over 100 runs, 66 runs concluding no bug and 28 false-positive reports. (Snippet.) — [sean.heelan.io](https://sean.heelan.io/2025/05/22/how-i-used-o3-to-find-cve-2025-37899/)

Logprob yes/no screening (experiment 1)

- P(True), the probability of a "True" token when a model judges an answer, is the standard self-check baseline (Kadavath et al., 2022); results on whether it beats alternatives are mixed: sometimes strongest, sometimes "unsatisfactory", usually cheaper (about 2× cost versus 11× for sampling-based semantic entropy). (Snippets.) — [arXiv 2604.25591](https://arxiv.org/pdf/2604.25591); [arXiv 2609.22206](https://arxiv.org/pdf/2609.22206); [arXiv 2606.03846](https://arxiv.org/html/2606.03846)
- Code-specific precedent for the read-out: a study of GPT source-code comprehension constrained output to a single "Yes" or "No" token so that logprobs were meaningful, noting that unconstrained multi-token answers gave noisy results. (Snippet.) — [arXiv 2412.08098](https://arxiv.org/pdf/2412.08098)
- Small local code models in a structured security-review pipeline exist (static analyser plus about 7B model with schema-constrained reports), but those results measure use of supplied evidence, not unaided detection. (Abstract fetched.) — [arXiv 2610.35477](https://arxiv.org/abs/2610.35477)

One salient bug hiding another (experiment 3)

- Radiology and cognitive science: "satisfaction of search", now often "subsequent search miss", is "a decrease in detection rates for a subsequent target when an initial target is found"; studied for over 50 years. Three accounts: satisfaction (early stop), perceptual set (searching for things like the first find), resource depletion. Eye-tracking showed observers kept looking after the first find, which weakens the early-stop account. — [Adamo et al., 2021](https://link.springer.com/article/10.1186/s41235-021-00318-w)
- Human code review: in a controlled experiment with 106 participants, one seeded defect was found 34 times when its file came first and 18 times when it came last; across 219,476 PRs, files shown earlier receive more comments. (Snippet.) — [Fregnan et al., FSE 2022, arXiv 2208.04259](https://arxiv.org/pdf/2208.04259)
- Fault interference in testing research: interference between multiple faults is "prevalent" and can make a fault's localisability vary greatly, though its average effect on localisation was "significant but slight"; masking is one fault's effect hiding another's. (Snippets.) — [Jones and DiGiuseppe, EMSE 2014](https://doi.org/10.1007/s10664-014-9304-1)
- LLM multi-vulnerability detection: injecting 1, 3, 5 or 9 vulnerabilities into long files gives "a sharp degradation in performance as vulnerability density increases" (up to 40% drop; recall below 0.30 in complex Python files); attributed to "count bias" and "selection bias". Models include a 70B open model and the Qwen-2.5 series. It does not test whether one finding suppresses another. (Abstract fetched.) — [arXiv 2512.22306](https://arxiv.org/abs/2512.22306)
- LLM multi-bug debugging: DSDBench (EMNLP 2025 main, oral) has 1,117 samples for multi-hop and multi-bug errors and reports significant performance gaps. (Abstract fetched; no per-condition numbers in the abstract.) — [arXiv 2503.22388](https://arxiv.org/abs/2503.22388)
- Tricky² studies how human-written and LLM-injected errors coexist and interact. (Snippet.) — [arXiv 2601.18949](https://arxiv.org/pdf/2601.18949)
- Incompleteness of one pass: a solo-author Zenodo preprint (June 2026; 18 artefacts, 154 confirmed issues, eight model versions, Wilson intervals) found no model above about 64% recall and 56.5% of confirmed defects found by exactly one model. It states it did not establish that repeated passes vary. — [Zenodo 20519585](https://zenodo.org/records/20519585)
- Anchoring is described anecdotally: a model "latches onto" one category of issue and under-reports the rest; three identical runs gave 3, 6 and 11 findings. (Snippet; blog.) — [dev.to post](https://dev.to/brightgir/the-never-ending-ai-code-review-why-one-pass-isnt-enough-3k05)
- Extra context can hurt: all eight frontier models in SWE-PRBench degrade as context grows, which the authors link to attention dilution. (Abstract fetched.) — [arXiv 2603.26130](https://arxiv.org/abs/2603.26130)

Local and small-model reviewers

- Measured small-model review numbers in the literature are scarce: Qwen-2.5 7B and 32B at 14.67% and 16.41% F1 with ten-run aggregation on SWR-Bench; 27–35B open models at 18–24% recall on a 30-PR vendor set; two unspecified-size local models at 43–45% keyword-scored accuracy on BugsInPy functions. — [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1); [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503); [arXiv 2604.23361](https://arxiv.org/abs/2604.23361)
- One open-source Ollama-based reviewer lists self-reported scores for a 14B coder model in its README, with unlabeled columns and a small sample. (Snippet; low reliability.) — [Hackernoon write-up](https://hackernoon.com/local-ai-vs-cloud-ai-for-code-review-what-i-learned-building-hushavyr)

### Inferences
- **Experiment 2 (seven verification framings no better than one yes/no question).** Direction is expected from prior work, so the claim "self-verification is weak" is not new. What is new, as far as this search found: (a) a head-to-head of several *verification framings* measured as ranking quality (AUROC) rather than end accuracy, (b) on code-review findings, (c) for a local 14B model, (d) with the cheapest read-out winning. The 2603.00539 preprint is the nearest neighbour (more elaborate prompts cause more misjudgement) and must be cited and distinguished.
- **Experiment 3 (obvious bug hides subtle bug).** No paper found uses the satisfaction-of-search or subsequent-search-miss frame for LLM code review, and none found runs the classic paired design (target alone versus target with a salient companion). The multi-vulnerability paper shows density hurts but confounds "more bugs" with "longer, denser files" and has no within-item control. This is the most original angle. Absence of a hit in these searches is not proof that no such paper exists; a dedicated literature pass (terms: subsequent search miss, premature closure, anchoring, count bias, multi-defect review) is needed before claiming a first.
- The radiology literature supplies ready-made competing explanations to test: early stopping (does the model emit fewer findings?), perceptual set (does it find a second bug of the *same kind* more often than one of a different kind?), resource depletion (does the effect grow with diff length or shrink when the obvious bug is removed from context?). "Investigating more did not help" already speaks against the simple early-stop account, which parallels the eye-tracking result in radiology. That parallel is a good hook.
- **Experiment 4 (refuter halves recall)** replicates a known trade-off; useful as a section, not as a paper.
- **Experiment 1 (screen by logprob, structure, calibrate)** is an engineering design built from known parts. Its publishable value is as the system description inside a tool or experience paper, or as a blog post with ablations.

### Gaps
- The "Fault interference" literature and DSDBench were not read in full; neither was checked for a masking analysis of LLM reviewers.
- No controlled study was found comparing union-of-K review runs with a single pass at a matched false-positive rate.
- Whether the solo-author preprints cited here had institutional backing is unknown.

---

## B2. Venues and formats for an independent author, 2026–2027

### Takeaway
As of 23 December 2026 the autumn deadlines for the ICSE 2027 family (LLM4Code, workshops, ICPC RENE, MSR tracks, SANER RENE) have all passed. The realistic near-term academic targets are ICLR 2027 workshops (suggested deadline 1 February 2027) and LangCode at NAACL 2027 (5 February 2027); otherwise the next good window is autumn 2027. arXiv now needs a personal endorsement for a first-time author without an institution; Zenodo and a blog do not.

### Cited Findings

arXiv

- From 21 January 2026, an institutional email alone no longer qualifies a new submitter. Automatic endorsement needs both an institutional email and prior authorship of an arXiv paper in the same endorsement domain; otherwise a personal endorsement from an established arXiv author in that domain is required. Staff cannot waive this. (Fetched.) — [arXiv blog, 21 Jan 2026](https://blog.arxiv.org/2026/01/21/attention-authors-updated-endorsement-policy/)
- Process: start a submission to receive an endorsement-request link; find eligible endorsers through the "Which authors of this paper are endorsers?" link on abstract pages; endorsers need a set number of papers in the domain submitted between three months and five years ago; do not mass-email endorsers. (Fetched.) — [arXiv endorsement help](https://info.arxiv.org/help/endorsement.html)
- In May 2026 arXiv announced a one-year ban for submissions with clear evidence of unchecked LLM output (examples: leftover LLM meta-comments, hallucinated references), after which submissions must first be accepted at a peer-reviewed venue; authors bear "full responsibility" for content however generated. (Snippets from press coverage.) — [TechCrunch](https://techcrunch.com/2026/05/16/research-repository-arxiv-will-ban-authors-for-a-year-if-they-let-ai-do-all-the-work); [The Next Web](https://thenextweb.com/news/arxiv-ai-slop-ban-researchers-preprint)
- Review articles and position papers in arXiv CS must first be accepted at a peer-reviewed venue; one search summary also reports a cap of two submissions per calendar month from 1 October 2026. (Snippets; the cap was not confirmed in a second search.) — [arXiv blog index 2026](https://blog.arxiv.org/2026); [Times Higher Education](https://timeshighereducation.com/news/arxivs-new-preprint-submission-cap-divides-opinion)
- Precedents: single-author cs.SE preprints on closely related topics were posted in March and April 2026 (a review benchmark; a local-model bug-detection study). — [arXiv 2603.26130](https://arxiv.org/abs/2603.26130); [arXiv 2604.23361](https://arxiv.org/abs/2604.23361)
- Zenodo precedent: a single-author LLM code-review preprint with a DOI and CC BY 4.0 licence, no endorsement step. — [Zenodo 20519585](https://zenodo.org/records/20519585)

Software-engineering venues (dates as listed; passed ones are shown to indicate next year's rhythm)

- **LLM4Code 2027** (4th edition, with ICSE 2027, Dublin, workshop day 1 May 2027): submission deadline was 13 November 2026. Call lists research papers of 4–8 pages and position papers of 1–4 pages, double-blind, HotCRP (the call page still carried older formatting text). **Passed.** (Fetched home page; snippet for call.) — [llm4code.github.io](https://llm4code.github.io); [call](https://llm4code.github.io/call)
- **ICSE 2027 workshops** (25 April – 1 May 2027, Dublin): common workshop paper deadline 27 November 2026, notification 11 December 2026, camera-ready 29 January 2027. **Passed.** (Snippet.) — [ICSE 2027 workshops](https://conf.researchr.org/track/icse-2027/icse-2027-workshops)
- **NLBSE 2027** (with ICSE 2027): full papers 8 pages, short and demo papers 4 pages; dates "to be announced" on its page although the common ICSE workshop deadline has passed. **Unconfirmed.** (Snippet.) — [NLBSE 2027](https://conf.researchr.org/home/icse-2027/nlbse-2027)
- **ICPC 2027 RENE** (Replications and Negative Results; 25–26 April 2027, Dublin): abstract 11 Dec 2026, paper 18 Dec 2026, notification 14 Jan 2027. Up to 10 pages plus 2 of references; not double-anonymous; in the proceedings; at least one author must attend in person; artefact availability is a review criterion. Scope note: negative results "should reflect a lack of effect, not weak methodology, misaligned expectations, or small samples", and the track is about program comprehension. **Passed.** (Fetched.) — [ICPC 2027 RENE](https://conf.researchr.org/track/icpc-2027/icpc-2027-replications-and-negative-results--rene-)
- **SANER 2027 RENE** (March 2027, Richmond, Virginia): submission was 23 October 2026, notification 8 December 2026; 10 pages plus 2 of references; negative results must go beyond "we tried and failed". **Passed.** (Snippet.) — [SANER 2027 RENE](https://conf.researchr.org/track/saner-2027/saner-2027-reproducibility-studies-and-negative-results-rene-track)
- **MSR 2027** (26–27 April 2027, Dublin): Data and Tool Showcase abstract 5 Nov 2026, paper 10 Nov 2026 (single-anonymous). Registered Reports: initial report 20 Nov 2026, revised report and response 15 Jan 2027, Stage-1 notification 4 Feb 2027, full paper to the Empirical Software Engineering journal by 30 Sep 2027; reports are not in the MSR proceedings but must be presented. **Passed.** (Snippets.) — [MSR 2027 Data and Tool Showcase](https://2027.msrconf.org/track/msr-2027-data-and-tool-showcase-track); [MSR 2027 Registered Reports](https://2027.msrconf.org/track/msr-2027-registered-reports)
- **ASE 2027** (24–28 October 2027, El Paso): research-paper submission listed as 10 March 2027 on the researchr dates page; NIER and tool-demo dates not found. **Research date listed; NIER unconfirmed.** (Snippet.) — [ASE 2027 dates](https://conf.researchr.org/dates/ase-2027)
- **ICSME 2027**: research abstracts 19 February 2027, papers 26 February 2027. The former NIER track now appears as "Visions and Emerging Results"; its dates, and RENE and tool-demo dates, were not found. **Unconfirmed for the short tracks.** (Snippet.) — [ICSME 2027 dates](https://conf.researchr.org/dates/icsme-2027)
- **AIware 2027** (Shenzhen, with FSE 2027): dates to be announced. (Snippet.) — [AIware 2027](https://conf.researchr.org/home/aiware-2027)
- **Empirical Software Engineering journal**: ran a negative-results special issue in 2017 and a "Replications and Negative Results" call with a 20 June 2025 deadline; accepts registered reports through conference-linked tracks. No open 2027 negative-results call was found. (Snippets.) — [EMSE RENE special issue page](https://emsejournal.github.io/special_issues/2024_SI_RENE.html); [2017 foreword](https://link.springer.com/doi/10.1007/S10664-017-9498-0)

Machine-learning and NLP venues

- **ICLR 2027 workshops**: suggested deadline for workshop contributions 1 February 2027; organisers must notify by 26 February 2027. The accepted-workshop list was not found. (Snippet; the same page carries a stale 2026 date line.) — [ICLR 2027 Call for Workshops](https://iclr.cc/Conferences/2027/CallForWorkshops)
- **ICBINB ("I Can't Believe It's Not Better")**: the ICLR 2026 edition ("Where LLMs need to improve", 27 April 2026) took short papers (4 pages) and tiny papers (2 pages), deadline 31 January 2026, notifications 1 March 2026, welcomed first-time authors, and was run in person. A NeurIPS 2026 ICBINB edition was on failure modes of AI in biology. **No ICLR 2027 edition was found.** (Snippets.) — [ICBINB 2026 site](https://sites.google.com/view/icbinb-2026); [CFP](https://groups.google.com/g/ML-news/c/ZOPDi5FT39M); [NeurIPS 2026 listing](https://neurips.cc/virtual/2026/workshop/137508)
- **LangCode 2027** (first Language and Code workshop, NAACL 2027, San Francisco, 1–5 June 2027): long (8 pages), short (4 pages) and system (4 pages) papers; double-blind via OpenReview; submission 5 February 2027, ARR commitment 12 March 2027, notification 26 March 2027, camera-ready 16 April 2027; archival in the ACL Anthology. Scope: secure, trustworthy, robust code generation, hallucination, efficient models. Negative results not mentioned. **Open.** (Fetched.) — [ACL portal CFP](https://www.aclweb.org/portal/node/14625)

Software-paper route

- **JOSS** now allows generative AI with mandatory disclosure in an "AI usage disclosure" section, but tightened scope: submissions "generated wholly or in large part through AI assistance may be determined to be out of scope"; very recent projects get extra scrutiny; privately developed projects need at least six months of public history with releases and public issues or pull requests; the software must show credible research reuse. (Snippets.) — [JOSS policies](https://joss.readthedocs.io/en/latest/policies.html); [JOSS blog, Jan 2026](https://blog.joss.theoj.org/2026/01/preparing-joss-for-a-generative-ai-future)

Non-academic outlets

- Example of a widely read practitioner post of this kind: the o3 Linux-kernel write-up, which gained wide coverage and reported its own miss and false-positive counts across 100 runs. — [sean.heelan.io](https://sean.heelan.io/2025/05/22/how-i-used-o3-to-find-cve-2025-37899/); [Simon Willison's note](https://simonwillison.net/2025/May/24/sean-heelan/)
- A Hacker News thread on AI-assisted review linked from an AI lab's post drew 491 points and 366 comments. (Snippet.) — [HN item 50372929](https://news.ycombinator.com/item?id=50372929)
- Practitioner posts with measured local-model review results exist but are small and uneven: one found three bugs in its own harness across 232 runs; one German forum benchmark of a 27B local model included a false-positive check on healthy code. (Snippets.) — [dev.to](https://dev.to/kuroko1t/benchmarking-local-coding-llms-11-realistic-tasks-232-runs-and-the-bugs-my-bench-found-in-my-46pl); [Materialize blog](https://materialize.com/blog/finding-bugs-using-llms/)

### Inferences
- Timing plan that fits the calendar: (now – January) run the extra experiments; (early February 2027) optional 4-page submission to an ICLR 2027 workshop or LangCode if a fitting one exists; (any time) blog post plus Zenodo DOI plus arXiv if an endorser is found; (October–December 2027, by pattern) SANER 2028 RENE, LLM4Code 2028, ICPC 2028 RENE, MSR 2028 Data and Tool. The 2028 dates are extrapolated from the 2027 cycle and are not announced.
- Fit by experiment: the masking study suits an ML or NLP workshop (controlled behavioural result) and LLM4Code; the self-verification negative result suits ICBINB-style and RENE-style tracks, but RENE calls explicitly reject negative results that stem from small samples, so it needs the larger n first; the pipeline suits a tool-demo track, LLM4Code, or a blog.
- A registered report is a strong format for the masking experiment (design and analysis fixed before data), and pairs well with a solo author's credibility problem, but the MSR and SANER 2027 windows have closed; ICSME's and ESEM's registered-report tracks are the next ones to watch.
- Costs that matter to an unaffiliated developer: most workshops and tracks require one author to register and present in person (ICPC RENE says so; ICBINB 2026 ran in person). A blog plus preprint has no such cost and, for this audience, likely more readers.
- arXiv endorsement is the one hard gate. Practical routes: ask an author of a closely related cs.SE paper after sharing the draft and artefact; or have a workshop acceptance first. Category: cs.SE primary, cs.LG or cs.CL cross-list.
- JOSS is a poor fit now: the tool is young, AI-assisted, and its research-reuse case is unproven.

### Gaps
- No ICLR 2027 accepted-workshop list, no ICBINB 2027 call, no DL4C or similar code workshop for 2027 was found.
- FSE 2027 Ideas/Visions/Reflections, ASE 2027 NIER and tool-demo, ICSME 2027 short-track and ESEM 2027 dates were not found.
- Registration fees and remote-presentation rules were not checked for any venue.
- No specific r/LocalLLaMA or Lobsters post could be retrieved; claims about what does well there are not sourced.
- The arXiv two-per-month cap appeared in one search summary only.

---

## B3. What reviewers and informed readers expect

### Takeaway
The bar is not a large study, it is an honest one: released cases and code, intervals on every number, more than one run and more than one model, a trivial baseline, a hosted ceiling, a validated matching rule, and a plain threats section. Negative-result tracks add one explicit demand: the null must not be explainable by a small sample or weak method.

### Cited Findings
- Negative-result tracks' wording: results "should reflect a lack of effect, not weak methodology, misaligned expectations, or small samples"; artefact availability is an evaluation criterion; replication papers must link all artefacts. (Fetched.) — [ICPC 2027 RENE](https://conf.researchr.org/track/icpc-2027/icpc-2027-replications-and-negative-results--rene-)
- SANER's track says negative-result papers must go beyond "we tried and failed". (Snippet.) — [SANER 2027](https://conf.researchr.org/track/saner-2027/saner-2027-registered-report-track)
- The 2017 EMSE negative-results editors: negative results "cannot come at the cost of rigour". (Snippet.) — [EMSE foreword](https://link.springer.com/doi/10.1007/S10664-017-9498-0)
- Standard errors beside every score, paired analysis for model comparisons, and power-aware eval planning are the stated norm from an industry lab's statistics guidance. — [arXiv 2411.00640](https://arxiv.org/abs/2411.00640)
- Small benchmarks need non-CLT intervals. — [arXiv 2503.01747](https://arxiv.org/pdf/2503.01747)
- Multiple runs: single-run reporting "can lead to misleading conclusions"; report variance over runs. (Snippets.) — [arXiv 2506.09501](https://arxiv.org/html/2506.09501v2); [arXiv 2602.07150](https://arxiv.org/pdf/2602.07150)
- Judge validation is expected and usually missing: report judge–human agreement on a held-out calibration set. (Snippet.) — [arXiv 2602.13377](https://arxiv.org/pdf/2602.13377)
- Design principles from the EMSE-accepted survey: broader task coverage, execution-grounded evaluation, calibrated multi-reference assessment, cross-language generalisation testing. (Fetched abstract.) — [arXiv 2602.13377](https://arxiv.org/abs/2602.13377)
- Model comparisons in comparable papers: five models with cost per review (arXiv 2606.15689); eight agents on four backbones plus one commercial tool with three judges (CR-Bench-v2); eight model versions from five providers with Wilson intervals in a solo preprint (Zenodo). — [arXiv 2606.15689](https://arxiv.org/abs/2606.15689); [arXiv 2611.02566](https://arxiv.org/abs/2611.02566); [Zenodo 20519585](https://zenodo.org/records/20519585)
- Readers notice self-serving design: a judge that is also a contestant, a single run, vendor authorship, and public tuning data are all called out in the posts themselves or by competitors. (Fetched.) — [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503); [Qodo on ReviewBench](https://www.qodo.ai/blog/how-much-should-a-code-reviewer-say-qodo-on-githubs-reviewbench/)
- A candid scope statement is acceptable: the solo Zenodo preprint describes itself as a single-organisation case study with directional findings and lists what it did not establish. — [Zenodo 20519585](https://zenodo.org/records/20519585)

### Inferences
Minimum credible package for a short paper or serious blog post from this project:

1. **Cases and code released**, with a frozen version tag, the matching rule, and per-case outputs for every run. Held-out slice kept private or hash-committed.
2. **Baselines**: (a) one prompt, "find bugs in this diff", same model; (b) the full pipeline; (c) ablations removing one stage at a time.
3. **Models**: at least three local sizes from one family (for example 7B, 14B, 32B, with quantisation stated) and one model from a different family; one frontier hosted model as a ceiling, run on the planted suite only (no contamination).
4. **Runs**: 3–5 per configuration; per-case stability reported.
5. **Intervals and tests**: Wilson or exact for proportions; commit-clustered bootstrap for precision and AUROC; exact McNemar or permutation for paired comparisons; correction for multiple variants.
6. **Error analysis**: every miss and every false alarm on the blind sets read and categorised; five worked examples.
7. **Cost**: seconds, tokens and (if feasible) joules per review on the named laptop.
8. **Threats to validity**: planted-bug realism; single author wrote both cases and tool; small n; one language mix; holdout already used once; prompt and case co-evolution on the dev set.
9. **Pre-registration note** for any confirmatory claim on new held-out data.
10. **AI-use disclosure** (see B4).

- For the negative result specifically, the "small samples" objection is the predictable rejection reason. The answer is an equivalence-style statement: "with n real and m false findings, any AUROC gain larger than X would have been detected with 80% power; none was", which needs roughly 100 and 100.

### Gaps
- No venue-specific reviewer form for LLM4Code, NLBSE or ICBINB was read; expectations above are drawn from track calls and general evaluation guidance.

---

## B4. Ethical and legal points

### Takeaway
Use only permissively licensed code in mined cases and carry the licence and commit hash with each case; hand-written cases can be released under any licence the author chooses. Disclose AI assistance in both the experiments and the writing; every venue checked requires or expects it, and arXiv now penalises unchecked LLM text.

### Cited Findings
- ACM authorship policy (updated 16 September 2025): generative AI tools cannot be listed as authors; use to create content must be disclosed, with the level of disclosure matching the proportion of generated content; spell-checker-style editing needs no disclosure. A newer ACM-framework page says disclosure is no longer required when AI assists with writing but still applies to AI used in the research itself. The two readings conflict and the specific call must be checked. (Snippets.) — [ACM Policy on Authorship](https://www.acm.org/publications/policies/new-acm-policy-on-authorship); [SIGCSE TS 2027 policy page](https://2027.sigcse-ts.acm.org/info/policies-ai)
- ICPC 2027 RENE call: ACM requires generative-AI use to create content be "fully disclosed in the Work", typically in the acknowledgements; IEEE requires AI-generated text be disclosed in the acknowledgements with the affected sections citing the AI system. (Fetched.) — [ICPC 2027 RENE](https://conf.researchr.org/track/icpc-2027/icpc-2027-replications-and-negative-results--rene-)
- ICLR 2027: authors must disclose AI use in a mandatory section that does not count toward the page limit; authors remain responsible for all content. ICLR 2026 desk-rejected papers with extensive undisclosed LLM use. ICML 2027 has a parallel author policy. (Snippets.) — [ICLR 2027 AI policy for authors](https://iclr.cc/Conferences/2027/AIPolicyForAuthors); [ICLR blog](https://blog.iclr.cc/2025/11/19/iclr-2026-response-to-llm-generated-papers-and-reviews/); [ICML 2027](https://icml.cc/Conferences/2027/UseOfGenerativeAIByAuthors)
- arXiv: authors bear full responsibility for content however generated; clear evidence of unchecked LLM output (leftover meta-comments, hallucinated references) can bring a one-year ban. Hallucinated references can also be grounds for desk rejection at ACM venues. (Snippets.) — [The Next Web](https://thenextweb.com/news/arxiv-ai-slop-ban-researchers-preprint); [SIGCSE TS 2027 policy page](https://2027.sigcse-ts.acm.org/info/policies-ai)
- A 2026 study of disclosure practice found that 98% (EMNLP) and 77% (ICLR) of AI-disclosure statements lack a declaration of responsibility, although one is generally expected. (Snippet.) — [arXiv 2608.23271](https://arxiv.org/pdf/2608.23271)
- JOSS requires an "AI usage disclosure" section covering software, documentation and paper writing. (Snippet.) — [JOSS policies](https://joss.readthedocs.io/en/latest/policies.html)
- Licence hygiene in mined code is poor in practice: every dataset in one study had licence inconsistencies despite repository-licence filtering; permissive-only corpora rely on owner-declared licences. (Snippets.) — [arXiv 2403.15230](https://arxiv.org/html/2403.15230v1); [The Stack, arXiv 2211.15533](https://arxiv.org/pdf/2211.15533)
- Benchmarks commonly release under CC BY 4.0 (paper and data) or MIT (code). (Fetched / snippet.) — [arXiv 2611.02566](https://arxiv.org/abs/2611.02566); [The New Stack on Martian's MIT licence](https://thenewstack.io/github-reviewbench-code-review/)
- Public bug datasets are standard practice in this field, including datasets of real vulnerabilities built from public advisories. (Snippets.) — [arXiv 2003.03296](https://arxiv.org/pdf/2003.03296); [PrimeVul, arXiv 2403.18624](https://arxiv.org/abs/2403.18624)

### Inferences
- For mined real-bug cases: restrict to MIT, Apache-2.0 and BSD repositories; store upstream repository, commit hashes, licence text and any NOTICE file with each case; avoid copyleft code unless the whole case set is released under a compatible licence. This is practical guidance, not legal advice.
- Only use bugs that are already fixed and public. Re-introducing a fixed, public bug in a test fixture carries no disclosure duty. If the tool finds a *new* bug in upstream code while building cases, report it upstream before publishing the case.
- Planted security bugs in toy commits are harmless; do not publish working exploits for real unpatched code.
- Suggested disclosure content: which AI systems wrote or edited code in the tool, which generated or helped generate cases, which were used as judge or as hosted baseline (with model identifiers and dates), which assisted the prose, and a sentence taking responsibility for all content. Verify every reference by opening it; a single invented citation is now a ban-level risk on arXiv.
- A single author who wrote both the tool and its test cases has an unavoidable conflict of interest. State it, and mitigate by (a) a real-bug tier not authored by the developer, (b) at least one external benchmark slice, (c) releasing everything.

### Gaps
- arXiv's own policy page on AI tools was not opened; the summary above is from press coverage.
- Springer (EMSE) and IEEE policy texts were not opened directly.
- No legal source was consulted on redistributing reverted commits from copyleft repositories.

---

## B5. Candidate article angles, ranked, with the extra experiments each needs

### Takeaway
The strongest and most achievable piece is a controlled study of "one obvious bug hides a subtle one" framed with the satisfaction-of-search literature; the second is the self-verification negative result with enough findings to rule out a meaningful gain; the third is an honest engineering write-up of the local pipeline with cost numbers. All three share one artefact (the case suite), so the work compounds.

### Cited Findings
- The masking paradigm to copy: detection of a target with and without a prior salient target, with three testable mechanisms (early stop, perceptual set, resource depletion). — [Adamo et al., 2021](https://link.springer.com/article/10.1186/s41235-021-00318-w)
- Nearest LLM evidence shows density hurts but lacks within-item control. — [arXiv 2512.22306](https://arxiv.org/abs/2512.22306)
- Human-review analogue with an effect size from a controlled experiment (34 versus 18 detections by file position). — [arXiv 2208.04259](https://arxiv.org/pdf/2208.04259)
- Running a reviewer several times and aggregating raised recall by about 119% (relative) for one hosted model on real PRs, a candidate remedy to test against masking. — [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1)
- Elaborate judging prompts raise misjudgement in code review; self-critique fails on reasoning tasks; validator stages trade recall for precision. — [arXiv 2603.00539](https://arxiv.org/abs/2603.00539); [arXiv 2402.08115](https://arxiv.org/pdf/2402.08115); [arXiv 2508.02732](https://arxiv.org/pdf/2508.02732)
- Small-model review numbers in print are few (7B and 32B on one benchmark; 27–35B on a vendor set); no 14B figure and no energy-per-review figure was found. — [arXiv 2509.01494](https://arxiv.org/html/2509.01494v1); [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)
- Short formats that fit: 4-page short and 2-page tiny papers (ICBINB 2026), 4-page short or system papers (LangCode 2027), 4–8-page research and 1–4-page position papers (LLM4Code), 10-page RENE papers. — [ICBINB CFP](https://groups.google.com/g/ML-news/c/ZOPDi5FT39M); [LangCode CFP](https://www.aclweb.org/portal/node/14625); [LLM4Code call](https://llm4code.github.io/call); [ICPC RENE](https://conf.researchr.org/track/icpc-2027/icpc-2027-replications-and-negative-results--rene-)

### Inferences

**Angle 1 (most original): "Satisfaction of search in LLM code review: an obvious bug hides a subtle one."**

- Claim to test: the probability of finding subtle bug S falls when obvious bug O is in the same commit, beyond what diff length explains.
- Why it is original: no paper found names or isolates this for LLM reviewers; it imports a 50-year-old, well-understood paradigm; planted bugs are a strength here because the manipulation must be controlled.
- Current evidence is not yet a result: 3 of 24 (Wilson 4–31%) has no "S alone" baseline on the same items.
- Experiments needed:
  1. Paired design on 60–100 subtle bugs, each in four conditions: S alone; S + O; S + harmless salient distractor (odd but correct code); S + padding of equal length (controls for diff size). Primary test: exact McNemar on S-alone versus S+O. With an effect as large as the pilot suggests (for example 40% to 15%), about 40–60 items give 80% power; plan 80.
  2. Mechanism probes: same-kind versus different-kind O (perceptual set); O placed before versus after S in the diff (order); count of findings emitted (early stop); longer budget or "there is at least one more bug" prompt (already suggests no help).
  3. Remedies: per-hunk independent passes; re-review after masking out or "fixing" O; K independent runs with union then verification. Report recall gain and false-alarm cost for each.
  4. Generality: 7B, 14B, 32B local; one other family; one hosted frontier model. If the frontier model shows the effect too, the paper is much stronger; if not, it is a small-model finding, still publishable.
  5. A small real-world check: 15–20 real commits known to contain two independent bugs, if they can be found; otherwise state the limit.
- Pre-register the primary comparison before building the new items' held-out half.
- Venues: ML or NLP workshop short paper (ICLR 2027 workshop if one fits, 1 Feb 2027; LangCode 5 Feb 2027 is a looser fit), LLM4Code 2028, or arXiv plus blog. Title potential for Hacker News is high because the human analogy is intuitive.
- Effort: mostly case authoring (reuse existing S bugs) and compute; feasible on the laptop in weeks.

**Angle 2 (solid negative result): "Seven ways to make a small model check its own bug reports, and none beats one yes/no question."**

- Claim: for a local 14B model, elaborate verification framings do not rank real versus false findings better than a single yes/no token probability; reasoning-first refutation lowers false alarms only by discarding real findings.
- Novelty: moderate. It extends known self-verification failures to code-review findings, small models and ranking metrics, with a practical message (spend the tokens elsewhere).
- Experiments needed:
  1. A findings pool of at least about 100 real and 100 false findings (generate by running the detector at a permissive threshold over the grown suite; label by the planted ground truth plus hand adjudication).
  2. All seven framings plus the yes/no read-out scored on the same pool; paired bootstrap (by commit) for AUROC differences; state the smallest detectable difference.
  3. Same pool scored by 7B and 32B models and by one hosted model, to show whether the verification gap closes with capability (cross-model verification is the natural extra arm: does a *different* model verify better than the same model?).
  4. Cost per verification for each framing (tokens, seconds).
  5. Fold in the refuter result as the operating-point illustration.
- Venues: ICBINB-style workshop if a 2027 edition with LLM scope appears (unconfirmed); SANER or ICPC RENE in autumn 2027 (check scope fit: ICPC's is program comprehension); arXiv plus blog.
- Risk: reviewers will say "known"; the defence is the head-to-head design and the released pool.

**Angle 3 (most achievable, widest readership): "What a 14B model on a laptop can and cannot find in a commit: an honest evaluation."**

- Content: the screen → structure → calibrated-verify pipeline; blind results with intervals; ablations against the one-prompt baseline; size sweep; hosted ceiling; seconds and joules per review; the two findings above as sections; the full case suite released.
- Novelty: low as research, high as a reference point. No measured 14B local review result with intervals, clean-commit controls and energy was found in the literature or vendor posts.
- Experiments needed: the baseline and ablations; the size sweep; 3–5 runs; `powermetrics` energy; one external anchor (a slice of CR-Bench-Verified or SWR-Bench) so readers can place the numbers; grown blind set so that recall has roughly ±7-point intervals.
- Venues: engineering blog first, with a Zenodo DOI for the dataset; then Hacker News and r/LocalLLaMA; later a tool-demo or LLM4Code short paper.

**Recommended order.** Build the paired two-bug items first (they serve angle 1 directly and enlarge the suite for angles 2 and 3). Publish angle 3 as a blog post with the dataset when the numbers are in. Write angle 1 as the short paper. Keep angle 2 as a section of the blog and expand it to a RENE-style paper only if the findings pool reaches the needed size.

**Evidence that is thin and should be said so in any write-up.** All current blind numbers come from fewer than 50 bugs and fewer than 20 clean commits; the masking pilot has no within-item control; the AUROC of 0.92 is from a small pool and used a second signal; every case was written by the tool's author; and each blind set has been read once already.

### Gaps
- Whether a hosted frontier model shows the masking effect is unknown and decides how strong angle 1 is.
- No suitable 2027 ML workshop was confirmed, so the "February 2027" path depends on a list not yet found.
- Whether real commits with two independent, separately fixed bugs can be mined in useful numbers is untested.
- Reader appetite claims for Hacker News and r/LocalLLaMA rest on one example post and general impression, not on data.
