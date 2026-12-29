# Local model choice for bug-finding on an M2 Max with 32 GB (state as of 23 December 2026)

Reading notes for the report writer:

- Research only. Nothing was downloaded or run. Every throughput figure for this exact machine is either an old measured 7B row, a modelled estimate, or my own extrapolation, and is labelled as such.
- Source reliability is uneven. Model cards, arXiv papers, official docs and release notes are the strong sources. The two code-review leaderboards with small open models are vendor blog posts (Kodus, Qodo) with an LLM judge and mostly single runs. Sites such as llmcheck, modelfit and "best local LLM" guides are low reliability and are marked.
- Items older than mid-2025 are tagged **[pre-mid-2025, possibly superseded]**.
- Two model names appear in sources that I could not trace to a vendor page ("Inkling 2 Mini", "Laguna S 2.1"). They are listed under Gaps, not recommended.

## 1. Which open-weight models fit in about 20-24 GB at a usable quantization?

### Takeaway
The realistic step up from the 9 GB 14B model is a dense 24-31B model at 4-bit (15-20 GB): Qwen3.8-27B or Qwen3.6-27B, Gemma 4 31B, or Devstral Small 2 24B. The newest release, Qwen4-35B-A3B (4 December 2026), is listed at 36-37 GB on Ollama and does not fit this machine.

### Cited Findings

Candidate table (sizes are Ollama library tag sizes unless stated; Ollama pages mostly do not state the quantization of the default tag):

| Model | Released | Params | Size on disk | Licence | Thinking | Fits 20-24 GB? |
|---|---|---|---|---|---|---|
| qwen2.5-coder:14b (current) | late 2024 **[pre-mid-2025]** | 14B | 9.0 GB | not shown on the page | no | yes |
| qwen2.5-coder:32b | late 2024 **[pre-mid-2025]** | 32B | 20 GB | not shown on the page | no | yes, tight |
| qwen3-coder:30b | "1 year ago" on the page | 30B total, 3.3B active (MoE) | 19 GB | not shown | no (tools only) | yes |
| devstral-small-2:24b | "1 year ago"; needs Ollama 0.13.3+ | 24B dense | 15 GB | Apache 2.0 | not listed | yes, comfortably |
| qwen3.6:27b | April 2026 | 27B dense (28B in Hub metadata) | 18-19 GB (MLX tag 19 GB) | Apache 2.0 | on by default | yes |
| qwen3.6:35b (35B-A3B) | 2026 | 35B total, 3B active | 23 GB | not shown | yes | borderline |
| qwen3.8:27b | 14 August 2026 | 27B dense | 18-19 GB (MLX tag 19 GB) | Apache 2.0 (secondary source) | on by default | yes |
| qwen4:35b-a3b | 4 December 2026 | 35B total, ~3B active | 36-37 GB at Q4_K_M / NVFP4 | Apache 2.0 | off / low / high (default) / xhigh | **no** |
| gemma4:12b | by April 2026 | 12B | 7.7-8.0 GB | Apache 2.0 | yes | yes |
| gemma4:26b (26B A4B, MoE) | by April 2026 | 26B total, 4B active | 16-19 GB | Apache 2.0 | yes | yes |
| gemma4:31b | by April 2026 | 31B dense | 19-20 GB | Apache 2.0 | yes | yes, tight |
| qwq:32b | early 2025 **[pre-mid-2025]** | 32B | 20 GB | not shown | always reasons | yes, tight |
| deepseek-r1:14b / :32b (Qwen2.5 distills) | early 2025 **[pre-mid-2025]** | 14B / 32B | 9.0 GB / 20 GB | MIT | always reasons | yes |

Sources for the table rows:

