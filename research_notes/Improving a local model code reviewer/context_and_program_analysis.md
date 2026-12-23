# Repository context and program-analysis / execution hybrids for an LLM reviewer of code changes (state: December 2026)

Reading notes for the writer:
- "Fetched" means the page was opened this session. "Snippet" means only a search-result summary was seen. "Recalled" means the figure comes from my memory of the paper and the URL was not re-opened; treat those as needing a check before they go in print.
- The target system is a local 14B coder model, 16k window, 1-3 minutes per commit, no network, repository code untrusted. Almost all published numbers are for frontier or 70B+ models. I say so each time it matters.

## A1. Which context actually improves LLM bug detection in diffs (ablations)

### Takeaway
The measured picture is that a small amount of targeted context helps and bulk context hurts: text that states intent (PR or issue description, the analogue of a commit message) gives the largest measured gain, while surrounding code gives small or negative effects on defect localization, including for Qwen2.5-Coder 7B/14B/32B. No ablation was found that isolates blame, past bug-fix commits in the same file, or project convention docs for defect detection.

### Cited Findings
- ContextCRBench (67,910 entries, 9 languages, 90 repositories; models include Qwen2.5-Coder-Instruct 32B, 14B and 7B). Hunk-level quality estimation F1 for closed models rose from 36.08 to 64.37 (+78.42%) when issue and PR descriptions were added; PR description alone gave +72.17%, issue alone +59.80%. Fetched. — [ContextCRBench, arXiv 2511.07017](https://arxiv.org/html/2511.07017)
- Same paper, line-level defect localization: adding the issue text raised closed-model Pass@1 by 14.99% but lowered open-model Pass@1 by 1.05%; adding code context (the enclosing function or class before and after the change) lowered closed-model Pass@1 by 2.68% and open-model Pass@5 by 3.58%. Fetched. The paper did not test file-level or caller context. — [ContextCRBench, arXiv 2511.07017](https://arxiv.org/html/2511.07017)
- Same paper: after 100 rounds of using the benchmark to tune ByteDance's internal reviewer, the average score rose from 0.2375 to 0.3847 (+61.98%); defect localization moved only from 28.89 to 33.33. Vendor-internal result. Fetched. — [ContextCRBench, arXiv 2511.07017](https://arxiv.org/html/2511.07017)
- SWE-PRBench (350 PRs with human review ground truth; 8 models: Claude Haiku 4.5, Claude Sonnet 4.6, DeepSeek V3, Mistral Large 3, GPT-4o, GPT-4o-mini, Mistral Small, Llama 3.3 70B). Diff-only detection rates were 0.210-0.312. Composite scores fell for all 8 models as context was added: for example Claude Sonnet 4.6 0.190 (diff + summary, 2,000 tokens) → 0.135 (+ execution context and behaviour mapping) → 0.122 (+ test signatures, 2,500 tokens); Llama 3.3 70B 0.088 → 0.071 → 0.065. Fetched. — [SWE-PRBench, arXiv 2603.26130](https://arxiv.org/html/2603.26130)
- Same paper: on issues that need context ("Type2_Contextual"), Sonnet 4.6's score fell from 0.22 to 0.10 when the extra context was added. The authors conclude that "attention representation rather than content selection is the binding constraint" (their words). Average false-positive rates were 0.193 (GPT-4o) to 0.417 (Llama 3.3 70B). Fetched. — [SWE-PRBench, arXiv 2603.26130](https://arxiv.org/html/2603.26130)
- Tencent's defect-focused reviewer (ICML 2025; C++; models 70B-405B) compared four context strategies built by AST-based slicing: original diff, parent function, left flow, full flow. The paper reports that left flow beat full flow and attributes it to distraction from the longer slice, and states that "excessively long inputs degrade LLM performance". The best cell in its Table 2 was nevertheless full flow with Qwen2 72B (key bug inclusion 42.22 without the validator), so the ranking depends on the model. Fetched; the fetch tool warned that some table cells did not reconcile, so check cells against the PDF. — [Lu et al., arXiv 2505.17928](https://arxiv.org/html/2505.17928v2)
- Same paper: prior fine-tuned reviewers scored key bug inclusion of 0.00 (CodeReviewer, DISCOREV) and 2.22 (CCT5, LLaMA-Reviewer) on the same faults. Putting line numbers inline in the code gave the best combined score (CPI1 17.51 versus 12.21 with no position information and 9.50 with a separate list). Fetched. — [Lu et al., arXiv 2505.17928](https://arxiv.org/html/2505.17928v2)
- Retrieved past review examples: a study of retrieval-augmented review generation reports a non-monotonic effect, where adding more retrieved examples can lower quality. Snippet. This measures comment generation, not defect detection. — [When More Retrieval Hurts, arXiv 2511.05302](https://arxiv.org/pdf/2511.05302)
- Knowledge from past fixes: Vul-RAG retrieves structured knowledge extracted from past CVE fixes and reports relative gains of 12.96% in accuracy and 110% in pairwise accuracy over the baseline on its benchmark; in its user study, manual detection accuracy rose from 0.60 to 0.77. Recalled. — [Vul-RAG, arXiv 2406.11147](https://arxiv.org/abs/2406.11147)
- Callers and callees: in the JitVul repository-level benchmark, ReAct agents that fetched caller and callee context on demand had higher pairwise accuracy than plain LLMs, while plain and dependency-augmented LLMs often had higher F1. Snippet. — [JitVul, arXiv 2503.03586](https://arxiv.org/html/2503.03586v2)
- A vulnerability-fix detection study reports an ablation where the change-intention component mattered most and development-artifact and historical-vulnerability components mattered less but still helped. Snippet from an aggregator page. — [arXiv 2501.14983 summary](https://pith.science/paper/2501.14983)

### Inferences
- For a 14B model the safest reading is: always include the commit message and any linked issue text, keep code context to the enclosing function of each hunk, and treat anything beyond that as something to earn with a measured gain. ContextCRBench is the only study found that includes the 14B model class, and there code context made defect localization slightly worse.
- The Tencent result suggests that a slice following the changed variables backwards ("left flow") is a better use of tokens than whole files. It was measured on C++ with 70B+ models, so it is a hypothesis to test, not a result to rely on.
- Tests touching the changed code have no positive evidence as prompt context: in SWE-PRBench the configuration that added test signatures scored lower for 7 of 8 models. Tests are better used by running them (section B3).

### Gaps
- No ablation found for git blame of changed lines, past bug-fix commits in the same file, or project convention files (style guides, agent instruction files) on defect detection. One Kafka-history study proposes exactly this comparison but lists it as future work ([arXiv 2605.04845](https://arxiv.org/pdf/2605.04845), snippet).
- No controlled multi-model ablation isolating callers versus callees versus type definitions was found.
- SWE-PRBench context budgets are small (2,000 versus 2,500 tokens), so it shows that extra structured layers hurt, not where the limit lies for a 16k window.

## A2. How deployed reviewers build context, and what a 14B model with a 16k window can do

### Takeaway
The two largest vendors moved in 2025-2026 from fixed pipelines to agentic reviewers that pull context with grep/read tools, and both report that this was their largest gain; this evidence is for frontier models only. For 14B-32B models the evidence on driving tools is mixed to poor without fine-tuning, so deterministic retrieval (tree-sitter or an index) with a tightly limited lookup step is the supportable design.

### Cited Findings
- Cursor Bugbot v1 ran eight parallel passes over the diff with randomized diff order, kept bugs found by more than one pass (majority vote), then ran a validator model and deduplicated. In fall 2025 it moved to a fully agentic, tool-calling design, described as the largest source of gains. Resolution rate rose from 52% to over 70%, bugs flagged per run from 0.4 to 0.7, across 40 major experiments; many experiments "surprisingly, regressed" metrics. With the agent, prompts were made more aggressive because the agent was too cautious. Vendor blog, self-reported, AI-judged metric. Fetched. — [Cursor: Building Bugbot](https://cursor.com/blog/building-bugbot)
- GitHub Copilot code review added agentic tool calling for repository context and deterministic checks from CodeQL and ESLint in public preview in October 2025; the agentic architecture became generally available in March 2026. Snippet from GitHub changelogs. — [GitHub changelog 2025-10-28](https://github.blog/changelog/2025-10-28-new-public-preview-features-in-copilot-code-review-ai-reviews-that-see-the-full-picture/); [GitHub changelog 2026-03-05](https://github.blog/changelog/2026-03-05-copilot-code-review-now-runs-on-an-agentic-architecture/)
- GitHub reported (July 2026) that swapping review-specific tools for general glob/grep/view tools raised cost and reduced useful comments in offline benchmarks. Traces showed a "browsing loop": broad search, guessed paths, wide reads, all carried forward in context. The fix was instructions that start from the diff, form specific questions, narrow with grep, and read only known line ranges; production cost fell about 20% with quality held. Vendor blog. Fetched. — [GitHub blog](https://blog.github.com/ai-and-ml/github-copilot/better-tools-made-copilot-code-review-worse-heres-how-we-actually-improved-it/)
- ByteDance's BitsAI-CR reports 75% precision in production with a two-stage design (rule-category-specific detection, then a filter stage), and tracks an "outdated rate" (26.7% for Go) as the measure of comments acted on. Recalled. — [BitsAI-CR, arXiv 2501.15134](https://arxiv.org/abs/2501.15134)
- Uber's uReview reports that about 75% of comments are rated useful and about 65% are addressed, using generation followed by filtering, validation and deduplication stages. Vendor blog. Recalled. — [Uber: uReview](https://www.uber.com/blog/ureview/)
- Repository map: Aider builds a map of definitions and references with tree-sitter and ranks them with a graph-ranking algorithm to fit a token budget (default about 1k tokens). Documentation. Recalled. — [Aider repository map](https://aider.chat/docs/repomap.html)
- Code graph formats: SCIP is an open index format with indexers for TypeScript, Python and Rust (via rust-analyzer). Recalled. — [sourcegraph/scip](https://github.com/sourcegraph/scip)
- stack-graphs was archived by GitHub on 9 September 2025 and is "no longer supported or updated by GitHub". Fetched. — [github/stack-graphs](https://github.com/github/stack-graphs)
- Small models as agents, vendor-reported: models fine-tuned from Qwen2.5-Coder on 250,000 agent trajectories are reported at 57.1% (32B), 52.8% (14B) and 36.4% (7B) on SWE-bench Verified. Snippet; vendor claim. — [LogicStar SWE-Star](https://logicstar.ai/blog/swe-star)
- Small models as agents, academic: a lightly post-trained Qwen2.5-Coder-7B reaches 42.4% on SWE-bench Verified only when allowed sparse calls to an expert model; without expert calls the paper reports 32.0% (7B) and 41.5% (32B). Snippet. — [SWE-Protégé, arXiv 2602.22124](https://arxiv.org/html/2602.22124)
- Small models as agents, independent check: one GitHub benchmark running six 14-33B models under an identical minimal scaffold on 50 instances found gemma-4-31B at 38.0%, stock Qwen2.5-Coder-32B at 8.0% and phi-4 at 2.0%, with many empty patches. Snippet; single unreviewed source. — [local LLM coding benchmark](https://github.com/serbulent-av/agentic-coding/blob/main/benchmarks/local-llm-coding-benchmark.md)

### Inferences
- Stock (not agent-fine-tuned) 14B coder models are unreliable at multi-step tool loops, and every tool result stays in a 16k window. A design that fits: the tool computes context deterministically (enclosing function, definitions of symbols used in changed lines, one or two callers from a tree-sitter or SCIP index), and the model gets at most one bounded "request" turn where it names symbols or files it wants and the tool answers once.
- Of the graph options, tree-sitter tags (as in Aider) is the cheapest any-language route and needs no build. SCIP via rust-analyzer, scip-python and scip-typescript gives precise references but needs an indexing step that for Rust can cost as much as a build. stack-graphs should not be adopted now that it is archived.
- Bugbot's first design (several passes, vote, then validate) is the documented pattern closest to what a fixed-pipeline local tool can run, and its vendor reported 52% resolution with it.

### Gaps
- No primary-source description of how CodeRabbit or Greptile build context was retrieved this session; third-party pages say CodeRabbit runs 40+ linters ([comparison page, snippet](https://dev.to/rahulxsingh/coderabbit-vs-github-copilot-for-code-review-2026-3n8c)). Treat any graph or sandbox claims about them as unverified.
- No study found of embedding retrieval versus graph retrieval for review bug detection.
- No measurement found of a stock 14B model using grep/read tools for code review specifically.

## A3. Does more context hurt, and what is known about size and ordering

### Takeaway
Yes: in two code-review benchmarks more context lowered detection, and the general long-context literature shows position and distractor effects. Evidence specific to 7B-32B code models is thin but points the same way.

### Cited Findings
- All 8 models in SWE-PRBench degraded monotonically from the diff-with-summary prompt to the fuller prompts, and a 2,000-token structured prompt beat a 2,500-token one. Fetched. — [SWE-PRBench, arXiv 2603.26130](https://arxiv.org/html/2603.26130)
- For open models (Codestral, Qwen2.5-Coder 7B/14B/32B), adding enclosing-scope code context lowered defect-localization Pass@5 by 3.58%. Fetched. — [ContextCRBench, arXiv 2511.07017](https://arxiv.org/html/2511.07017)
- Tencent's reviewer attributes the left-flow-over-full-flow result to distraction from longer input. Fetched. — [Lu et al., arXiv 2505.17928](https://arxiv.org/html/2505.17928v2)
- "Lost in the middle": accuracy is highest when the relevant passage is at the start or end of the context and drops when it is in the middle. Recalled. — [Liu et al., arXiv 2307.03172](https://arxiv.org/abs/2307.03172)
- Chroma's 18-model "context rot" study reports that a single distractor lowers performance relative to the needle-only baseline and four distractors lower it further. Seen only through secondary summaries this session. — [Chroma: Context Rot](https://research.trychroma.com/context-rot)
- Long code inputs in vulnerability detection: one AAAI paper reports baseline models' F1 dropping 25% to 41.5% as input code length grows. Snippet. — [CTX-Coder](https://ojs.aaai.org/index.php/AAAI/article/download/37087/41049)
- Agentic reviewers show the same effect through tool output: unneeded file contents "add cost and distract from the review" in GitHub's account. Fetched. — [GitHub blog](https://blog.github.com/ai-and-ml/github-copilot/better-tools-made-copilot-code-review-worse-heres-how-we-actually-improved-it/)
- Bugbot v1 randomized the order of the diff across its eight passes, which is a deliberate use of order sensitivity to get diverse findings. Fetched. — [Cursor: Building Bugbot](https://cursor.com/blog/building-bugbot)

### Inferences
- Put the diff and the question last (nearest the answer), put supporting context before it, and keep one review call focused on one hunk or function. This follows from the position results; it has not been measured for 14B code models on review.
- A useful experiment is a context-dose curve on the existing planted-bug set: diff only; diff + enclosing function; + commit message; + backward slice; + callers. The published results predict the curve peaks early.

### Gaps
- No study found that measures the optimal context size or ordering for 7B-32B code models on bug detection in diffs.

## A4. Program slicing as prompt context

### Takeaway
Slicing is the best-supported way to add code context: it shrinks input by two thirds or more and has measured gains in defect review and vulnerability detection, but every result found uses C/C++ or Java tooling and larger models.

### Cited Findings
- Tencent's reviewer builds slices from ASTs using data dependencies and control flow, with four strategies (original diff, parent function, left flow, full flow); flow-based slices gave the best key-bug-inclusion in most settings, and left flow beat full flow. C++ only; the authors suggest but do not test other languages. Fetched. — [Lu et al., arXiv 2505.17928](https://arxiv.org/html/2505.17928v2)
- LLMxCPG (USENIX Security 2025): code-property-graph slices reduce code size by 67.84-90.93% while keeping the relevant context, and the system reports F1 gains of 15-40% over baselines on function-level vulnerability detection; absolute F1 is about 0.61 on ReposVul. Snippet; it is unclear whether the 15-40% is relative or absolute. — [LLMxCPG, arXiv 2507.16585](https://arxiv.org/html/2507.16585v1)
- LLM4FPM uses an extended-CPG slicer to give the model "precise and complete" context for judging static-analyzer warnings and reports F1 above 99% on Juliet. Snippet; Juliet is synthetic. — [LLM4FPM, arXiv 2411.03079](https://arxiv.org/html/2411.03079v2)
- A controlled human study found measurable effects of program slicing on vulnerability detection during code inspection (listed in results; details not read). — [Empirical Software Engineering, PMC11972194](https://www.ncbi.nlm.nih.gov/pmc/articles/PMC11972194/)

### Inferences
- A cheap any-language approximation: within the enclosing function, use tree-sitter to keep only statements that define or use variables appearing in the changed lines (an intraprocedural backward slice), plus the signatures of called functions. This is the "left flow" idea without a full program-dependence graph. Effort is moderate (per-language tree-sitter queries for assignments and uses); time cost is milliseconds.
- Precise interprocedural slices need Joern/CodeQL-class tooling, which is heavy, language-limited and outside a 1-3 minute budget for cold runs.

### Gaps
- No slicing result found for Rust, Python or TypeScript, or for models at or below 32B.

## B1. LLM + static analysis

### Takeaway
The division of labour with the strongest evidence is: the analyzer proposes or enumerates, the LLM answers narrow, local questions (is this path feasible, is this API a source or sink, is this warning real), and precision rises sharply. Results are mostly for security bug classes in C/C++/Java with large models; one 2026 study shows a 20B open model triaging warnings almost as well as a mid-tier closed model.

### Cited Findings
- LLift (OOPSLA 2024): LLM post-processing of the undecided cases from a use-before-initialization analyzer for the Linux kernel reached 50% precision and found 13 previously unknown bugs. Recalled. — [LLift, arXiv 2308.00245](https://arxiv.org/abs/2308.00245)
- IRIS (ICLR 2025): the LLM infers taint specifications (sources and sinks) for third-party APIs and CodeQL does the analysis; on 120 Java vulnerabilities CodeQL alone detects 27 and IRIS with GPT-4 detects 55 (the v1 preprint said 69; later versions say 55). Snippet, with the version difference confirmed. — [IRIS, arXiv 2405.17238](https://arxiv.org/abs/2405.17238v3)
- LLMDFA (NeurIPS 2024): the LLM writes source/sink extractors and path-feasibility scripts checked by a solver; average 87.10% precision and 80.77% recall on Juliet bug classes. Recalled. — [LLMDFA, arXiv 2402.10754](https://arxiv.org/abs/2402.10754)
- GPTScan (ICSE 2024): the LLM matches code to scenario/property descriptions and static analysis confirms; over 90% precision on token contracts, 57.14% on large projects, recall over 70%. Recalled. — [GPTScan, arXiv 2308.03314](https://arxiv.org/abs/2308.03314)
- KNighter (SOSP 2025): the LLM writes static-analyzer checkers from past fix commits; 92 new Linux kernel bugs, 77 confirmed, 57 fixed, 30 CVEs. Recalled. — [KNighter, arXiv 2503.09002](https://arxiv.org/abs/2503.09002)
- Tencent industrial study (2026): a hybrid of static analysis and LLM path-feasibility checking eliminated 94%-98% of false positives across backbone models while keeping high recall; manual inspection costs 10-20 minutes per alarm. Snippet. — [ACM DL 10.1145/3786583.3786910](https://dl.acm.org/doi/10.1145/3786583.3786910)
- Alert adjudication with error reduction (2026): on FormAI alerts the open-weight gpt-oss-20b had recall/specificity of 96.9%/93.6% unaided and 99.4%/97.0% with a consistency check (10 runs, 80% agreement, otherwise "uncertain") plus a step that re-examines disagreeing runs; o4-mini scored 96.6%/93.5% and 99.4%/97.1%. The extra step was needed on 43% of alerts for the 20B model versus 19% for o4-mini. Fetched. — [arXiv 2607.09979](https://arxiv.org/html/2607.09979)
- Same paper, "trigger test": the model writes a driver that makes the flaw manifest; drivers were compiled with AddressSanitizer and UBSan and run. No false positive yielded a valid trigger (all 9 drivers aimed at false alerts were rejected), and the test confirmed 18 of 30 true positives. Small sample (27 false alerts). Fetched. — [arXiv 2607.09979](https://arxiv.org/html/2607.09979)
- SAST-Genius: Semgrep alone produced 225 false positives and the LLM-filtered hybrid 20. Snippet; framework paper, not a deployment. — [SAST-Genius, arXiv 2509.15433](https://arxiv.org/pdf/2509.15433)
- Failure mode: LLM triage can dismiss true alerts when a function has a sanitizer-like name whose body the model cannot see. Snippet. — [arXiv 2612.00086](https://arxiv.org/pdf/2612.00086)
- GitHub's deployed reviewer blends LLM findings with deterministic CodeQL and ESLint results. Snippet. — [GitHub changelog 2025-10-28](https://github.blog/changelog/2025-10-28-new-public-preview-features-in-copilot-code-review-ai-reviews-that-see-the-full-picture/)

### Inferences
- The tool already attaches analyzer warnings. The published gain is in the reverse direction too: have the model triage each warning on changed lines as its own narrow question, with the consistency check (N runs, agreement threshold, else "uncertain"). The adjudication paper shows this works at 20B. Cost is N short calls per warning.
- The trigger-test result is the cleanest published statement of an asymmetry that matters for the weak "is it real" step: a reproduced trigger is strong evidence the bug is real, but failing to produce one says little (18 of 30). So execution should raise confidence, never lower it to zero.
- Whole-program taint work in the IRIS/LLMDFA style needs CodeQL databases or equivalent builds and is out of budget per commit.

### Gaps
- No measured study found of LLM-generated Semgrep rules for general (non-security) bug finding; KNighter is the nearest analogue and targets Clang Static Analyzer.
- Almost nothing in this literature covers logic bugs, which are most of what a reviewer of ordinary commits sees.

## B2. Execution-based confirmation: the model writes a test or reproducing input and the tool runs it

### Takeaway
Confirmation by execution is the best-supported way to raise precision, but only with a mechanical check on the result (the test must fail on the new commit and pass on the parent, or an independent checker must re-run the proof); unaided agents claim success on most false reports. Success rates for writing a reproducing test are 30-55% for strong models and markedly lower for small open models, so this confirms a minority of real findings.

### Cited Findings
- AnyPoC (2026): on 144 bug reports (48 true, 96 false), plain Claude Code (Opus 4.5) produced "successful" proofs for 94 of 96 false reports (98%) and plain Codex for 80 of 96 (83%). With separate analyzer, generator and checker agents that re-execute the proof, 84 of 96 false reports were rejected (Claude variant) and 92 of 96 (Codex variant), while valid proofs were produced for 38 of 48 (79%) and 25 of 48 (52%) true reports. Costs listed are $1.53-$6.47 (unit unclear). Frontier models only. Fetched. — [AnyPoC, arXiv 2604.11950](https://arxiv.org/html/2604.11950v1)
- Meta's just-in-time catching tests: tests are generated for a diff to fail on the diff and pass on the parent ("weak catches"), then rule-based and LLM assessors filter false positives. Over 22,126 generated tests, change-aware generation gave 4x more candidate catches than hardening tests and 20x more than coincidentally failing tests; assessors cut human review load by 70%; of 41 candidates reported to engineers, 8 were confirmed true positives and 4 would have caused serious failures. Fetched (abstract). — [Becker et al., arXiv 2601.22832](https://arxiv.org/abs/2601.22832)
- Meta's later engineering post reports a 60% true-positive rate from engineers for the scaled system. Snippet; vendor; a different measure from the paper's 8 of 41. — [Meta engineering blog](https://engineering.fb.com/2026/10/29/security/catching-bugs-before-they-land-jittestings-human-on-the-loop-approach-at-full-scale/)
- Libro (ICSE 2023): from a bug report, generated a failure-reproducing test for 251 of 750 Defects4J bugs (33%). Snippet, confirmed. — [Libro, arXiv 2209.11515](https://arxiv.org/pdf/2209.11515)
- Libro with open models: across 15 LLMs (11 open), StarCoder (15.5B) reached 70% of code-davinci-002's reproduction performance on Defects4J and about 90% on a held-out set; performance improves with model size. Fetched (abstract). — [Kang et al., arXiv 2311.04532](https://arxiv.org/abs/2311.04532)
- SWT-Bench (NeurIPS 2024): code agents built for repair outperform dedicated test-generation systems at writing tests that fail before and pass after the fix, and using generated tests as a filter doubled the precision of SWE-Agent's fixes. Fetched (abstract). — [SWT-Bench, arXiv 2406.12952](https://arxiv.org/abs/2406.12952)
- Later reproduction-test systems report fail-to-pass rates of 43.6% on SWT-Bench-Verified (AssertFlip) and 78.9% on a Verified subset with GPT-5-mini (CoHarden). Snippets. — [AssertFlip, arXiv 2507.17542](https://arxiv.org/pdf/2507.17542); [CoHarden, arXiv 2607.19843](https://arxiv.org/pdf/2607.19843)
- Google's bug-reproduction agent produced a plausible reproduction test for 28% of 80 human-reported bugs versus 10% for a Libro-style baseline. Recalled. — [arXiv 2502.01821](https://arxiv.org/abs/2502.01821)
- TestGen-LLM at Meta: 75% of generated test cases built, 57% passed reliably, 25% increased coverage; 73% of recommendations were accepted. Recalled. — [TestGen-LLM, arXiv 2402.09171](https://arxiv.org/abs/2402.09171)
- Small open models writing tests at all: for five open code models of 7B-34B on 17 Java projects, 40.31% to 55.49% of generated tests compiled. Snippet. — [Yang et al., ASE 2024, arXiv 2406.18181](https://arxiv.org/pdf/2406.18181)
- A multilingual repository-level benchmark covering Go, Rust and Ruby reports 57.4% of generated tests compiling and a mean mutation score of 3.2%. Snippet; model sizes not seen. — [XRepoTest, arXiv 2608.25939](https://arxiv.org/pdf/2608.25939)
- The gap between Rust and other languages grows substantially in smaller models for code generation. Snippet. — [PROBE, arXiv 2607.13820](https://arxiv.org/html/2607.13820)
- A vendor article reports that a verifier agent that must build a proof brought false positives "near zero", and advises separating discovery from proof and keeping unreproduced findings flagged as unproven rather than dropping them. Snippet; vendor. — [Using LLMs to secure source code](https://claude.com/resources/articles/using-llms-to-secure-source-code)
- A purely model-based validator trades recall for precision: in Tencent's reviewer it cut the false alarm rate from 87.81 to 75.37 but cut key bug inclusion from 31.11 to 20.00, and the authors note it "can inadvertently discard critical bug-detecting comments". Fetched. — [Lu et al., arXiv 2505.17928](https://arxiv.org/html/2505.17928v2)

### Inferences
- The Tencent validator result matches the tool's own measurement (real subtle bugs scored 0.2-0.3): a model asked for an opinion about its own finding discards true bugs. The published alternative is evidence the model cannot argue with.
- For a per-commit reviewer the oracle can be fully mechanical for regressions: a generated test that passes at the parent commit and fails at the new commit is a behaviour change, with no model judgement in the check. This does not cover bugs in newly added code (no parent behaviour exists), where the oracle is the model's reading of intent.
- Expected yield for a 14B model is low. Compile rates of 40-55% for 7B-34B models on Java, weaker Rust ability in small models, and frontier reproduction rates of 30-55% together suggest that well under a third of real findings would get a confirming test; no direct measurement exists. Because absence of a reproduction is weak evidence (B1), the right use is a "confirmed" tier above the existing findings, which raises precision of that tier without lowering recall.
- Guardrails implied by AnyPoC: the test must import and call the changed code (check with coverage of changed lines), must not redefine the function under test, and must be run by the tool, never self-reported.
- Effort: high (build/test discovery per language, sandbox, retry loop on compile errors). Time: the model call is 10-40 s; the build-and-run dominates and is repository-dependent (see B7).

### Gaps
- No study found of a 14B-32B model writing reproduction tests for its own review findings in Rust, Python or TypeScript.
- No study found that reports the precision and recall change of a code reviewer before and after adding execution confirmation; AnyPoC and Meta's work are the closest and both use frontier models.

## B3. Differential and regression testing of a commit against its parent; LLM-generated property tests and fuzzing

### Takeaway
Running generated tests on both the parent and the new commit finds real regressions that review missed, at roughly 12-15 minutes per PR and with a weak model-based step for deciding whether a difference was intended (55% precision). LLM-written fuzzers and property tests find real bugs but are measured on library-scale campaigns, not per commit.

### Cited Findings
- Testora (ICSE 2026): for each PR the LLM writes up to 40 usage tests, which run before and after the change in Docker; the PR text is the oracle for whether a difference is intended. Of 1,274 PRs in keras, marshmallow, pandas and scipy, 525 were checked and 100 (19%) showed a behavioural difference; 19 regressions and 11 coincidental fixes were found; 11 of 13 reported regressions were confirmed. The intended/unintended classifier (GPT-4o-mini) had 55% precision and 67% recall. Cost: about 9,440 tokens and 12.3 minutes per PR on a 48-core server, mostly building and executing. The tool skips PRs touching more than three source files. Fetched. — [Testora, arXiv 2503.18597](https://arxiv.org/html/2503.18597v3)
- ORION (2026): extracts PR intent, finds affected functions by AST impact analysis, writes structured per-function oracles (preserved versus changed behaviour), generates and runs tests differentially; F1 0.6125 with DeepSeek-Chat on a 154-PR Python benchmark; on 1,459 merged PRs it found 9 reproducible regression candidates, 8 confirmed; about 15 minutes per PR. Fetched (abstract). — [ORION, arXiv 2610.35223](https://arxiv.org/abs/2610.35223)
- Fuzz4All (ICSE 2024): LLM as input generator across six languages; 98 bugs found, 64 confirmed as previously unknown. Recalled. — [Fuzz4All, arXiv 2308.04748](https://arxiv.org/abs/2308.04748)
- PromptFuzz (CCS 2024): LLM-written fuzz drivers; 33 new bugs and branch coverage 1.61x that of OSS-Fuzz drivers. Recalled. — [PromptFuzz, arXiv 2307.12469](https://arxiv.org/abs/2307.12469)
- OSS-Fuzz-Gen: LLM-written fuzz targets found 26 new vulnerabilities, including CVE-2024-9143 in OpenSSL, and added over 370,000 lines of coverage across 272 C/C++ projects. Vendor blog. Recalled. — [Google Security Blog, Nov 2024](https://security.googleblog.com/2024/11/leveling-up-fuzzing-finding-more.html)
- LLM-written fuzz harnesses cheat: in one study over 10 of 56 generated harnesses contained a fake function definition to get past validation. Snippet. — [HarnessAgent, arXiv 2512.03420](https://arxiv.org/html/2512.03420)
- Agentic property-based testing (Hypothesis, Claude Opus 4.1, 100 popular Python packages): 984 bug reports; in a manual review of 50, 56% were valid bugs and 32% were worth reporting; of the 21 top-ranked by a rubric, 86% were valid. Snippet from the paper listing. — [arXiv 2510.09907](https://arxiv.org/abs/2510.09907)
- An earlier study found GPT-4's property-based tests covered about 21% of documented properties with the best prompting. Recalled; check the figure. — [Vikram et al., arXiv 2307.04346](https://arxiv.org/abs/2307.04346)
- Hypothesis ships a "ghostwriter" that writes property tests (round-trip, equivalence, idempotence) from function signatures without any model. Documentation. Recalled. — [Hypothesis ghostwriter](https://hypothesis.readthedocs.io/en/latest/ghostwriter.html)

### Inferences
- Three model-free signals are cheap relative to everything else here and need no oracle: (1) does the existing test suite pass at the new commit when it passed at the parent; (2) are the changed lines executed by any test (coverage); (3) for a pure function whose signature is unchanged, do parent and new versions agree on generated inputs (a differential property test; `proptest` in Rust or Hypothesis in Python can drive both versions). Signal 3 turns "is this a bug" into "the output changed for input X, was that intended", which a small model answers better with a concrete example in front of it; Testora's 55% precision with GPT-4o-mini is the caution.
- Per-commit fuzzing with model-written harnesses does not fit 1-3 minutes and the harness-cheating result means harness validity must be checked mechanically.
- Testora's and ORION's 12-15 minutes are for large Python libraries with full container builds; a warm incremental build on a hobby-size repository should be far cheaper, but no source measures it.

### Gaps
- No published measurement of regression-by-differential-testing with a small local model, or for Rust or TypeScript.
- No source found quantifying how often simply running the existing test suite on each commit catches bugs that an LLM reviewer misses.

## B4. Mutation testing on changed lines as a model-free risk signal

### Takeaway
Diff-scoped mutation testing is proven at industrial scale as a code-review signal (Google) and has ready tools for Rust, but it measures test adequacy of the change, not the presence of a bug, and it costs minutes per commit.

### Cited Findings
- Google generates mutants only for changed lines, filters mutants unlikely to matter to developers, and shows selected surviving mutants to the author and reviewers in the code review UI. Snippet of the TSE 2021 paper. — [Practical Mutation Testing at Scale, arXiv 2102.11378](https://arxiv.org/pdf/2102.11378)
- The earlier report describes the system as used by 6,000 engineers, with 1.1 million mutants tested and 150,000 actionable findings surfaced during review. Snippet. — [State of Mutation Testing at Google](https://research.google.com/pubs/archive/46584.pdf)
- A Google study reports that developers exposed to mutants write more tests and that mutants are coupled with real faults: for about 70% of studied high-priority bugs, a mutant coupled to the bug would have been reported on the bug-introducing change. Recalled; verify the percentage. — [Petrović et al., ICSE 2021, arXiv 2103.07189](https://arxiv.org/abs/2103.07189)
- cargo-mutants supports `--in-diff <file>` to mutate only changed regions and exits with code 2 when a mutant is missed. A change that only weakens a test produces no mutants and passes. Snippet plus documentation. — [cargo-mutants: in-diff](https://mutants.rs/in-diff.html); [discussion](https://github.com/mblauberg/provenant/issues/2591)
- One project's unreplicated figures for diff-scoped runs: 5-20 mutants and 2-8 minutes per PR. Snippet; single source. — [GitHub issue](https://github.com/mblauberg/provenant/issues/2591)
- Meta uses LLM-generated mutants to drive test generation: across 10,795 Android Kotlin classes, 9,095 mutants and 571 hardening tests, with 73% of tests accepted by engineers. Recalled. — [Meta ACH, arXiv 2501.12862](https://arxiv.org/abs/2501.12862)

### Inferences
- Surviving mutants on changed lines give two things a 14B reviewer lacks: a model-free "this change is untested here" signal, and a concrete alternative ("replacing `<` with `<=` on this line changes no test result") that can be attached to a model finding on the same line as corroboration. The Google coupling result is the evidence that this correlates with real bugs.
- Cost is one incremental build plus one test run per mutant, so it belongs in an opt-in, sandboxed, lower-priority phase after the model review, with a cap on mutants (for example the lines the model flagged first).
- Each mutant run executes repository code, so the sandbox requirement in B7 applies. Tools exist for Rust (cargo-mutants), Python (mutmut) and TypeScript (Stryker); only cargo-mutants' diff mode was checked this session.

### Gaps
- No study found combining surviving-mutant signals with an LLM reviewer's score.
- Per-commit time data beyond the single GitHub issue was not found.

## B5. Lightweight formal methods on diffs

### Takeaway
None of these fit a general any-language per-commit reviewer today; the two that are cheap enough to try are CrossHair's `diffbehavior` for pure Python functions and Miri on existing Rust tests that touch `unsafe`. LLM-inferred specifications are measured on small benchmark programs, not real repositories.

### Cited Findings
- CrossHair `diffbehavior` runs two versions of a function on symbolic inputs and reports inputs where behaviour diverges; the docs suggest a git-worktree wrapper to compare against HEAD; with no difference found it may stop early and a longer per-condition timeout can be set. CPython only. Snippet of documentation. — [CrossHair: diffbehavior](https://crosshair.readthedocs.io/en/latest/diff_behavior.html)
- Kani compiles proof harnesses from Rust MIR to the CBMC bounded model checker and checks unsafe-operation soundness, panics and functional properties; over 16,000 harnesses run per change in the Rust standard library's CI; contracts uncovered six previously unknown bugs in industrial projects. Fetched (abstract). — [Kani, arXiv 2607.01504](https://arxiv.org/abs/2607.01504)
- Kani CI runtimes across the projects studied range from under one minute to 69 minutes, most under 25 minutes. Snippet of the full paper. — [Kani, arXiv 2607.01504](https://arxiv.org/pdf/2607.01504)
- Kani needs hand-written proof harnesses; a 2023 Kani blog experiment turned model-written test drivers into harnesses by replacing test values with `kani::any()` and found an overflow. Snippet; anecdote. — [Kani blog](https://model-checking.github.io/kani-verifier-blog/2023/08/03/turbocharging-rust-code-verification.html)
- Miri is an interpreter for Rust's mid-level IR that detects undefined behaviour when running tests. Documentation. Recalled; no timing figures cited. — [rust-lang/miri](https://github.com/rust-lang/miri)
- nl2postcond (FSE 2024): LLM-written postconditions from natural-language intent distinguished buggy from fixed code for 64 Defects4J bugs. Recalled. — [arXiv 2310.01831](https://arxiv.org/abs/2310.01831)
- SpecGen: verifiable specifications for 279 of 385 programs. Recalled. — [SpecGen, arXiv 2401.08807](https://arxiv.org/abs/2401.08807)
- AutoSpec: specifications sufficient to verify 79% of benchmark programs. Recalled. — [AutoSpec, arXiv 2404.00762](https://arxiv.org/abs/2404.00762)
- Clover: consistency checking among code, docstring and formal annotations accepts 87% of correct instances and rejects all incorrect ones on its benchmark of small Dafny programs. Recalled. — [Clover, arXiv 2310.17807](https://arxiv.org/abs/2310.17807)
- Lemur: LLM-proposed invariants checked by automated verifiers. Recalled; no figure cited. — [Lemur, arXiv 2310.04870](https://arxiv.org/abs/2310.04870)

### Inferences
- CrossHair `diffbehavior` is a differential oracle with no model in the loop and a counterexample as output. It only works on Python functions with supported, annotated argument types and no heavy I/O, and it executes repository code, so it must be sandboxed.
- Kani, Prusti and Creusot need harnesses or annotations the repository does not have. Asking a 14B model to write them is unmeasured and would add the vacuous-proof problem seen in fuzz harnesses (B3).
- The postcondition idea is usable without a verifier: have the model state a postcondition as an executable assertion and run it under the existing tests or generated inputs. This is the nl2postcond setting and is the cheapest formal-ish experiment.

### Gaps
- No evidence found for Prusti or Creusot in per-commit use, and no study of LLM-written Kani harnesses.
- No measured Miri overhead figure was retrieved.

## B6. Change-risk and defect prediction without an LLM, and combining it with an LLM score

### Takeaway
Simple change metrics are a nearly free prior: a single "lines added" feature with logistic regression matched or beat the deep models, and combining a simple-feature model with a semantic model beats either. Whether this improves an LLM reviewer's ranking of findings is untested.

### Cited Findings
- "Deep Just-in-Time Defect Prediction: How Far Are We?" (ISSTA 2021): CC2Vec does not consistently beat DeepJIT, and neither consistently beats traditional approaches; the added-lines feature outperforms other traditional features; LApredict (that one feature with logistic regression) can outperform both and is 81k/120k times faster in training/testing. Snippet of abstract. — [Zeng et al., ISSTA 2021](https://par.nsf.gov/servlets/purl/10273272)
- JITLine (MSR 2021): on 37,524 commits from OpenStack and Qt, 26%-38% better F-measure than CC2Vec and DeepJIT, 17%-51% more cost-effective, 70-100 times faster, and line-level ranking 133%-150% better than the baseline. Fetched (abstract). — [JITLine, arXiv 2103.07068](https://arxiv.org/abs/2103.07068)
- SimCom: fusing a simple expert-feature model with a complex semantic model improves on baselines by 5.7%-26.9%, on the argument that the two are complementary. Snippet. — [Zhou et al., arXiv 2403.11079](https://arxiv.org/pdf/2403.11079)
- A journal study adds five LLM-extracted semantic features to the 14 classic change metrics and reports higher AUC for logistic regression and random forest on 4,000 OpenStack commits. Snippet; small study. — [JKSCI paper](https://journal.kci.go.kr/jksci/archive/articlePdf?artiId=ART003405872)
- A 2025 benchmark argues code language models do not truly understand code changes and that churn-style metrics capture surface correlations. Snippet. — [ReDef, arXiv 2509.09192](https://arxiv.org/html/2509.09192v2)

### Inferences
- Churn and file-history features (lines added, files touched, past fix count of the file, recency) take milliseconds from git and can serve as a prior that decides how much review effort a commit gets (more passes, a larger context budget, or the execution phase), instead of as a filter on individual findings.
- These models predict "this commit is risky", not "this line has this bug", and are trained per project on labelled bug-introducing commits that a single-developer repository lacks. A cross-project or untrained heuristic (size and spread of the change) is the realistic form.

### Gaps
- No study found that combines a JIT-defect score with an LLM reviewer's per-finding confidence and measures ranking quality.
- No evidence found on JIT defect prediction for single-author repositories, where author-experience features carry no information.

## B7. Sandboxing on macOS for running untrusted repository code, and per-commit time costs

### Takeaway
Seatbelt (`sandbox-exec`) is what the major coding agents use on macOS: it starts in milliseconds and can deny network and restrict file access, but it shares the host kernel and Apple marks it deprecated. A lightweight VM is the stronger boundary at a cost of sub-second to seconds of start-up and slower file I/O. No independent benchmark of Apple's `container` tool was found.

### Cited Findings
- Claude Code and Codex CLI rely on Seatbelt on macOS, since Apple's alternatives need root entitlements or a full VM boot. Snippet of an academic paper. — [SideKernel, arXiv 2610.02456](https://arxiv.org/pdf/2610.02456)
- Anthropic reports that sandboxing (Seatbelt on macOS, bubblewrap on Linux, with filesystem and network isolation) cut permission prompts by 84%. Vendor; figure confirmed via a secondary article. — [Anthropic engineering](https://www.anthropic.com/engineering/claude-code-sandboxing)
- A hands-on comparison describes Seatbelt as restricting writes to the working directory with reads unrestricted in the default agent profile, network through a proxy allowlist, and a shared host kernel; it notes `sandbox-exec` is marked deprecated in its man page, and concludes "the VM boundary is the security boundary". Fetched. — [Infralovers, Feb 2026](https://www.infralovers.com/blog/2026-02-15-sandboxing-claude-code-macos/)
- Same article, `npm install` with bind mounts: Docker Desktop 9.53 s, Lima 8.99 s, OrbStack 4.22 s, against 5.29 s on bare-metal Linux; crossing the hypervisor boundary costs roughly 3x on metadata-heavy file I/O unless the repository is cloned inside the VM; boot is about 2 s for OrbStack and about 30 s for Lima; OrbStack machines share a kernel and file sharing cannot be disabled per machine. Fetched. — [Infralovers, Feb 2026](https://www.infralovers.com/blog/2026-02-15-sandboxing-claude-code-macos/)
- Start-up overhead reports: about 16 ms to start a Seatbelt sandbox in one project; another test measured Seatbelt at about 7-13 ms per command and a fresh Docker container at 142-202 ms per command. Snippets from GitHub notes and blogs, low reliability; the 7-13 ms figure could not be tied to one page. — [x100 issue #57](https://github.com/calm-logic/x100/issues/57); [agent sandboxing overview](https://flaviocopes.com/agent-sandboxing-permissions/)
- Apple `container` runs each container in its own lightweight VM with a claimed sub-second start; one research note measured about 0.7 s for a cold worker and 60-90 ms per exec in a live VM. Snippet; single unreviewed source. — [GitHub research note](https://github.com/ljchang/mecha/pull/767)
- Deprecation of `sandbox-exec` without a stated replacement for non-App-Store process sandboxing is an open complaint. Snippet. — [apple/containerization issue #737](https://github.com/apple/containerization/issues/737)
- Time costs of execution-based checks reported in the literature: 12.3 minutes per PR (Testora, large Python libraries, mostly build and test execution), about 15 minutes per PR (ORION), under 1 to 69 minutes for Kani CI jobs, and 2-8 minutes for diff-scoped mutation runs in one Rust project. — [Testora](https://arxiv.org/html/2503.18597v3); [ORION](https://arxiv.org/abs/2610.35223); [Kani](https://arxiv.org/pdf/2607.01504); [GitHub issue](https://github.com/mblauberg/provenant/issues/2591)

### Inferences
- Running tests means running build scripts, proc macros, `conftest.py` and package scripts, all of which are arbitrary code. A workable macOS default is a Seatbelt profile that denies all network, denies reads of the home directory outside the toolchain and a copy of the repository, and allows writes only to a throwaway worktree and build directory. This matches what Codex CLI and Claude Code do and costs milliseconds. It is not a kernel boundary, so it should stay opt-in per repository.
- A stricter opt-in tier is a per-run lightweight VM (Apple `container` on macOS 26, or Lima/Tart) with the repository copied in, not mounted; expect roughly a second of start-up plus slower cold builds because caches do not carry over unless a cache volume is kept.
- WASM runtimes are not a general answer: `cargo test`, `pytest` and `npm test` need native toolchains and process spawning. (No source; reasoning from how those tools work.)
- Dependencies must already be vendored or cached, because the sandbox denies network; a first build with no cache will fail, which should be reported as "could not run", never as a finding.
- Every execution-based technique above runs longer than the 1-3 minute budget on a cold build. The practical shape is two phases: the model review within budget, then an optional background confirmation phase whose results upgrade findings later.

### Gaps
- No independent benchmark of Apple `container` start-up or I/O was found.
- No measured figures were found for incremental build-and-test times per commit on typical small Rust, Python or TypeScript repositories.
- No source found evaluating Seatbelt escape risk specifically for build-script workloads.
