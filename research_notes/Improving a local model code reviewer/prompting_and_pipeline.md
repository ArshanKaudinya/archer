# Inference-time methods (prompting and pipeline design) to raise bug-detection recall of a small local code reviewer without flooding false alarms

Reading conventions used throughout:

- **[fetched]** = I read the primary page. **[summary]** = the number comes from a search-result summary of the source and was not checked against the primary text; treat as lower reliability.
- **[vendor]** = published by a company that sells a reviewer or model; lower reliability.
- "Calls" = extra model calls per commit relative to a single review pass. The target system is one local 14B-32B model, 1-3 minutes per commit.
- Benchmarks differ in bug sets, judges and the definition of "caught", so numbers are comparable only inside one source.

## 1. Sampling and aggregation (self-consistency, N runs, voting vs union, prompt ensembles, non-determinism)

### Takeaway
Repeated runs of the same reviewer find substantially different bugs, and aggregating N runs is the best-evidenced inference-time lever for recall, including on 7B and 32B open models; union raises recall and lowers precision, while agreement across runs raises precision. Strict majority voting on small models can backfire (abstention), so frequency across runs should be used as a ranking signal, not as a hard gate.

### Cited Findings
- SWR-Bench (1,000 real Python PRs; 500 with issues, 500 clean): running the reviewer N times and merging the reports with one extra LLM call ("Self-Agg") at N=10 lifted Gemini-2.5-Flash F1 from 15.25 to 21.91 (+43.67%) and recall from 13.91 to 30.44 (+118.83%). The same method lifted Qwen-2.5-7B F1 from 11.63 to 14.67 (+26.13%) and Qwen-2.5-32B F1 from 13.76 to 16.41 (+19.25%). N was tested at 1, 3, 5, 10; the per-N curve is only in a figure. [fetched] — [SWR-Bench](https://arxiv.org/html/2509.01494v1)
- Same paper, non-determinism: only 27 correctly identified issues overlapped across five independent runs of the same LLM, and only 36 overlapped across different LLMs. [fetched] — [SWR-Bench](https://arxiv.org/html/2509.01494v1)
- PROBE (2,457 maintainer-fixed bugs in 20 repositories, frontier agents): five runs of one model gave union recall 26.7% versus 15.9% for a single run; for another model the intersection of 10 runs had 10.5% precision versus about 7% single-run. On average only 57-63% of one run's findings reappear in another run. Bugs found by all 9 runs of one model were found by other models 87% of the time; bugs found by none, 5%. The authors state that ensembling runs trades recall against precision. [fetched] — [PROBE](https://arxiv.org/html/2610.35987v1)
- Cursor's launch pipeline for Bugbot: eight parallel bug-finding passes, each over a randomly reordered diff; similar findings bucketed; findings flagged by only one pass dropped; then a category filter, a validator model, and deduplication. The post calls parallel passes with majority voting "one of the most effective early quality improvements" but gives no isolated effect size. [fetched, vendor] — [Cursor blog](https://cursor.com/blog/building-bugbot)
- Tencent defect-focused review (ICML 2025; 45 real fault reports; LLaMA-3.1-405B): going from 1 to 3 reviewers with a meta-reviewer that keeps only comments raised by more than one reviewer raised key-bug inclusion (KBI) from 26.67 to 31.11 but raised false-alarm rate from 83.26 to 87.81 and lowered the combined index CPI1 from 20.57 to 17.51. [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)
- PromptAudit (five open models of about 7B via Ollama; 6,074 CVEfixes samples): self-consistency over five completions with majority vote produced 55.23% mean abstention (no majority → UNKNOWN); mean F1 0.420 but effective F1 0.197, versus plain CoT F1 0.465 / effective 0.427. [fetched] — [PromptAudit](https://arxiv.org/html/2605.24171)
- A union-of-two-models ensemble on 150 samples reported lower F1 than the best single model (0.365 alone vs 0.304-0.333 in pairs). The table shows precision rising and recall falling under "union", which is not what a union normally does, so the scoring is unclear. [fetched] — [Bigger Isn't Always Better](https://arxiv.org/html/2606.15689v1)
- A security-audit write-up reports three runs finding 17, 19 and 21 of 32 known vulnerabilities, union 28, with only 10 found in every run; models unnamed. [summary, blog] — [Baidu Cloud article](https://intl.cloud.baidu.com/en/article/12962319)
- GPT-4 Turbo study: self-consistency with higher temperature gave only "slight improvements for two of the three CWEs". [summary] — [Benchmarking study](https://arxiv.org/pdf/2405.15614)

### Inferences
- For the pipeline at hand, the stage worth sampling is investigation (generation), not screening or verification: a yes/no logprob already is the expectation of many samples, so sampling it again adds little. Investigating the same kind 3 times at temperature > 0 and clustering by quoted line costs 2 extra generations per kind.
- Count of runs that reproduce a finding is a confidence signal that does not rely on the model judging itself. It can be combined with the verification probability to rank findings (see section 8). A finding reproduced in 2 of 3 samples but verified at 0.25 is a different object from one seen once and verified at 0.25.
- Cursor's randomised diff order is a cheap way to decorrelate samples at temperature 0-ish settings; it also attacks position effects relevant to section 2.
- Cost for a 14B model: N extra generations. With a 1-3 minute budget, N=3 on the top one or two kinds is realistic; N=10 is not.

### Gaps
- No source gives the recall-versus-N curve in numbers for a 14B model; SWR-Bench has it only as a figure.
- No controlled comparison of union vs majority vs "keep if ≥2 of N" on the same data for small models.
- No measured evidence for prompt paraphrase ensembles specifically in code review.

## 2. "Satisfaction of search" / masking: finding the second bug

### Takeaway
The drop in recall when several defects are present is measured and large, including on 24B-32B open models, but I found no paper that tests masking, fix-and-re-review, or "here is what is already known, find another" as a remedy; this is an open experimental gap.

### Cited Findings
- Multi-vulnerability benchmark (files of 7.5k-10k tokens with 1, 3, 5 or 9 injected CWEs; Qwen2.5-32B, Mistral-Small-24B, Llama-3.3-70B, Qwen2.5-72B, GPT-4o-mini): Qwen2.5-32B recall on C fell from 0.7024 (1 vuln) to 0.1457 (9 vulns); Llama-3.3-70B recall on C fell 0.944 → 0.622 → 0.543 → 0.464. At 9 vulnerabilities models "typically retrieve only 3-4". The authors call this "count bias" (under-reporting the number of defects). No mitigation was tested; multi-pass "exhaustive audit" prompting is listed only as future work. [fetched] — [Beyond Single Bugs](https://arxiv.org/html/2512.22306)
- DSDBench (data-science code, zero-shot, temperature 0): cause-line accuracy single-bug vs multi-bug: Qwen2.5-32B 40.9% → 17.5%; Qwen2.5-7B 29.3% → 4.7%; Llama-3.1-8B 25.2% → 3.0%; GPT-4o 39.0% → 20.3%; Claude 3.5 Sonnet 43.7% → 12.3%. Reasoning models held up much better on a subset: DeepSeek-R1 49.0% → 32.5% and o1-mini 43.8% → 35.0%, versus DeepSeek-V3 44.8% → 12.5%. [fetched] — [DSDBench](https://arxiv.org/html/2503.22388v1)
- Diff size effect: F1 about 0.66 for diffs under 10 lines versus 0.043 for diffs over 150 lines (Claude Haiku 4.5; values read from a figure). Per-hunk or per-function splitting is recommended by the authors but was not tested. [fetched] — [Bigger Isn't Always Better](https://arxiv.org/html/2606.15689v1)
- Anchoring is measurable in vulnerability detection: average susceptibility 33.2% to framing, 23.5% to anchoring, 18.4% to halo cues; prior reports from another tool act as anchors. [summary] — [Words Speak Louder Than Code](https://arxiv.org/html/2606.30587v2)
- Cursor's passes each see a randomly reordered diff. [fetched, vendor] — [Cursor blog](https://cursor.com/blog/building-bugbot)
- Tencent: each slicing method (left flow vs full flow) "uniquely recalls some" key bugs. [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)

### Inferences
- The symptom described (the obvious bug attracts all three investigations) is the same shape as the published count bias, but here it has a structural cause too: top-3 selection is over kinds on the whole diff, so one salient hunk can win all three slots. A diversity constraint (at most one investigation per hunk or per quoted location, then the next best kind elsewhere) costs zero extra calls.
- Untested-in-literature candidates, cheapest first: (a) screen per hunk or per changed function, so the subtle hunk's probability is not computed in the presence of the obvious one (cost: screening calls × hunks, but each is a one-token logprob call); (b) after the first confirmed finding, re-screen with that hunk replaced by its obvious fix or elided, 12 one-token calls; (c) re-ask with "already known: X. Is there a different defect?" This last one is the riskiest given the anchoring evidence, since naming the known bug may also act as an anchor.
- The low verification probability (0.2-0.3) for the subtle bug may itself be a salience effect: the verifier sees the obvious bug in the same diff. Verifying a finding against only its own hunk plus context is a zero-cost variant worth measuring.

### Gaps
- No paper found that measures iterative mask-and-re-review, fix-and-re-review, or known-findings prompts for detection recall. Only blog-level descriptions of review-fix loops exist.
- No paper found that directly tests "LLM stops after the first salient bug" as a mechanism; the multi-bug papers show the drop but do not isolate attention capture.
- Per-hunk vs whole-diff review has no controlled test in the sources read.

## 3. Decomposition (per-function review, slicing, checklists, specification or intent inference, line-by-line explanation)

### Takeaway
Two decompositions have solid measured gains: giving each change its data-flow context rather than the bare diff, and asking the model to state what the author assumed and then test each assumption. Both are single-call techniques, but the evidence is on 70B+ or frontier models.

### Cited Findings
- Context slicing (LLaMA-3.1-405B, single reviewer, all comments kept): KBI 23.70 with the original diff, 31.85 with the parent function, 37.04 with "left flow" slicing, 39.26 with "full flow". The authors note that larger context can distract, and that left flow is better after validation. [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)
- Assumption inference ("Creed": identify what the code does, infer developer beliefs, sanity-check each, check when each can be violated; one prompt per function, about 8.5k tokens): recall 0.78 on 50 post-cutoff CVE functions, versus 0.68 for the same model with thinking mode, 0.54 for a CoT prompt, 0.42 for a multi-agent debate system and 0.02 for an agentic auditor. Ablations: without action identification 0.60; without sanity check 0.66; without violation check 0.66. Precision@1 0.74. Model: Claude Sonnet 4.6; a DeepSeek run is mentioned without numbers. Many false positives came from mitigations in callers that function-level analysis cannot see. [fetched] — [Liu and Böhme](https://arxiv.org/html/2610.15729v1)
- Category-specialised reviewers: a "heavy" mode with nine specialists whose findings are merged raised recall of a dense 27B open model from 18.4% to 30.8% and of a 35B (3B active) model from 24.4% to 35.6% on 250 bugs in 30 PRs; heavy-mode precision is not given for those models. For a frontier model heavy mode moved recall 57.6% → 65.2% while precision fell 74.2% → 58.1% [summary for the last pair]. Single run per model, confidence intervals 10-20 points wide. [fetched, vendor] — [Kodus open-source benchmark](https://kodus.io/en/open-source-llms-for-code-review/); [Kodus 2026 benchmark](https://kodus.io/en/best-llms-for-code-review/)
- Checklist/guidelines in the prompt: review guidelines were the largest single prompt component at Atlassian (about 5 points of human-aligned comments); persona, chain-of-thought steps, PR description and Jira ticket were worth about 1-3 points each. [fetched] — [RovoDev Code Reviewer](https://arxiv.org/html/2601.01129v2)
- Intent from commit message: including the commit message with the diff "consistently" improved detection of tangled changes; an open 20B model reached F1 0.843 with the message; the reasoning setup split the message into parts and checked each against the diff. [summary] — [Tangled changes study](https://arxiv.org/html/2505.08263v3)
- Intent text is also an attack and bias surface: crafted PR metadata reportedly hid 32 of 33 real vulnerabilities from review pipelines. [summary] — [Contextual bias in security code review](https://arxiv.org/html/2603.18740v2)
- Adding tool output can hurt: a reviewer given static-analysis reports averaged F1 4.87 versus 12.49 for the diff-plus-description reviewer; an agent that explored the repository scored 12.61, about the same as no exploration. [fetched] — [SWR-Bench](https://arxiv.org/html/2509.01494v1)
- Structured reasoning on small models (7B-34B via local runtimes; accuracy on vulnerable code / on patched code): Qwen2.5-coder-32B CoT 32.21 / 72.01, "Think & Verify" 53.04 / 68.55; Qwen2.5-coder-7B CoT 44.86 / 57.00, Think & Verify 55.31 / 52.28; CodeLlama-7B CoT 80.27 / 25.21 (flags almost everything). Averages over models: CoT 44.93 / 54.86, Think & Verify 57.94 / 57.70. [fetched] — [Reasoning with LLMs for zero-shot vulnerability detection](https://arxiv.org/html/2503.17885v1)
- CoT on about-7B models: best mean F1 of the tested strategies (0.465 vs 0.401 zero-shot); "adaptive" CoT (let the model decide whether to reason) cut recall for every model, e.g. CodeLlama 0.685 → 0.279. The authors' conclusion is that prompt choice shifts the operating point rather than discrimination quality. [fetched] — [PromptAudit](https://arxiv.org/html/2605.24171)
- CoT in the Tencent system: small and inconsistent on generation alone (left flow KBI 34.81 → 37.04; full flow 40.00 → 39.26) but large once a validator follows (left flow 11.11 → 20.00; full flow 6.67 → 20.00). [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)

### Inferences
- The assumption-inference prompt is the most directly transplantable idea: it replaces "is there a defect of kind K?" with "what must be true for this code to be right, and can it be false?", which is a different search direction for subtle bugs that do not match a named kind. Cost: 1 generation per changed function. Evidence is frontier-only, so it needs a local test.
- The Tencent slicing gain (23.7 → 37-39 KBI) is the largest single effect in that paper and is a deterministic pre-processing step, so its model cost is only longer prompts. For a 14B model the "full flow distracts" warning applies more strongly; parent function plus the definitions the changed lines read from is the conservative version.
- Specialised reviewers raise recall on a 27B model by about 12 points [vendor, single run], which is consistent with the screening-by-kind design already in place; the open question there is selection (top 3 kinds), not specialisation.
- Reasoning prompts on small models mostly move the yes/no balance; any such change must be measured on clean commits too.

### Gaps
- No small-model (≤32B) replication of assumption inference or of flow slicing.
- No evidence found for question-driven review (generate questions about the change, then answer them) or for "explain line by line, then find the bug" as a separate technique in code review.
- Pre/post-condition or invariant inference at diff level: nothing measured found beyond the assumption-inference paper.

## 4. Multi-agent designs (reviewer/critic/judge, debate, role specialisation)

### Takeaway
Self-reported gains from debate and courtroom designs are large, but the one independent re-evaluation found a 4-call debate system below a 1-call CoT prompt, and industrial systems that work are prompt chains (generate → filter → validate → deduplicate) rather than debates. The validator stage is where capability matters most.

### Cited Findings
- Independent comparison on 50 post-cutoff CVEs: multi-agent debate system recall 0.42 at 4.0 calls and 17.3k tokens per function, versus 0.54 for a single CoT prompt at 2.7k tokens and 0.78 for the single-prompt assumption method. [fetched] — [Liu and Böhme](https://arxiv.org/html/2610.15729v1)
- The debate system's own paper reports beating single-agent and multi-agent baselines by 151.69% and 239.78% with GPT-3.5, and that performance declines beyond one discussion round. [summary] — [VulTrial](https://arxiv.org/html/2505.10961v2)
- Another debate framework reports best results at 2 rounds and that a conservative post-debate rule reduces false positives. [summary] — [ReasonVul](https://arxiv.org/pdf/2605.18153)
- A zero-shot ensemble of role agents reports +17 points of recall over a security-only agent, with the "correctness" agent alone contributing 11; precision not reported. [summary] — [MultiVer](https://arxiv.org/html/2602.17875v1)
- Heterogeneous roles (KBI / FAR1 / CPI1, left-flow slicing): 405B reviewer + 405B validator 20.00 / 75.37 / 22.07; 70B reviewer + 405B validator 17.78 / 55.74 / 25.37; 405B reviewer + 70B validator 2.22 / 39.26 / 4.29. A weak validator destroys recall; a weak reviewer with a strong validator is competitive. [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)
- Uber's deployed chain is four sub-tasks (comment generation, filtering, validation, deduplication); reported 75% of comments marked useful and over 65% addressed. [summary, vendor] — [Uber uReview](https://www.uber.com/us/en/blog/ureview/)
- Atlassian: an LLM-judge factual-correctness check had "minimal effect"; a fine-tuned classifier predicting whether a comment gets acted on was worth about 15-20 points on their alignment metric. [fetched] — [RovoDev Code Reviewer](https://arxiv.org/html/2601.01129v2)
- Cursor: largest gains came from moving from a fixed sequence of passes to an agent that chooses where to dig; resolution rate 52% → over 70% and bugs flagged per run 0.4 → 0.7 across about 40 experiments. Prompts had to change from restrained to aggressive once the agent was in place. [fetched, vendor] — [Cursor blog](https://cursor.com/blog/building-bugbot)
- Anthropic's multi-agent Code Review: 84% of PRs over 1,000 lines get findings (7.5 on average), 31% of PRs under 50 lines; "less than 1% of findings are marked incorrect". Internal figures. [summary, vendor] — [Anthropic article](https://claude.com/resources/articles/code-review)

### Inferences
- With one local model there is no "stronger validator" to assign, so the Tencent asymmetry predicts exactly what was measured in the tool: self-verification by the same 14B model discards true findings. The practical reading is to make the validator's job easier (narrow context, one concrete claim, evidence quoted) or to replace it with a non-self signal (agreement across samples), rather than to add roles.
- Debate costs 4+ generations per finding and has a negative independent result; it does not fit a 1-3 minute budget and is not supported for small models.

### Gaps
- No debate or critic ablation on ≤32B models found.
- Agentic "decide where to dig" designs are evidenced only for frontier hosted models with tools.

## 5. Reasoning ("thinking") budget versus direct answers

### Takeaway
More reasoning mainly buys recall (more findings) at roughly constant or lower precision; on 14B-32B open models a reasoning-distilled variant roughly doubled recall in one real-PR benchmark, and reasoning models are markedly better when several bugs are present.

### Cited Findings
- SWR-Bench, same pipeline, reasoning-distilled vs standard open model (P / R / F1): 14B 13.21 / 20.13 / 15.95 vs 8.67 / 9.38 / 9.01; 32B 11.69 / 20.86 / 14.98 vs 11.43 / 17.28 / 13.76; 7B 6.83 / 8.33 / 7.51 vs 8.87 / 16.86 / 11.63 (the 7B reasoning variant failed on output formatting). Not universal: GPT-o3 18.13 F1 vs GPT-4o 18.73. [fetched] — [SWR-Bench](https://arxiv.org/html/2509.01494v1)
- PROBE: for one model, recall rose 5.3% → 7.6% → 13.0% → 17.3% from low to xhigh effort while precision stayed 6.5-7.1%; recall tracks number of findings (r = 0.94). [fetched] — [PROBE](https://arxiv.org/html/2610.35987v1)
- Qodo (125 PRs, 703 bugs): higher reasoning "usually increases recall and lowers precision"; one model's recall rose 41.4% → 49.2% from medium to xhigh with flat F1 and 2.2× the time; another's F1 fell 56.8 → 54.0 at xhigh. Table and text disagree in places. [fetched, vendor] — [Qodo](https://www.qodo.ai/blog/which-llm-should-review-your-code/)
- Multi-bug cause-line accuracy: reasoning models 32.5-35.0% versus 12.5% for the non-reasoning sibling. [fetched] — [DSDBench](https://arxiv.org/html/2503.22388v1)
- Vul-RAG reproduction on open models: reasoning variants (8B and 32B distills, QwQ-32B) had the best pairwise accuracy at 0.29, but every model was within a few points of the 0.25 chance level; Qwen2.5-Coder-14B 0.24, Qwen2.5-Coder-7B 0.08. [fetched] — [Vul-RAG reproduction](https://arxiv.org/html/2606.04739)
- Thinking mode vs a structured prompt, same frontier model: thinking 0.68 recall with 11.3 findings per matched bug; assumption prompt without thinking 0.78 with 7.9. [fetched] — [Liu and Böhme](https://arxiv.org/html/2610.15729v1)
- Thinking models can exhaust the token budget before closing the JSON object (about 40% empty responses for one open model; citation-verification task, not code). [summary] — [HALLMARK](https://arxiv.org/pdf/2607.18360)

### Inferences
- For a 14B model the SWR-Bench pair (recall 9.4% → 20.1%, precision 8.7% → 13.2%) is the strongest small-model evidence in this whole catalogue that free-form reasoning before the answer helps finding. It applies to the generation stage; it says nothing about yes/no logprob screening.
- Cost: reasoning tokens are generated tokens, the slowest part on a laptop. A capped reasoning budget on the 1-3 investigations is affordable; on 12 screening questions it is not.
- Schema-constrained output after free reasoning (reason in text, then emit JSON in a second short call or after a delimiter) avoids the truncated-JSON failure.

### Gaps
- No controlled ablation of thinking on/off for the same open weights on a code-review benchmark (the SWR-Bench pair compares a distilled reasoning model with its base, which also differ in training).
- No data on how reasoning length affects a 14B model's clean-commit false alarm rate.

## 6. Differential prompts, failing tests, concrete failing inputs

### Takeaway
Execution-grounded checks (generate a test, run old vs new) are the only verification with an external oracle, but their measured precision is modest and they need a build; I found no measurement of how often a model's *stated* failing input is right when it is not executed.

### Cited Findings
- Testora generates tests for a PR, runs them before and after, and classifies behavioural differences against the stated intent; the intent classifier reaches precision 55% and recall 67%. [summary] — [Testora](https://software-lab.org/publications/icse2026_Testora.pdf)
- A study of 280 regression bugs finds LLMs have limited ability to detect them; its tool improves precision from 0.4150 to 0.5400. [summary] — [LLM4Reg, ICSE 2026](https://doi.org/10.1145/3744916.3773182)
- Generating tests from the code under review inherits its bugs: tests written with correct code detect 13.5% of bugs on average, with incorrect code only 7.1%. [summary] — [Measuring the influence of incorrect code on test generation](https://dl.acm.org/doi/10.1145/3744916.3764532)
- A dynamic trigger test confirmed only 60% of true positives in a static-alert adjudication study, so failing to produce a trigger is weak evidence that a finding is false; that study keeps "uncertain" alerts for humans instead of dropping them. [summary] — [Adjudicating static-analysis alerts](https://arxiv.org/html/2607.09979)
- "Fix-guided" verification (ask for the fix, judge the finding by it) as a baseline: precision 0.73 / recall 0.54 versus the unverified reviewer's 0.72 / 0.58; no gain. A trained (not inference-only) intervention verifier reached 0.77 / 0.57. [fetched] — [CIVER](https://arxiv.org/html/2610.36010v1)
- Trajectory or extra-context information lifted mean recall only from 23.03% to 25.87%. [summary] — [Trajectory-informed code review](https://www.alphaxiv.org/abs/2611.trajectory-informed-code-review)

### Inferences
- For a laptop tool without a sandbox, the usable part is the prompt shape, not execution: asking for a concrete input and the differing old/new outputs forces the claim to be specific, and the answer can be used as evidence shown to the user and as a feature for ranking. It should not be used as a hard filter, given the 60% trigger-confirmation figure.
- "Fix-guided" verification showing no gain on a frontier reviewer matches the seven null verification variants already measured locally.

### Gaps
- No source measures the correctness rate of unexecuted, model-stated failing inputs.
- No small-model evidence for before/after behaviour descriptions as a detection prompt.

## 7. Few-shot examples and retrieval of similar past bugs

### Takeaway
Example selection can move small models a great deal, but the direction is unstable: similar-example retrieval helped on Python and JavaScript and failed on C/C++, and several strategies push small models to answer "vulnerable" for everything.

### Cited Findings
- Qwen2.5-Coder-7B and Gemma-3-4B, 20 shots: nearest-neighbour examples lifted Qwen F1 on a Python set from 0.591 to 0.775 and on a JavaScript set from 0.273 to 0.837 (best strategy), but gave F1 0.104 and 0.075 on two C/C++ sets. "Learn from mistakes" examples often produced recall near 1.0 with accuracy near 0.5, i.e. flag everything. Zero-shot Qwen F1 was 0.000-0.004 on three C/C++ sets (always "safe"). [fetched] — [Few-shot selection study](https://arxiv.org/html/2510.27675v2)
- About-7B models: few-shot mean F1 0.430 vs zero-shot 0.401, with abstention rising from 7.82% to 11.15%; benefit model-dependent. [fetched] — [PromptAudit](https://arxiv.org/html/2605.24171)
- Knowledge-level retrieval (past CVE causes and fixes) reproduced on open models: pairwise accuracy 0.22-0.29 against a 0.25 chance level for all sizes 3B-32B; no no-retrieval baseline was run. [fetched] — [Vul-RAG reproduction](https://arxiv.org/html/2606.04739)
- Retrieval-selected 20-shot prompting with a hosted model reached F1 74.05%, above the fine-tuned version of the same model (59.31%). [summary] — [Trad and Chehab](https://arxiv.org/html/2512.04106v1)
- G-Research's second-pass filter prompt includes examples of false positives; "two simple passes outperform one complex prompt"; no numbers or model names. [fetched, practitioner blog] — [G-Research](https://www.gresearch.com/news/building-a-code-review-tool-the-llm-patterns-that-actually-work/)
- Atlassian deliberately avoided retrieval because it depends on rich project history and suits new projects poorly. [fetched] — [RovoDev Code Reviewer](https://arxiv.org/html/2601.01129v2)

### Inferences
- Few-shot is high-variance for 7B-class models: it changes the yes-rate as much as discrimination. Any few-shot change to a logprob screen must be re-calibrated and checked on clean commits.
- The plausible low-risk use is contrastive pairs for the verifier (one real, one look-alike false alarm of the same kind), which costs prompt tokens only. Evidence for this specific use is anecdotal (G-Research).
- 20 shots of code do not fit a small context comfortably alongside a diff; 1-2 short pairs per kind is the realistic budget.

### Gaps
- No measurement of label copying from retrieved neighbours.
- No few-shot study at diff level (code change review) for ≤32B models.

## 8. Ranking instead of thresholding

### Takeaway
Published pipelines that separate "score" from "cut" show that the cut is where recall is lost: a top-5 cut gave the best balance in the one ablation available, and top-2/top-3 delivery kept most recall at a fraction of the noise. No study compares pairwise or listwise reranking of findings.

### Cited Findings
- Tencent single reviewer, left-flow (KBI / FAR1 / CPI1): all comments 37.04 / 94.36 / 9.77; coarse score filter 33.33 / 92.03 / 12.80; top-10 32.59 / 91.13 / 13.94; top-5 25.93 / 90.15 / 14.26; top-3 17.78 / 90.00 / 12.77. Scoring is three 1-7 questions (nitpick? real? severity?); discard if either of the first two ≤ 4, sort by severity. [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)
- Assumption-inference method: all findings recall 0.78 at 7.9 findings per matched bug; top-3 recall 0.72 at 4.1; top-2 recall 0.68 at 2.9; first finding correct or a real unexpected bug 74% of the time. [fetched] — [Liu and Böhme](https://arxiv.org/html/2610.15729v1)
- Cross-run frequency predicts validity: bugs found in all runs were found by other models 87% of the time versus 5% for bugs found in none; intersection precision 10.5% vs about 7% single-run. [fetched] — [PROBE](https://arxiv.org/html/2610.35987v1)
- Scoring each candidate independently by the normalised probability of two answer tokens and ranking by it is an established pattern in another domain. [summary] — [ReGround](https://arxiv.org/pdf/2609.11460)
- A fine-tuned "will this be acted on" classifier was the most valuable filter at Atlassian; the LLM-judge correctness check was not. [fetched] — [RovoDev Code Reviewer](https://arxiv.org/html/2601.01129v2)

### Inferences
- A subtle true bug at verification probability 0.2-0.3 is lost by a 0.5 threshold but may still rank first or second among that commit's remaining candidates once the obvious bug is delivered. "Deliver the top k per commit above a low floor" versus "deliver everything above 0.5" is a zero-cost change to evaluate on the two-defect cases and on clean commits (where the floor must hold the near-zero false alarm rate).
- A combined rank score (screening probability, verification probability, cross-sample frequency, evidence-quote validity) is supported piecewise by the sources but not as a whole.

### Gaps
- No published comparison of threshold vs top-k vs pairwise/listwise reranking for review findings.
- No published reliability data on whether small-model yes/no logprobs are calibrated against finding correctness.

## 9. Published negative results

### Takeaway
The techniques with the weakest support are the ones already found unhelpful locally: same-model verification and self-reflection, extra reviewers without better filtering, debate, and "smart" prompts that let the model decide how hard to look.

### Cited Findings
- Validator cost: adding the validator cut false alarms (FAR1 87.81 → 75.37) and cut key-bug recall from 31.11 to 20.00. [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)
- Self-reflection and LLM verifier as baselines on a review-validity benchmark: frozen reviewer AUROC 0.57, P 0.72, R 0.58; self-reflection 0.56 / 0.70 / 0.59; LLM verifier 0.58 / 0.73 / 0.55; fix-guided 0.57 / 0.73 / 0.54. None meaningfully separates valid from invalid findings. Baselines are the authors' own re-implementations. [fetched] — [CIVER](https://arxiv.org/html/2610.36010v1)
- Intrinsic self-correction lowers accuracy on reasoning tasks (one open model 62.0% → 36.5% after two rounds), with correct answers flipped to wrong at least as often as the reverse; not a code study. [summary] — [Huang et al.](https://arxiv.org/pdf/2310.01798)
- Better prompts, larger models and fine-tuning produced no significant improvement in vulnerability detection; best balanced accuracy 50-55%. [summary] — [Steenhoek et al.](https://arxiv.org/html/2403.17218v2)
- Adaptive CoT cut recall on every about-7B model; majority-vote self-consistency caused 55% abstention. [fetched] — [PromptAudit](https://arxiv.org/html/2605.24171)
- More reviewers raised false alarms faster than recall (CPI1 20.57 → 17.51). [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)
- Debate system below single CoT prompt in independent test (0.42 vs 0.54 recall at 4× the calls). [fetched] — [Liu and Böhme](https://arxiv.org/html/2610.15729v1)
- Static-analysis output as added context cut F1 from 12.49 to 4.87; agentic repository exploration added nothing (12.61). [fetched] — [SWR-Bench](https://arxiv.org/html/2509.01494v1)
- Persona prompts, PR description and ticket text: 1-3 points each; LLM-judge factual check: minimal. [fetched] — [RovoDev Code Reviewer](https://arxiv.org/html/2601.01129v2)
- Cursor reports that "many changes" to models, prompts, iteration counts, validators, context management and category filtering regressed metrics, without naming them. [fetched, vendor] — [Cursor blog](https://cursor.com/blog/building-bugbot)
- Filter prompts trade one error for the other: prompts tuned to keep true positives let more false positives through and the reverse. [summary, vendor] — [Datadog](https://www.datadoghq.com/blog/using-llms-to-filter-out-false-positives/)
- Small local models over-flag: an 8B model under CoT cleared 3 of 46 safe snippets and a 1.5B coder model 4 of 46. [summary] — [CERT.kz journal paper](https://science.cert.kz/journal/index.php/ojs/ru/article/download/103/16/1045)

### Inferences
- The local null results (seven verification variants, a refuter that halved recall) reproduce the published pattern closely; further verifier prompt variants are unlikely to pay.
- What remains unrefuted in the literature: aggregation across samples, better context per change, reasoning before generation, assumption-style prompts, and changing the cut from threshold to rank.

### Gaps
- Negative results are under-published; several of the above come from baselines inside papers promoting another method.

## 10. What the best published reviewers actually achieve

### Takeaway
On realistic, independently built benchmarks, frontier reviewers find roughly 15-30% of known issues, with precision anywhere from under 10% to about 70% depending on how matches are judged; vendor benchmarks report up to about 55% recall. A dense 27B open model was measured at 18% recall and 70% precision, so 28% recall at 81% precision on planted bugs is in the normal range, with the caveat that planted bugs are far easier than real ones.

### Cited Findings
- SWR-Bench, best single-pass configuration: precision 16.65, recall 23.18, F1 19.38; open 14B model 8.67 / 9.38 / 9.01 (standard) and 13.21 / 20.13 / 15.95 (reasoning-distilled); open 32B 11.43 / 17.28 / 13.76. Functional issues are detected better than maintainability ones (logic F1 26.20). [fetched] — [SWR-Bench](https://arxiv.org/html/2509.01494v1)
- PROBE: every frontier agent under 21% recall and at most 8.1% precision against maintainer-fixed bugs, yet 85% of findings were judged valid; a single-session prompt found under 1% (precision 17-32%). [fetched] — [PROBE](https://arxiv.org/html/2610.35987v1)
- Synthetic vs real: best model F1 0.847 on mutation-injected bugs versus 0.066 on real bug-fix PRs, a 92% drop; all five models dropped 92-99%. [fetched] — [Bigger Isn't Always Better](https://arxiv.org/html/2606.15689v1)
- Tencent on real fault-causing merge requests: 31-42% key-bug inclusion with false-alarm rates of 88-91% before validation; 20% at 75% after. Median runtime 6.2 minutes per merge request on 8 GPUs. [fetched] — [Lu et al.](https://arxiv.org/html/2505.17928v2)
- Kodus (30 PRs, 250 bugs, single run): dense 27B open model recall 18.4%, precision 69.7%; best open model 50.8% / 75.2%; frontier closed models 26-31% recall at 75-93% precision in balanced mode. [fetched, vendor] — [Kodus](https://kodus.io/en/open-source-llms-for-code-review/)
- Qodo (125 PRs, 703 bugs): top F1 56.8% (precision 60.2%, recall 53.7%); small or fast models 22-23% recall at 34-47% precision. [fetched, vendor] — [Qodo](https://www.qodo.ai/blog/which-llm-should-review-your-code/)
- Deployed systems, behavioural metrics: Atlassian 38.70% of bot comments led to a code change versus 44.45% for human comments; Cursor resolution rate over 70% at 0.7 bugs flagged per run; Uber 75% marked useful, 65% addressed; ByteDance 75.0% precision with fine-tuned models; Mozilla/Ubisoft reviewers accepted 8.1% and 7.2% of generated comments. [fetched for Atlassian and Cursor; summary for the rest] — [RovoDev](https://arxiv.org/html/2601.01129v2); [Cursor](https://cursor.com/blog/building-bugbot); [Uber](https://www.uber.com/us/en/blog/ureview/); [BitsAI-CR](https://arxiv.org/abs/2501.15134); [secondary review of deployments](https://jasonbelmonti.substack.com/p/agentic-code-review-what-the-evidence)
- Narrow, pattern-specific detectors can score far higher: 86.05% precision and 87.88% recall on 33 real bugs with a frontier model, against 65.38% / 42.42% for a general coding agent on the same set. [summary] — [BugScope](https://arxiv.org/html/2507.15671v2)

### Inferences
- Because synthetic bugs overstate recall by a wide margin in the one study that measured both, the 28% figure should be read as an upper bound on real-commit recall, and any improvement should be confirmed on real bug-introducing commits before being claimed.
- 81% precision with near-zero clean-commit alarms is already at the top of the published precision range for any model size; the literature supports spending precision headroom on recall (top-k delivery, union of samples) rather than on more verification.
- Shortlist for a single 14B-32B model, by evidence strength and cost:
  1. Sample the investigation 3 times and aggregate by location; use reproduction count in ranking. +2 generations per investigated kind. Small-model evidence: yes (7B, 32B).
  2. One-investigation-per-location constraint and per-hunk screening. 0 extra generations; extra one-token calls. Evidence: indirect (count bias measured; remedy untested).
  3. Rank and deliver top-k above a low floor instead of a 0.5 threshold. 0 calls. Evidence: 70B+ ablation and a frontier top-k table.
  4. Parent-function or data-flow context per hunk. 0 calls, longer prompts. Evidence: 405B only.
  5. Reasoning before the structured finding. More generated tokens on 1-3 calls. Small-model evidence: yes (14B, 32B), confounded by model variant.
  6. Assumption-inference prompt per changed function as an extra finder. +1 generation per function. Evidence: frontier only.
  7. Mask or fix the first finding and re-screen. +12 one-token calls. Evidence: none published; novel experiment.
  Not supported: more verifier variants, debate, strict majority voting, static-analysis text as context, large few-shot blocks.

### Gaps
- No independent benchmark reports a 14B coder model on real bug-introducing commits with both recall and clean-commit false alarm rate.
- Vendor benchmarks disagree with each other and within themselves on the same models; none releases judge prompts.
- Two-defect commits as an explicit evaluation slice do not appear in any code-review benchmark found; the nearest are the multi-vulnerability and multi-bug debugging benchmarks in section 2.