- qwen2.5-coder sizes 7b 4.7 GB, 14b 9.0 GB, 32b 20 GB, 32K context — [Ollama library: qwen2.5-coder](https://ollama.com/library/qwen2.5-coder)
- qwen3-coder:30b is 19 GB, 30B total / 3.3B active, 256K context, tools only; the 480B variant needs 250 GB+ — [Ollama library: qwen3-coder](https://ollama.com/library/qwen3-coder)
- Devstral Small 2: 24B, 15 GB, Apache 2.0, vision + tools, SWE-bench Verified 65.8% on the Ollama page — [Ollama library: devstral-small-2](https://ollama.com/library/devstral-small-2); a July 2026 guide quotes 68.0% and "weights 15 GB" — [Kilo blog, 29 July 2026](https://blog.kilo.ai/p/the-best-local-coding-models-for). The two SWE-bench figures conflict; neither was reconciled against the vendor card.
- Qwen3.6-27B: April 2026, dense, 64 layers alternating Gated DeltaNet and gated attention blocks, vision encoder, Apache-2.0, 262,144-token native context, thinking on by default and switched off with `enable_thinking: False`; the `/think` and `/nothink` soft switches are not supported — [Hugging Face: Qwen/Qwen3.6-27B](https://huggingface.co/Qwen/Qwen3.6-27B)
- qwen3.6 tags: 27b 18-19 GB, 35b 23 GB, `27b-mlx` 19 GB, `35b-mlx` 23 GB — [Ollama library: qwen3.6](https://ollama.com/library/qwen3.6)
- Qwen3.8-27B: released 14 August 2026, Apache 2.0, dense 27B, 64 layers of which only 16 use full softmax attention; quantized sizes 2-bit about 11-13 GB, 4-bit about 17-19 GB (Q4_K_M GGUF about 17 GB), 6-bit about 24 GB, 8-bit about 31 GB, BF16 about 56 GB — [NYU Shanghai RITS write-up, 17 August 2026](https://rits.shanghai.nyu.edu/ai/qwen3-8-27b-one-gpu/) (secondary source; I did not reach the official card)
- qwen3.8 tags: `27b` 18-19 GB, `27b-mlx` 19 GB, 256K context, tagged vision / tools / thinking, "on by default and can be disabled per request", with `reasoning_effort` and `preserve_thinking` — [Ollama library: qwen3.8](https://ollama.com/library/qwen3.8)
- Qwen4-35B-A3B: `35b-a3b` 37 GB, `35b-a3b-q4_K_M` 37 GB, `35b-a3b-nvfp4` 36 GB (MLX), BF16 114 GB; Apache 2.0; thinking levels xhigh, high (default), low, off; 1M context — [Ollama library: qwen4](https://ollama.com/library/qwen4). Release date 4 December 2026 — [TechNode, 4 December 2026](https://technode.com/2026/12/04/alibaba-opens-qwen4-35b-a3b-with-multimodal-input-and-million-token-context/). A vendor benchmark write-up says that counting n-gram embeddings its weights total about 57B, which explains the size — [Kodus benchmark, 11 December 2026](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)
- Gemma 4: five sizes (E2B, E4B, 12B, 26B A4B, 31B), Apache 2.0 — [Gemma 4 model card](https://ai.google.dev/gemma/docs/core/model_card_4). Tag sizes 12b 7.7-8.0 GB, 26b 16-19 GB, 31b 19-20 GB, all with thinking and tools — [Ollama library: gemma4](https://ollama.com/library/gemma4)
- qwq:32b is 20 GB, 40K context, "the reasoning model of the Qwen series" — [Ollama library: qwq](https://ollama.com/library/qwq)
- deepseek-r1:14b is 9.0 GB and :32b is 20 GB; both are distills onto Qwen-2.5 bases; MIT licence — [Ollama library: deepseek-r1](https://ollama.com/library/deepseek-r1)

Other models named by sources but not sized by them:

- Qwen3-Coder-Next (February 2026) is 80B total / 3B active and is placed at 46-48 GB+, so it is out of range — [Kilo blog](https://blog.kilo.ai/p/the-best-local-coding-models-for)
- Cohere North Mini Code 1.0 (30B total, 3B active, MoE, "reported to be verbose") and NVIDIA Nemotron Cascade 2 30B-A3B (only 6 of 52 layers use full attention, KV cache 1.5 GB at 262K) are listed for the 24 GB tier; no file sizes or licences given — [Kilo blog](https://blog.kilo.ai/p/the-best-local-coding-models-for)
- The same guide rates Qwen 3.6 35B-A3B as "weaker than the 27B dense model" and says VRAM figures for 20-40B models assume Q4 — [Kilo blog](https://blog.kilo.ai/p/the-best-local-coding-models-for)

Memory beyond the weights:

- Qwen3.8-27B KV cache is estimated at about 0.5 GB for 8K tokens and about 2 GB for 32K (community estimates, unverified) — [NYU Shanghai RITS write-up](https://rits.shanghai.nyu.edu/ai/qwen3-8-27b-one-gpu/)
- Devstral Small 2 context is expensive: all 40 layers hold a KV cache, 40 GB at 262K — [Kilo blog](https://blog.kilo.ai/p/the-best-local-coding-models-for)
- A modelled (not measured) estimate for Qwen 3.6-27B Q4_K_M puts total RAM at about 18.3 GB for 8K context and about 19.9 GB for 32K — [llmcheck (low reliability, modelled)](https://llmcheck.net/models/qwen-36-27b-on-m2-max/)

### Inferences
- At a 16K window, a 27B dense Qwen at 4-bit should need roughly 19-20 GB in total (17-19 GB weights plus about 1 GB of KV cache, interpolating the community figures). That leaves 12-13 GB for the rest of the machine, inside the stated budget but with no room for a second large model.
- Only 4-bit (perhaps 5-bit) is feasible for the 27-32B class here; 6-bit is about 24 GB for the 27B before any context, and 8-bit is about 31 GB.
- Devstral Small 2 at 15 GB is the only strong newer model that leaves real headroom; by proportion its KV cache at 16K would be about 2.4 GB (40 GB x 16/262), total about 17-18 GB.
- The current 14B model is two full generations old. Even at the same memory, Gemma 4 12B (8 GB) is a newer-generation alternative, although no bug-detection evidence for it was found.

### Gaps
- I did not find late-2026 information for IBM Granite code models, StarCoder successors, Microsoft Phi, Meta Llama or Mistral Small. No source surfaced them as contenders for code review at this size; that is absence of evidence, not a finding that they are worse.
- "Inkling 2 Mini" appears in Ollama release notes ([Ollama releases](https://github.com/ollama/ollama/releases)) and one guide as an Apple-silicon coding model, but I found no vendor card, size, or licence.
- Licences for Qwen2.5-Coder, Qwen3-Coder, QwQ and Qwen3.6-35B-A3B were not shown on the pages I read and were not re-verified.
- The official Qwen3.8-27B and Qwen4 model cards were not reached; their details rest on the Ollama pages and secondary write-ups.
- The quantization of each default Ollama tag is not stated on the library pages.

## 2. What published evidence compares these on bug detection, code review or code reasoning?

### Takeaway
On real-PR bug finding, local-size models are clearly behind large open models (about 18-24% recall against about 50% for the best), which supports "the model is a limit". But the evidence is two vendor leaderboards with single runs, and the same data show the pipeline matters as much at this tier: a multi-pass setup lifted the 27B model from 18.4% to 30.8% recall, and a 35B MoE with 3B active beat several models ten times its size.

### Cited Findings

Code-review leaderboards that include local-size models:

- Kodus benchmark (published 11 December 2026, updated 21 December): 30 real PRs from five repositories, 250 confirmed bugs, LLM judge, each model run once; the article itself says recall carries "confidence intervals of 10 to 20 points" — [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)
- In that benchmark, single-agent mode: Qwen3.8 27B found 46 of 250 bugs (18.4% recall, 69.7% precision, 66 comments); Qwen4 35B A3B found 61 (24.4% recall, 61.6% precision, 99 comments); the best open model (Kimi K3.1 Pro, 2.8T total parameters) found 127 (50.8% recall, 75.2% precision) — [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)
- "Heavy" mode (nine specialist agents whose findings are merged) raised Qwen3.8 27B to 77 bugs (30.8%) and Qwen4 35B A3B to 89 (35.6%), against 139 (55.6%) for the best open model — [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)
- Size did not predict rank cleanly: Qwen4 35B A3B (61 bugs) beat DeepSeek V4 Pro (1.6T parameters, 58 bugs) and MiniMax M3 (428B, 37 bugs); Qwen3.8 27B beat MiniMax M3 — [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)
- Note a discrepancy: a search snippet of an earlier version of the same post said 236 confirmed bugs; the page as fetched says 250.
- Qodo benchmark (12 October 2026): 125 PRs, 703 known bugs traced back from later fixes, LLM judge; 13 models, none local-size. The weakest entries give a floor: Claude Haiku 4.5 at 30.4% F1 (46.5% precision, 22.6% recall) and an open-weight "Laguna S 2.1" with reasoning off at 27.3% F1 (34.4% precision, 22.7% recall); the best configuration reached 56.8% F1 — [Qodo](https://www.qodo.ai/blog/which-llm-should-review-your-code/)

Academic benchmarks (mostly frontier models, but they bound the task):

- Codit-Bench (1 December 2026): 516 bug-finding tasks from 39 repositories, static reasoning only; 11 LLMs average 25.83% pass (range 12.02% to 48.06%); bug-fixing pass rates exceed bug-finding by about 50 points; traces show models "usually read the buggy code but fail to recognize its incorrect behavior, especially when triggers combine multiple conditions" — [arXiv 2612.01110](https://arxiv.org/abs/2612.01110)
- CRBugBench (9 October 2026, 1,000 open-source plus 800 proprietary review tasks, human-verified bugs): the best agent catches 71.9% of bugs in its top-5 comments, up from 47.7% for the previous-generation model about five months earlier; agents do worse on complex changes and bugs needing non-local reasoning; exploration-nudging prompts add up to 5.8% for about 10% more cost — [arXiv 2610.13668](https://arxiv.org/abs/2610.13668)
- A single-organisation preprint (154 confirmed issues, eight model versions from five providers): no single model exceeded about 64% recall on code, and a typical model caught about half — [Zenodo 20519585](https://zenodo.org/records/20519585)
- ContextCRBench (ICSE '26) evaluated four closed and four open models and found textual context yields larger gains than code context alone — [arXiv 2511.07017](https://arxiv.org/abs/2511.07017v1) (from the search summary; paper not read in full)

Same-family size scaling on code critique **[pre-mid-2025, possibly superseded]**:

- CodeCriticBench (February 2025), overall basic-critique accuracy: Qwen2.5-Coder-7B 57.95, 14B 59.00, 32B 61.67; Qwen2.5-Chat-14B 59.98, Chat-32B 63.98; QwQ-32B-Preview 57.35; DeepSeek-R1-Distill-Qwen-32B 72.49. Bug-identification accuracy: Coder-7B 61.00, Coder-14B 62.25 (32B not reported in that table). The paper says "performance generally improves with more parameters" — [arXiv 2502.16614](https://arxiv.org/html/2502.16614)
- The same paper notes DeepSeek-R1 and o1-Preview "underperform on Easy to Medium data, likely due to overthinking" — [arXiv 2502.16614](https://arxiv.org/html/2502.16614)

Vendor-reported coding scores (generation and agentic tasks, not review):

- Qwen3.6-27B card: SWE-bench Verified 77.2 (Qwen3.5-27B 75.0, Qwen3.6-35B-A3B 73.4, Gemma4-31B 52.0); LiveCodeBench v6 83.9 (Gemma4-31B 80.0, Qwen3.6-35B-A3B 80.4); SWE-bench Pro 53.5; Terminal-Bench 2.0 59.3 — [Hugging Face: Qwen/Qwen3.6-27B](https://huggingface.co/Qwen/Qwen3.6-27B)
- Qwen3.8-27B against Qwen3.6-27B: SWE-bench Pro 61.7 vs 53.5; LiveCodeBench v6 90.3 vs 83.9; Terminal Bench 2.1 73.0 vs 63.4 — [NYU Shanghai RITS write-up](https://rits.shanghai.nyu.edu/ai/qwen3-8-27b-one-gpu/)
- Gemma 4: LiveCodeBench v6 80.0% for 31B and 77.1% for 26B A4B (Gemma 3 27B without thinking: 29.1%); Codeforces ELO 2150 and 1718; no coding figures for 12B — [Ollama library: gemma4](https://ollama.com/library/gemma4)
- Qwen2.5-Coder-32B: Aider 73.7, MdEval 75.2 **[pre-mid-2025]** — [Ollama library: qwen2.5-coder](https://ollama.com/library/qwen2.5-coder)

### Inferences
- The hypothesis "a stronger model is the limit" is supported in direction: across both leaderboards recall roughly doubles from local-size to the largest open models, and CRBugBench shows a single model generation moving top-5 bug catch from 47.7% to 71.9%.
- It is not supported that a local swap alone fixes it. The best local-size results on real PRs (18-24% single pass, 31-36% multi-pass) are in the same band as the tool's current 28% recall on planted bugs, and those two numbers are not comparable (different bugs, different judge). A measured A/B on the tool's own held-out set is the only way to know.
- Within one model family and generation, doubling size bought little on critique accuracy (14B to 32B: +2.7 points; 7B to 14B bug identification: +1.25 points). The large jumps came from a newer generation or a reasoning-trained variant (R1 distill +8.5 points over its own Qwen2.5-32B chat base). So "newer and reasoning-trained" looks like a better bet than "same family, bigger".
- Codit-Bench's failure description (model reads the buggy code but does not recognise the wrong behaviour) matches the tool's symptom of subtle logic bugs being scored unlikely at verification. That is a capability limit, not a retrieval limit.
- Precision at this tier is 62-70% for single-agent review of real PRs, below the tool's 81%. A swap may trade precision for recall.

### Gaps
- No peer-reviewed benchmark was found that scores 12-32B local models on bug detection in code changes in 2026. The only direct evidence is the Kodus post (vendor, one run, LLM judge).
- No result of any kind for Gemma 4, Devstral Small 2, Qwen3-Coder-30B or Qwen3.6-27B on a code-review or bug-detection benchmark.
- CRUXEval, DebugBench, CodeReviewer and Aider polyglot results for the 2026 local models were not found.
- I did not find a case where a larger local model was shown to be worse at bug detection than a smaller one; the nearest are the Kodus size inversions among large models and QwQ-32B-Preview scoring below Qwen2.5-Coder-14B on CodeCriticBench (57.35 vs 59.00).
- All of these score free-form review comments. None evaluates the tool's method (many yes/no questions scored by token probability).

## 3. Does thinking / reasoning mode help defect detection in small models, and what happens to logprobs?

### Takeaway
More reasoning tends to raise recall and lower precision with little net F1 change on frontier models, and there is no controlled on/off study for local-size models. For a logprob-scored pipeline the bigger risk is that the answer token after a reasoning trace is overconfident, so the yes-probability stops ranking findings well.

### Cited Findings

Effect on review quality:

- Qodo's sweep (model fixed, reasoning level varied): for one model recall rose from 41.4% to 49.2% while F1 stayed 48.7% vs 48.4%, cost rose from $0.18 to $0.51 per PR and median time from 101 s to 224 s; for another, F1 fell from 56.8% (high) to 54.0% (xhigh) as precision dropped to 54.4%; for a small model F1 was flat (30.3% vs 30.4%). Their summary: raising reasoning usually increases recall and lowers precision — [Qodo, 12 October 2026](https://www.qodo.ai/blog/which-llm-should-review-your-code/)
- Codit-Bench reports that greater reasoning effort, measured by step counts and token use, offered no consistent benefit for bug finding — [arXiv 2612.01110](https://arxiv.org/pdf/2612.01110) (this sentence came from a search snippet of the paper; the abstract page does not contain it)
- A blog benchmark reported extended thinking adding 3.2 points of recall and 2 points of F1 for one model — [dev.to (low reliability)](https://dev.to/rahulxsingh/claude-sonnet-45-code-review-benchmark-aig)
- CodeCriticBench **[pre-mid-2025]**: the reasoning distill DeepSeek-R1-Distill-Qwen-32B scored 72.49 against 63.98 for its non-reasoning base Qwen2.5-Chat-32B, but QwQ-32B-Preview scored 57.35; reasoning models "underperform on Easy to Medium data, likely due to overthinking" — [arXiv 2502.16614](https://arxiv.org/html/2502.16614)
- Zero-shot vulnerability detection **[pre-mid-2025]**: a "Think & Verify" prompt cut ambiguous responses from 20.3% to 9.1% while raising accuracy — [arXiv 2503.17885](https://arxiv.org/abs/2503.17885v1)
- VulnLLM-R: a 7B model trained specifically for vulnerability reasoning is reported to beat many larger open and commercial reasoning models, and the authors argue that scaling size or data alone does not yield effective vulnerability reasoning — [arXiv 2512.07533](https://arxiv.org/abs/2512.07533)
- A code-generation (not review) study found that increasing reasoning fixes simple logic errors but creates more complex, harder-to-detect ones — [Sonar blog](https://www.sonarsource.com/blog/how-reasoning-impacts-llm-coding-models/)

Thinking behaviour of the candidate models:

- Qwen3.6-27B thinks by default; recommended output budget is about 32,768 tokens for most queries; non-thinking mode has its own sampling settings (temperature 0.7, top_p 0.80, presence_penalty 1.5) — [Hugging Face: Qwen/Qwen3.6-27B](https://huggingface.co/Qwen/Qwen3.6-27B)
- Qwen3.8-27B accepts `reasoning_effort` low / medium / xhigh, and a reviewer noted a tendency to overthink simple problems — [NYU Shanghai RITS write-up](https://rits.shanghai.nyu.edu/ai/qwen3-8-27b-one-gpu/)
- Qwen4-35B-A3B generated about 175 million output tokens in one independent test suite, nearly double the median for similar models — [search summary of Qwen4 coverage; see TechNode](https://technode.com/2026/12/04/alibaba-opens-qwen4-35b-a3b-with-multimodal-input-and-million-token-context/) (secondary; exact article not isolated)

Logprobs and calibration with reasoning:

- Models trained with reinforcement learning on verifiable rewards become "extremely overconfident"; the authors argue decision tokens act as extraction steps that pull the decision out of the reasoning trace and do not carry confidence information; a calibration-aware method cut expected calibration error by up to 9 points — [arXiv 2601.13284](https://arxiv.org/abs/2601.13284)
- Token log-probabilities track answer evidence and correctness, whereas verbal (stated) confidence tracks the decision to commit; this held for reasoning models too — [arXiv 2606.29490](https://arxiv.org/abs/2606.29490)
- Reasoning models gave better verbalised confidence calibration than non-reasoning counterparts in 33 of 36 settings — [arXiv 2505.14489](https://arxiv.org/html/2505.14489v2)
- Ollama's API has separate `think` (boolean or model-defined level) and `logprobs` / `top_logprobs` request fields, and returns thinking text in a separate `thinking` field; the docs say nothing about how logprobs behave with thinking models — [Ollama API docs](https://docs.ollama.com/api/generate.md)
- llama.cpp's server can cap thinking with `--reasoning-budget N` ("0 for immediate end, N>0 for token budget") and toggle it with `--reasoning on|off|auto` — [llama.cpp server README](https://raw.githubusercontent.com/ggml-org/llama.cpp/master/tools/server/README.md)

### Inferences
- For the many short yes/no probes, thinking should stay off: the published evidence says the post-reasoning answer token is a poor confidence signal, and the logprob-over-stated-confidence finding supports keeping the current design of reading the token probability directly.
- Thinking is plausible for the few structured-JSON calls per commit, or as a second-stage check on findings the probe scores as borderline. Budget matters: at an extrapolated 13-17 tokens/s for a 27B dense model on this machine (section 5), 1,000 thinking tokens cost about 60-75 s, so only a handful of thinking calls fit in a two-minute review.
- The Qwen 3.6/3.8 non-thinking mode is a different sampling regime with a presence penalty recommended; for logprob reads at temperature 0 this should not matter, but it has to be checked that disabling thinking through Ollama really yields the answer token first.
- The recall-up, precision-down pattern means thinking is better used on the finding side than the verifying side, if at all.

### Gaps
- No controlled thinking-on versus thinking-off study for any local-size model on bug or defect detection was found.
- No source on whether Ollama returns usable logprobs for the answer tokens of a thinking model, or on logprob calibration of the Qwen 3.x / Gemma 4 families specifically.
- An unverified secondary report says an Ollama issue (August 2026) had `think: false` on a Gemma 4 MLX model returning an empty message; I could not open the issue.
- The Codit-Bench reasoning-effort statement should be confirmed in the full paper before it is quoted.

## 4. Quantization: how much do Q4 vs Q5/Q6/Q8 change accuracy, and is bigger-at-lower-bits better?

### Takeaway
From 4-bit upward the measured loss is a fraction of a point and smaller than the gain from a larger or newer model, so a bigger model at Q4 is the better use of 20 GB than the 14B at Q8. No study measures what quantization does to yes/no token probabilities, which is the quantity this pipeline depends on.

### Cited Findings
- llama.cpp formats on Llama-3.1-8B-Instruct (January 2026), aggregate downstream score against an FP16 baseline of 69.47: Q8_0 69.41, Q6_K 69.23, Q5_K_M 69.36, Q4_K_M 69.15, Q4_K_S 69.17, Q3_K_M 68.07, Q3_K_S 65.49. WikiText-2 perplexity: FP16 7.32, Q8_0 7.33, Q4_K_M 7.56, Q3_K_S 8.96 — [arXiv 2601.14277](https://arxiv.org/html/2601.14277)
- The same paper calls Q4_K_S the "natural balanced default" and notes Q6_K and Q8_0 are dominated on its Pareto frontier — [arXiv 2601.14277](https://arxiv.org/html/2601.14277)
- A study of eight models across 2- to 8-bit K-quants on MMLU-Pro, CRUXEval (code comprehension) and MuSR found higher precision generally improves performance with diminishing returns, effects vary by model and task, and larger models are more resilient to aggressive quantization — [arXiv 2605.19645](https://arxiv.org/abs/2605.19645)
- Code generation studies: quantization "preserves functional correctness" for CodeLlama and DeepSeekCoder under AWQ — [arXiv 2507.09665](https://arxiv.org/abs/2507.09665); across GPTQ, AWQ, QuIP#, AQLM, BitsAndBytes and GGUF on Qwen2.5-Coder and CodeLlama, results depend on the method, with QuIP# degrading most on complex prompts — [arXiv 2607.14181](https://arxiv.org/abs/2607.14181)
- A code-completion study found Q4_K_M retains fp16 quality for a 3B model (64.7% vs 64.4%) while Q2_K is catastrophic (0.0%) — [arXiv 2605.04894](https://arxiv.org/pdf/2605.04894) (from a search snippet)
- A practitioner guide warns tool-call formatting may degrade at Q4 on long agentic tasks and suggests trying Q6 — [Kilo blog (anecdotal)](https://blog.kilo.ai/p/the-best-local-coding-models-for)
- For comparison, model size within a family: Qwen2.5-Coder 14B to 32B gained 2.67 points of critique accuracy **[pre-mid-2025]** — [arXiv 2502.16614](https://arxiv.org/html/2502.16614)
- NVFP4, the format Ollama's MLX path introduced, is described by Ollama as intended to preserve accuracy while cutting memory; a press report says it used roughly half the VRAM of Q8_0 at comparable accuracy — [Ollama blog](https://ollama.com/blog/mlx); [NYU Shanghai RITS write-up citing heise](https://rits.shanghai.nyu.edu/ai/qwen3-8-27b-one-gpu/)

### Inferences
- Moving the current 14B from Q4 to Q8 (about 9 GB to about 16 GB) would be expected to buy about 0.1-0.3 points on general tasks. Spending the same memory on a 24-27B model at Q4 buys a model generation and about twice the parameters. Cross-study, bigger-at-Q4 wins.
- Below 4 bits the loss grows quickly (Q3_K_M -1.4, Q3_K_S -4.0), so a 3-bit 32B squeezed to leave more headroom is not attractive.
- Because the pipeline reads probabilities, not just the argmax, the perplexity shift at Q4 (7.32 to 7.56) hints that probabilities move a little even when accuracy does not. Thresholds tuned on one quantization should be re-tuned after any change of model or quantization.

### Gaps
- No direct head-to-head of a larger model at Q4 against a smaller model at Q8 on a code reasoning or bug-detection benchmark was found.
- No study of quantization effects on logprob calibration or on yes/no token probability ranking.
- No quantization study on the 2026 hybrid-attention Qwen architecture (Gated DeltaNet layers) or on NVFP4 versus Q4_K_M for code tasks.
- The CRUXEval per-format numbers in arXiv 2605.19645 were not extracted (abstract only).

## 5. Runtime on Apple Silicon: Ollama vs llama.cpp server vs MLX

### Takeaway
A 27B dense model at 4-bit should decode at roughly 13-20 tokens/s on an M2 Max, about half the speed of the 14B, and cold-processing a 16K prompt would take on the order of 1.5-2 minutes, so prefix caching decides whether the time budget holds. Ollama documents logprobs, JSON-schema output and a cached-token counter; whether logprobs work on its newer MLX engine is undocumented, and llama.cpp's server is the most explicitly documented fallback for every required feature.

### Cited Findings

Measured throughput on this chip class (small model only):

- llama.cpp's Apple Silicon table, Llama 7B, tokens/s (prompt processing / generation). M2 Max 38-core GPU: F16 755.67 / 24.65; Q8_0 677.91 / 41.83; Q4_0 671.31 / 65.95. M2 Max 30-core GPU: F16 600.46 / 24.16; Q8_0 540.15 / 39.97; Q4_0 537.60 / 60.99. Memory bandwidth 400 GB/s for both. For comparison M4 Max 40-core: Q4_0 885.68 / 83.06 — [llama.cpp discussion #4167](https://github.com/ggml-org/llama.cpp/discussions/4167) (table maintained since 2023 at an old commit, possibly superseded by faster builds)

Estimates and anecdotes for larger models (lower reliability):

- A modelled estimate gives about 20 tokens/s for Qwen 3.6-27B Q4_K_M under MLX on an M2 Max, described by the site as "a figure from its published bandwidth model, not a measured run", typical error ±9% — [llmcheck](https://llmcheck.net/models/qwen-36-27b-on-m2-max/). A search snippet of the same site showed 17 tokens/s; the two disagree.
- A community entry reports 4.4 tokens/s generation for Qwen2.5-Coder-32B under oMLX on an M2 Max 64 GB at 4K context (quantization not seen) — [oMLX community benchmarks](https://omlx.ai/benchmarks/lfnuo81z) (search snippet only; an outlier)
- MoE models are much faster: Qwen3-Coder-30B-A3B at about 130 tokens/s under MLX and 43 under Ollama's llama.cpp path on an M4 Pro 64 GB; Qwen3.5-35B-A3B on an M4 Max at 130 (MLX), 89.4 (raw llama.cpp) and 43.5 (Ollama) — [yage.ai, 31 March 2026 (blog)](https://yage.ai/share/mlx-apple-silicon-en-20260331.md)
- The same write-up estimates MLX's real decode edge over raw llama.cpp at about 1.4-1.8x (up to 3x on MoE, about 1.4-1.6x on dense), says MLX's weakness is prefill, and cites community testing where at 30K+ context MLX generation was about 50% slower than llama.cpp with flash attention; on a 650-token prompt on an M1 Max, MLX spent 94% of its time in prefill — [yage.ai](https://yage.ai/share/mlx-apple-silicon-en-20260331.md)
- A contrary result from a search summary: on a 24 GB M4 Mac mini with a 9B model, Ollama's default tag (27.3 tokens/s) beat mlx-lm (21.3) and LM Studio (20.1), partly because the default tag used speculative drafting — [Towards AI (member-only, via search summary)](https://pub.towardsai.net/i-tested-ollama-vs-lm-studio-on-the-same-mac-one-quietly-doubled-its-speed-ad8dcb6a89f7)

Ollama:

- Request fields `logprobs` (boolean) and `top_logprobs` (integer); response `logprobs` array with `token`, `logprob`, `bytes`, `top_logprobs`; `format` accepts `"json"` or a JSON schema object; `think` accepts a boolean or model-defined level; response includes `prompt_eval_cached_count` ("Number of prompt tokens read from the cache"); `keep_alive` controls unloading — [Ollama API docs](https://docs.ollama.com/api/generate.md)
- Logprobs were added to both the native and OpenAI-compatible APIs in v0.12.11 — [release note mirror](https://newreleases.io/project/github/ollama/ollama/release/v0.12.11-rc1)
- Ollama moved to MLX on Apple silicon in preview on 30 March 2026 (v0.19): decode 58 to 112 tokens/s and prefill 1,154 to 1,810 tokens/s on Qwen3.5-35B-A3B (hardware not named); the preview said users "should have a Mac with more than 32GB of unified memory" and supported one model; the cache is reused across conversations with snapshots at selected points in the prompt — [Ollama blog](https://ollama.com/blog/mlx)
- Ollama routes by model format: GGUF goes to llama.cpp (Metal), safetensors to MLX — [yage.ai](https://yage.ai/share/mlx-apple-silicon-en-20260331.md)
- By December 2026 (latest v0.40.25, 19 December): MLX tags exist for Qwen 3.5/3.6/3.8, Qwen4 and Gemma 4; v0.40.17 lets Apple silicon serve multiple requests at once; v0.40.22 pages inactive MLX conversations to disk so prompts are not reprocessed and sets thinking levels from model capabilities; several releases mention draft (speculative) models on MLX; v0.40.23 speeds up Qwen4, Qwen 3.6 and 3.5 on Apple silicon. None of the listed notes mention logprobs on MLX — [Ollama releases](https://github.com/ollama/ollama/releases)

llama.cpp server:

- `n_probs` returns top-N token probabilities per generated token; `post_sampling_probs` returns probabilities after the sampling chain; `json_schema` and `grammar` constrain output; `cache_prompt` defaults to true ("Re-use KV cache from a previous request if possible"); `--cache-reuse N`, `--cache-ram N` (default 8192 MiB), `--slot-save-path` with save / restore / erase endpoints; `-np` parallel slots with continuous batching — [llama.cpp server README](https://raw.githubusercontent.com/ggml-org/llama.cpp/master/tools/server/README.md)
- Speculative decoding via `--spec-type` (`draft-simple`, `draft-eagle3`, `ngram-mod`, `ngram-cache`) and `-md` draft model; the old `--draft-max` flag has been removed — [llama.cpp server README](https://raw.githubusercontent.com/ggml-org/llama.cpp/master/tools/server/README.md)
- The README warns that prompt caching can make results nondeterministic — [llama.cpp server README](https://raw.githubusercontent.com/ggml-org/llama.cpp/master/tools/server/README.md)

MLX servers:

- mlx-lm's server gained `chat_template_kwargs` and `top_logprobs` support (PR #829) — [mlx-lm releases](https://github.com/ml-explore/mlx-lm/releases); its prompt cache is an LRU structure with checkpoints saved for user prompts — [DeepWiki: mlx-lm HTTP server](https://deepwiki.com/ml-explore/mlx-lm/3.3-http-server)
- A 2026 benchmark paper found mlx_lm silently ignored `response_format` (both JSON modes) until fixed — [arXiv 2604.18566](https://arxiv.org/pdf/2604.18566) (search snippet)
- MLX has floating-point nondeterminism where batch-size changes can shift numerical results — [yage.ai](https://yage.ai/share/mlx-apple-silicon-en-20260331.md)
- MLX used about 13% less memory than GGUF for one 30B MoE model (34.7 vs 40 GB) — [yage.ai](https://yage.ai/share/mlx-apple-silicon-en-20260331.md)

### Inferences
Extrapolated throughput for this machine. These are my own estimates, scaling the measured M2 Max 7B rows (generation at Q4_0 61-66 tokens/s, prompt processing 540-670 tokens/s) by parameter count, on the llama.cpp path; treat as ±30%:

| Class | Q4 size | Generation (tokens/s) | Prompt processing (tokens/s) | Cold 16K prompt |
|---|---|---|---|---|
| 14B dense (current) | 9 GB | about 28-30 | about 245-305 | about 55-65 s |
| 24B dense (Devstral Small 2) | 15 GB | about 17-19 | about 150-190 | about 85-105 s |
| 27B dense (Qwen 3.6 / 3.8) | 17-19 GB | about 15-17 | about 135-170 | about 95-120 s |
| 31-32B dense (Gemma 4 31B, Qwen2.5-Coder 32B) | 19-20 GB | about 12-14 | about 110-140 | about 115-145 s |
| 26-35B MoE with 3-4B active | 16-23 GB | several times faster than dense (no M2 Max figure) | unknown | unknown |

- The modelled 17-20 tokens/s MLX figure for a 27B is consistent with this table once the claimed 1.4x MLX decode edge on dense models is discounted.
- A single yes/no probe generates one or two tokens, so its cost is almost entirely prompt processing of the uncached suffix. If a 12-15K commit prefix is cached once and each probe adds a few hundred tokens, a 27B model spends about 2-3 s per probe; forty probes is about 1.5-2 minutes, before the one-off cold prefix and the JSON calls. The current budget therefore roughly halves in probe count, or needs parallel slots.
- Prompt-prefix caching is the feature that matters most, and its behaviour differs by engine: llama.cpp reuses the KV cache by longest common prefix per slot; Ollama's MLX engine adds snapshots and disk paging; MLX's raw prefill is its weak spot. Verify with `prompt_eval_cached_count` rather than assume.
- The MLX preview's "more than 32 GB" guidance was written for a 35B MoE model at 23+ GB. The 19 GB `27b-mlx` tags may run on 32 GB, but that is untested here and no source confirms it.
- Because the MLX runner's logprobs support is undocumented, the safe plan is to test `logprobs` on an `-mlx` tag first and fall back to the GGUF tag (llama.cpp engine) or to `llama-server` directly, where `n_probs`, `json_schema`, `cache_prompt` and slots are all documented.
- A MoE model with 3-4B active parameters (Gemma 4 26B A4B at 16-19 GB, Qwen3-Coder-30B at 19 GB) is the way to keep the 14B's speed or better at higher total capacity. The quality evidence is mixed: one guide calls the Qwen 3.6 MoE weaker than the 27B dense, while Kodus found the Qwen4 MoE ahead of Qwen3.8 27B.
- Speculative decoding helps long generations, not one-token probes; it is relevant only to the JSON calls and any thinking output.

### Gaps
- No measured tokens/s for any 24B, 27B or 32B model on an M2 Max 32 GB from a reliable source. Every figure above for that class is modelled or extrapolated.
- No documentation on whether Ollama's MLX runner returns logprobs, or honours JSON-schema `format`, for the `-mlx` tags.
- LM Studio's support for logprobs, schema output and cache reuse was not researched to a citable source.
- mlx-lm JSON-schema constrained decoding is unconfirmed.
- The Ollama "MLX performance" follow-up post returned 404, so its statement that dropped reasoning tokens break cache reuse for thinking models is known only from a search summary.
- Prompt-processing speed for the hybrid linear-attention Qwen 3.x models may not scale like a standard transformer; no measurement found.

## 6. Is using two different models (one to find, another to verify) shown to help?

### Takeaway
Two different models find partly different errors, and adding one review from a different model beat adding a second review from the same model in the one controlled experiment found. But a weak second model added nothing over same-model review, so on this hardware a small cross-check is unlikely to help unless the second model is at least as strong as the first.

### Cited Findings
- Controlled experiment (October 2026; 30 artifacts, 150 planted errors, 900 review sessions, three models from two developers): a top-tier cross-model reviewer was not significantly different in F1 from same-model review in a fresh session; the two found partly different errors (Jaccard 41.2%); one same-model review plus one cross-model review matched more planted errors than two same-model reviews (56.7% vs 42.7%, Holm-adjusted p = .006), but not significantly more than two reviews by the top-tier cross-model reviewer, so model difference and reviewer capability are confounded; "a lightweight cross-model reviewer scores no higher than same-model review" — [arXiv 2610.01471](https://arxiv.org/abs/2610.01471) (single author, data on request only)
- Single-organisation preprint (June 2026): 87 of 154 confirmed defects (56.5%) were found by exactly one of eight model versions; median cross-family Jaccard about 0.37; coverage rose from 33.6% to 57.1% when a second, different-provider model was added, with diminishing returns after; no false-positive rates reported; the author declines to claim that repeated passes vary or that newer versions detect more — [Zenodo 20519585](https://zenodo.org/records/20519585) (not peer reviewed)
- Majority-vote ensemble for vulnerabilities (DVDR-LLM): a consensus threshold reduces false positives in verification but increases false negatives in detection — [arXiv 2512.12536](https://arxiv.org/html/2512.12536v1)
- A meta-reviewer that aggregates and filters comments from multiple reviewers is used to cut noise in a defect-focused review system — [arXiv 2505.17928](https://arxiv.org/html/2505.17928v2) **[May 2025, pre-mid-2025]**
- Same model, more passes: Kodus's nine-specialist "heavy" mode lifted Qwen3.8 27B from 46 to 77 bugs found and Qwen4 35B A3B from 61 to 89 — [Kodus](https://dev.to/kodus/open-source-llms-for-code-review-2026-benchmark-5503)

### Inferences
- The union of two different models raises recall; requiring agreement raises precision and lowers recall. The tool's weak side is recall (28%), so the useful arrangement is a second finder of a different family, with verification kept strict, not a second verifier.
- A strong-verifier arrangement (14B finds, 27B verifies) is the one the evidence least supports as a cross-model effect: the gain would come from the verifier simply being stronger, and the finding stage, where recall is lost, would be unchanged.
- Memory rules out holding a 14B (9 GB) and a 27B (18-19 GB) together inside 20-24 GB. Two models means sequential load and unload per commit, and losing the prefix cache at each swap. Pairs that do fit together: the current 14B plus Gemma 4 12B (about 17 GB), or Devstral Small 2 (15 GB) plus Gemma 4 12B (about 23 GB).
- Multi-pass specialisation with one model gave a larger measured lift (+67% bugs for the 27B) than any cross-model figure found, and needs no second model in memory.

### Gaps
- No study of cross-model verification using local-size models, and none using logprob-scored yes/no verification.
- The controlled study's models are not named on the abstract page; its "lightweight reviewer" may still be far stronger than a 12-14B local model.
- No measurement of false-positive rates for the union-of-models approach.

## 7. Embedding or reranker models that run locally for retrieving related code

### Takeaway
Qwen3-Embedding and Qwen3-Reranker (0.6B to 8B, sub-gigabyte to 4.7 GB) are the most-cited local options and are in the Ollama library; small code-specific encoders such as CodeRankEmbed (137M) are the lightweight alternative. Evidence that rerankers help code retrieval is mixed, so this needs a test on the tool's own repositories.

### Cited Findings
- Qwen3-Embedding: 0.6B (1024-dim), 4B (2560-dim), 8B (4096-dim), all 32K context with adjustable output dimension; matching Qwen3-Reranker 0.6B / 4B / 8B; reranker MTEB-Code scores 73.42 / 81.20 / 81.22; the repository references June 2025 material — [QwenLM/Qwen3-Embedding](https://github.com/QwenLM/Qwen3-Embedding) (June 2025, at the edge of the "possibly superseded" line)
- Ollama tags: `qwen3-embedding:0.6b` 639 MB, `:4b` 2.5 GB, `:8b` 4.7 GB — [Ollama library: qwen3-embedding](https://ollama.com/library/qwen3-embedding)
- CodeRankEmbed: 137M-parameter bi-encoder, 8192-token context, MIT licence, trained on the CoRNStack contrastive code data — [Hugging Face: nomic-ai/CodeRankEmbed](https://huggingface.co/nomic-ai/CodeRankEmbed); [CoRNStack paper, arXiv 2412.01007](https://arxiv.org/pdf/2412.01007) **[December 2024, pre-mid-2025]**
- CoREB benchmark (May 2026; text-to-code, code-to-text, code-to-code; eleven embedding models, five rerankers): code-specialised embeddings dominate code-to-code retrieval by roughly 2x over general encoders; no single model wins all three tasks; short keyword queries drop every model to near-zero nDCG@10; off-the-shelf rerankers are task-asymmetric (a 12-point swing on code-to-code) and no baseline reranker is net-positive across all tasks — [arXiv 2605.04615](https://arxiv.org/abs/2605.04615)
- That benchmark evaluated Jina code embeddings (0.5B and 1.5B), F2LLM and Qwen3-Embedding among others — [arXiv 2605.04615](https://arxiv.org/pdf/2605.04615) (model list from a search snippet, not the abstract)
- One developer's local test found smaller BGE-small beat larger Nomic and MxBAI models on their code corpus — [Tessera benchmarks (single developer, low reliability)](https://danieliser.github.io/tessera/benchmarks)
- SweRank frames issue localisation as code ranking with a retriever plus reranker — [arXiv 2505.07849](https://arxiv.org/pdf/2505.07849) **[May 2025]** (title and abstract level only)

### Inferences
- The tool's retrieval need is code-to-code (changed function to callers, callees and siblings), the task where code-specialised embeddings showed the largest edge and where off-the-shelf rerankers were least reliable. Start with a code-specific or Qwen3 0.6B embedder and no reranker; add a reranker only if a measured test shows a gain.
- Memory cost is small next to the reviewer model: 0.6 GB for the 0.6B embedder, or about 0.3 GB for a 137M encoder. It can stay loaded beside a 19 GB model.
- CRBugBench's finding that agents fail on bugs needing non-local reasoning and project context ([arXiv 2610.13668](https://arxiv.org/abs/2610.13668)) suggests retrieval of related code is a lever independent of model choice. Static call-graph lookup may serve the same purpose without embeddings; Codit-Bench builds its tasks around a compact call graph for that reason ([arXiv 2612.01110](https://arxiv.org/abs/2612.01110)).

### Gaps
- Per-model CoREB scores were not extracted, so I cannot say which open embedder ranks first on code-to-code.
- Licences for Qwen3-Embedding and Qwen3-Reranker were not shown on the pages read.
- No evidence found that adding embedding retrieval improves bug-detection recall for a local reviewer; the link is inferred from benchmarks on frontier agents.
- Whether Qwen3-Reranker is available as an Ollama tag was not checked; rerankers may need a separate runtime.
