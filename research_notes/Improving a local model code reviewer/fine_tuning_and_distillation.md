# Fine-tuning and distillation for a small local bug-detecting reviewer (state as of December 2026)

Reliability key used below: **[P]** peer-reviewed or arXiv paper read directly; **[D]** official documentation; **[B]** vendor/engineering blog or community guide (lower reliability); **[S]** known only from a search-result summary, not read in full.

Researcher's caveat: page contents were read through a summarising fetch tool. Numbers below were returned by that tool from the cited page; spot-check any number before it goes into a published article.

---

## 1. LoRA/QLoRA on Apple Silicon with MLX (mlx-lm): what fits in 32 GB, how long, pitfalls, and serving a tuned adapter with logprobs

### Takeaway
A 14B model is tunable on a 32 GB Mac only as QLoRA (4-bit base); 32B QLoRA is described as "tight", and neither has an official benchmark. Serving is the awkward part: `mlx_lm.server` loads an adapter per request and returns logprobs, while the Ollama route for a Qwen model means fusing and converting to GGUF yourself, because mlx-lm's built-in GGUF export and Ollama's documented Safetensors-adapter import both exclude Qwen.

### Cited Findings

**What fits and how fast**
- Official mlx-lm docs give one reference point: Mistral-7B on an M1 Max 32 GB, `--batch-size 1 --num-layers 4`, "runs at about 250 tokens-per-second" [D] — [mlx-lm LORA.md](https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/LORA.md)
- Official memory-saving advice, in order: use a quantized base (QLoRA), reduce `--batch-size` (default 4), reduce `--num-layers` (default 16), and shorten examples ("Longer examples require more memory"); `--grad-checkpoint` trades compute for memory [D] — [mlx-lm LORA.md](https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/LORA.md)
- Supported fine-tune types are `lora` (default), `dora`, `full`; data formats `chat`, `tools`, `completions`, `text`; `--mask-prompt` computes loss on the completion only (for chat data, the final message) [D] — [mlx-lm LORA.md](https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/LORA.md)
- A community guide (published Feb 2026, updated 27 Nov 2026) gives a table: 32 GB → LoRA on 8B–14B, QLoRA on 14B–32B "(tight)". It states Qwen 2.5 14B needs ~24 GB for LoRA and ~12 GB for QLoRA, and 32B QLoRA ~20–25 GB. The same guide elsewhere says a 14B LoRA needs "~14-18GB", so it contradicts itself [B] — [InsiderLLM guide](https://insiderllm.com/guides/fine-tuning-mac-lora-mlx/)
- Same guide: 8B LoRA throughput ~250 tok/s on M1 Max 32 GB, ~200 on M2 Pro 16 GB, ~320 on M3 Max 48 GB; an example log on a 32 GB Mac shows 0.89–0.93 it/s (~285–296 tok/s); a 500-iteration run over 300 examples takes about 15–45 minutes; NVIDIA GPUs are quoted at ~800–1,500 tok/s for the same job. It gives **no** speed figures for 14B or 32B [B] — [InsiderLLM guide](https://insiderllm.com/guides/fine-tuning-mac-lora-mlx/)
- Same guide's knobs: `--iters` 300–600 for 200–500 examples; batch size 2 or 1 under pressure; `--num-layers` 8 or 4; `--grad-checkpoint` "adds ~30% training time"; keep examples under ~3,500 tokens; hold out 10–15% as `valid.jsonl` [B] — [InsiderLLM guide](https://insiderllm.com/guides/fine-tuning-mac-lora-mlx/)

**Pitfalls**
- Memory pressure turning red in Activity Monitor means swap and training "crawls"; an initial loss above 10 suggests a chat-template mismatch; only Hugging Face-format (safetensors) models can be trained, not GGUF [B] — [InsiderLLM guide](https://insiderllm.com/guides/fine-tuning-mac-lora-mlx/)
- mlx-lm's built-in GGUF export is restricted: "GGUF support is limited to Mistral, Mixtral, and Llama style models in fp16 precision" — so not Qwen [D] — [mlx-lm LORA.md](https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/LORA.md)
- A cautionary data point on long inputs: a QLoRA run of Llama 3.1 8B with sequences up to 22,000 tokens on one A100 took "roughly two weeks" [P] — [DRS-OSS](https://arxiv.org/html/2511.21964v1)

**Serving with logprobs**
- `mlx_lm.server` exposes `/v1/chat/completions`; a request may carry an `adapters` field ("A string path to low-rank adapters. The path must be relative to the directory the server was started in") and a `logprobs` field ("any value between 1 and 10, inclusive"); the response carries `token_logprobs`, `tokens`, `top_logprobs`. The docs warn the server "is not recommended for production as it only implements basic security checks" [D] — [mlx-lm SERVER.md](https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/SERVER.md)
- mlx-lm release notes list a server change "support chat_template_kwargs and top_logprobs" (PR #829); latest release seen was v0.31.3 [S] — [mlx-lm releases](https://github.com/ml-explore/mlx-lm/releases)
- Ollama added logprobs to its native and OpenAI-compatible APIs in v0.12.11 (`"logprobs": true`, optional `"top_logprobs"`); the Go client documents `top_logprobs` 0–20. This is from a third-party mirror of the release notes plus client docs, not the official release page [S] — [release-notes mirror](https://newreleases.io/project/github/ollama/ollama/release/v0.12.11-rc1); [Go API docs](https://pkg.go.dev/github.com/ollama/ollama@v0.13.4-rc1/api)
- Ollama's v0.9.0 import docs describe adapters: Modelfile `FROM <base model name>` + `ADAPTER /path/to/safetensors/adapter/directory`; "Make sure that you use the same base model in the `FROM` command as you used to create the adapter"; frameworks named are Hugging Face, Unsloth and MLX; **supported architectures for Safetensors adapters are Llama, Mistral and Gemma only**; a GGUF adapter uses `ADAPTER /path/to/file.gguf`; `ollama create --quantize` accepted `q8_0`, `q4_K_S`, `q4_K_M` [D, older version] — [Ollama import.md @ v0.9.0](https://cdn.jsdelivr.net/gh/ollama/ollama@0.9.0/docs/import.md)
- **Conflict:** the current Ollama import page as fetched on 23 Dec 2026 contains no adapter section and says "Ollama does not quantize GGUF models during import"; the current Modelfile reference as fetched lists FROM, PARAMETER, TEMPLATE, SYSTEM, LICENSE, MESSAGE, CAPABILITY, REQUIRES and no ADAPTER. Whether ADAPTER was removed, moved, or simply dropped from these pages was not established [D] — [Ollama import (current)](https://docs.ollama.com/import); [Ollama Modelfile (current)](https://docs.ollama.com/modelfile.md)
- The llama.cpp route: `convert_lora_to_gguf.py` converts a PEFT LoRA adapter to GGUF to load beside a GGUF base [B] — [Hugging Face blog: GGUF-my-LoRA](https://huggingface.co/blog/ngxson/gguf-my-lora)
- Fuse-then-convert route from the community guide: `mlx_lm.fuse --model <base> --adapter-path ./adapters --save-path ./fused --dequantize`, then llama.cpp `convert_hf_to_gguf.py ./fused --outtype f16`, then `llama-quantize … q4_k_m`, then a Modelfile with `FROM` the GGUF [B] — [InsiderLLM guide](https://insiderllm.com/guides/fine-tuning-mac-lora-mlx/)
- Ollama shipped an MLX-backed engine for Apple Silicon as a preview in v0.19 (blog dated 30 Mar 2026), with a follow-up performance post dated 11 Jun 2026; one blogger says the preview needs ≥32 GB unified memory [B/S] — [Ollama blog](https://ollama.com/blog/mlx); [Ollama blog follow-up](https://registry.ollama.ai/blog/mlx-performance)

**Rented GPU prices**
- RunPod on-demand listings seen (cached pages disagree, probably different tiers/dates): RTX 4090 24 GB ≈ $0.34/hr (community) to $0.69/hr (secure); A100 80 GB ≈ $1.19–$2.19/hr; H100 80 GB ≈ $2.89–$4.79/hr; billed per second [S] — [RunPod pricing](https://www.runpod.io/pricing)
- Scale reference: R2Vul trained LoRA (r=8, α=16, lr 3e-4, ≤5 epochs) on 18,000 function-level samples for 0.5B–7B students on a single H100 80 GB (training time not reported) [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)

### Inferences
- A 14B model has no measured MLX training throughput in any source found. If it scales roughly inversely with parameter count from the ~250–300 tok/s 8B figure, expect on the order of 100–150 tok/s; then 2,000 examples × 1,500 tokens × 3 epochs (9M tokens) is roughly 17–25 hours on the M2 Max. This is an estimate, not a measurement. The same job on a rented 24–80 GB NVIDIA card would likely cost single-digit to low-double-digit dollars.
- The practical recipe for this project is: train QLoRA against `mlx-community` 4-bit Qwen2.5-Coder-14B with `--mask-prompt`, short examples (diff hunks, not whole files), then **evaluate through `mlx_lm.server` with the `adapters` field and `logprobs`** before attempting any GGUF conversion. That removes conversion as a confound.
- Quantisation mismatch is a real risk: an adapter trained against MLX 4-bit weights and then served on a differently quantised GGUF (Q4_K_M) sees slightly different base weights. No source measured this; the Ollama docs' "same base model" warning points the same way. Re-measure the yes-probability distribution after every format change.
- Since the pipeline reads P("yes") from one token, the training target should put the verdict in the first generated token so a single-token logprob read still works after tuning.

### Gaps
- No official mlx-lm memory or speed benchmark for 14B or 32B QLoRA on 32 GB; only a community guide that contradicts itself.
- Whether current Ollama (late 2026) still supports `ADAPTER`, and whether its MLX engine can load MLX-format LoRA adapters directly, was not established.
- Whether MLX-format adapters convert cleanly with llama.cpp's `convert_lora_to_gguf.py` (which expects PEFT layout) was not confirmed.
- No sourced Unsloth VRAM figures for Qwen2.5-Coder 14B/32B QLoRA.

---

## 2. Does fine-tuning a small LLM as a binary verifier / defect classifier beat prompting? (incl. PrimeVul, DiverseVul, BigVul critiques)

### Takeaway
Fine-tuning a *filter over candidate findings* has worked in industry (ByteDance, Atlassian) and on a clean, balanced academic set (R2Vul: +10 to +19 macro-F1 over chain-of-thought prompting). Fine-tuning a *context-free "is this code/diff defective" classifier* has repeatedly produced models that score well in-distribution and fail on realistic data, because of label noise, leakage and shortcut learning.

### Cited Findings

**Positive evidence (verifier/filter)**
- ByteDance's BitsAI-CR uses two LoRA-fine-tuned stages: RuleChecker proposes issues, ReviewFilter judges them. LoRA rank 128, alpha 256, lr 5e-5, 5 epochs, batch 8, sequence length 8,192. Base is the proprietary Doubao-Pro-32K (size undisclosed) [P] — [BitsAI-CR](https://arxiv.org/html/2501.15134v1)
- BitsAI-CR offline precision: 57.03% without ReviewFilter, 65.59% with it; online ReviewFilter precision rose "from 35.6% to a peak of 75%". Untuned baselines on the same task: Qwen2.5-Coder-32B-instruct 10.14%, DeepSeek-v2.5 9.27%, Doubao-Pro 7.65% [P] — [BitsAI-CR](https://arxiv.org/html/2501.15134v1)
- ReviewFilter training data "mainly comes from" online manual precision annotation; RuleChecker used ~120,000 mined review comments refined to ~18,000 samples each for Go and front-end, 5,000 for other languages [P] — [BitsAI-CR](https://arxiv.org/html/2501.15134v1)
- The paper's own numbers are inconsistent in places (ablation text says 54.50%→67.12%, Table 2 says 57.03%→65.59%) [P] — [BitsAI-CR](https://arxiv.org/html/2501.15134v1)
- Atlassian fine-tuned ModernBERT (encoder, not an LLM) on ~53K LLM-generated review comments labelled by whether the author later changed the commented line. Input is only the comment text. Code resolution rate reached ~40–45% against a human benchmark of ~45%. On rollout to all repos it fell from ~40% to ~33% and recovered to ~40% after retraining on 53K instead of ~10K comments. Fine-tuning "takes a few hours on GPUs". No LLM-judge comparison is reported [B] — [Atlassian engineering blog](https://www.atlassian.com/blog/atlassian-engineering/ml-classifier-improving-quality)
- R2Vul (Qwen2.5-Coder students, 32B teacher), macro-F1 over five languages: chain-of-thought prompting 62.30 (1.5B), 63.79 (7B), 66.48 (32B teacher); sequence-classification fine-tuning (CLS) 71.49 / 72.17 / 75.58 for 0.5B / 1.5B / 7B; SFT with reasoning 75.43 / 76.00 / 74.74; R2Vul (preference tuning on valid vs flawed reasoning) 78.35 / 81.03 / 81.47 [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- Security bug report prediction: fine-tuned models got precision 75% but recall 36% (G-measure 51%); prompted proprietary models got recall 74% but precision 22% (G-measure 77%); fine-tuned inference was "up to 50 times faster" [P, abstract only] — [Evaluating LLMs for Security Bug Report Prediction](https://arxiv.org/abs/2601.22921)
- Review-comment tasks: fine-tuned GPT-3.5 achieved 73.17%–74.23% higher exact match than the same model un-tuned; adding a persona to the prompt lowered exact match by 1.02%–54.17% [S] — [Pornprasit & Tantithamthavorn](https://arxiv.org/abs/2402.00905)

**Negative evidence (defect/vulnerability classification)**
- PrimeVul audit of label accuracy for "vulnerable" samples: BigVul 25%, CodeXGLUE 24%, VulnPatchPairs 36%, CrossVul 47.8%, CVEFixes 51.7%, DiverseVul 60%, PrimeVul 86–92%, SVEN (manual) 94% (starred figures taken from Chen et al.) [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- Exact-copy leakage between splits: CVEFixes 18.9%, BigVul 12.7%, DiverseVul 3.3% [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- StarCoder2 (7B-class) fine-tuned: F1 68.26 on BigVul; trained on BigVul and tested on PrimeVul 3.09; trained and tested on PrimeVul 18.05. Other fine-tuned models on PrimeVul: CodeGen2.5 19.61, CodeT5 19.7, UnixCoder 21.43 [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- Pair-wise test (label both the vulnerable function and its fix correctly): fine-tuned open models 1.06%–3.01%; GPT-3.5 fine-tuned 1.24%; GPT-4 chain-of-thought 12.94%; random guessing 22.70% [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- Training tricks barely helped: class weights raised UnixCoder F1 from 21.43 to at most 26.28 with the false-negative-rate metric unchanged near 89–91; contrastive learning gave 21.73–24.46 [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- Fine-tuned GPT-3.5 "showed a strong bias toward the 1:3 vulnerable-to-benign ratio used in training" [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- A later paper reports the best models reach only 11.94% F1 on DiverseVul [S] — [arXiv 2605.29901](https://arxiv.org/pdf/2605.29901)
- Risse, Liu and Böhme (ISSTA 2025): for more than 90% of functions, vulnerability "cannot be decided without further context"; models reach high accuracy "even when only word counts are available", i.e. from spurious features [S] — [Top Score on the Wrong Exam](https://arxiv.org/html/2408.12986v2)
- Real-Vul: four deep-learning detectors re-evaluated on whole codebases "struggle to perform in a real-world setting" [S] — [Real-Vul](https://arxiv.org/pdf/2407.03093)
- ReDef (13,432 function-level changes with revert-based labels): fine-tuned CodeBERT F1 0.3971, CodeT5+ 0.3771, UniXcoder 0.3757, LoRA-tuned Qwen2.5-7B-Instruct 0.3536. Under counterfactual perturbations F1 moved by at most 1.26%; the authors call this "semantic blindness" and conclude the models rely on superficial cues [P] — [ReDef](https://arxiv.org/html/2509.09192v2)
- Even R2Vul degrades under realistic class balance: at 1:10 vulnerable:safe on Python the raw model has a 38% false-positive rate (591 false positives); getting to 20% needs a threshold of 0.96 and cuts recall to 66.03% [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- A Tencent study on 433 static-analysis alarms got 94–98% false-positive elimination with LLM+static-analysis hybrids **without** fine-tuning, and notes learned false-positive reducers "require massive labeled training data for each bug type" [S] — [Reducing False Positives in Static Bug Detection with LLMs](https://arxiv.org/html/2601.18844v1)

### Inferences
- The project's verification step (claim + diff + quoted evidence → real?) resembles ReviewFilter and R2Vul far more than it resembles PrimeVul-style classification, because the verifier is told *what* to check. That is the setting where fine-tuning has paid off.
- The security-bug-report result is a warning for this project specifically: fine-tuning tends to buy precision and *lose* recall, whereas the stated weakness here is recall on subtle bugs. A fine-tune must be judged on recall at a fixed false-alarm rate, not on accuracy.
- The PrimeVul pair-wise test transfers directly: every training/eval item should come as a pair (buggy diff + claim, corrected diff + same claim). A model that cannot separate the pair has learned surface cues. ReDef's counterfactual check is the same idea for diffs.
- The R2Vul and PrimeVul numbers look contradictory but are not: R2Vul is balanced, function-level and in-distribution, with GPT-4o-filtered labels; PrimeVul is ~3% positive and chronologically split.

### Gaps
- No study was found that fine-tunes a 7B–32B local model specifically as a judge of *LLM-generated bug findings on diffs* and compares it with prompting the same model. BitsAI-CR is the closest and uses a proprietary hosted base.
- BitsAI-CR does not say whether its open-model baselines were fine-tuned, so its 10% vs 57% contrast mixes fine-tuning with taxonomy design.
- Full-text numbers for the Risse and Real-Vul papers were not read directly.

---

## 3. Datasets for training bug detection or review-comment generation

### Takeaway
Real review-comment and SZZ-style corpora are large but noisy (roughly a third of CodeReviewer comments are invalid; SZZ labels are wrong up to half the time), while clean executable bug sets are small (hundreds of bugs). The SWE-bench-derived sets are the largest verified-by-tests sources but are Python-heavy and built for repair agents, not detection.

### Cited Findings

| Dataset | What it is | Size / languages | Licence | Known problems | Source |
|---|---|---|---|---|---|
| CodeReviewer (Microsoft) | Code changes + review comments; three tasks (quality estimation, comment generation, refinement) | "nine popular programming languages"; exact counts not retrieved | not retrieved | Only 64% of sampled training comments valid; a separate estimate found 32% of test comments noisy | [CodeReviewer](https://arxiv.org/abs/2203.09095); [Too Noisy To Learn](https://arxiv.org/html/2502.02757v2) |
| CodeReviewQA | Evaluation benchmark of review comprehension (multiple-choice probes) | 900 manually verified examples, 9 languages (C, C++, C#, Go, Java, JS, PHP, Python, Ruby), 199 repos | not retrieved | Evaluation set, not training data; targets the author's side of review | [CodeReviewQA](https://arxiv.org/abs/2503.16167) |
| ManySStuBs4J | Single-statement bug fixes mined from Java projects | 153,652 single-statement fixes from 1,000 projects; pattern-matched subsets of 10,231 (100 projects) and 63,923 (1,000 projects) | not retrieved | Java only; single-statement only | [ManySStuBs4J paper](https://arxiv.org/abs/1905.13334); [comparison table](https://arxiv.org/abs/2309.06229) |
| Defects4J | Reproducible real Java bugs with tests | 835 bugs | not retrieved | Small; heavily used, so contamination is likely | [comparison table](https://arxiv.org/abs/2309.06229) |
| BugsInPy | Reproducible real Python bugs | 493 bugs, 17 projects | not retrieved | Small | [comparison table](https://arxiv.org/abs/2309.06229) |
| BugSwarm | CI fail-pass pairs in containers | 3,091 pairs in the 2019 paper; later counts differ; Java and Python | not retrieved | Size depends on version | [BugSwarm](https://arxiv.org/abs/1903.06725) |
| SWE-Gym | Real GitHub issue tasks with environments | 2,438 tasks from 11 Python repos; raw companion set 66,894 instances over 358 repos | not retrieved | ~6 TB of environments | [SWE-Gym](https://arxiv.org/html/2412.21139v2) |
| R2E-Gym | Procedurally built tasks from commits | 8.1K problems; 4,578 after removing SWE-bench-overlapping repos (10 repos) | not retrieved | ~4 TB of environments | [R2E-Gym](https://arxiv.org/abs/2504.07164) |
| SWE-smith | Synthetic bugs that break existing tests | 50,137 instances, 128 Python repos | MIT (dataset card) | "no longer actively updated as of 12/14/2025"; bugs are short and local (see Q4) | [SWE-smith dataset card](https://huggingface.co/datasets/SWE-bench/SWE-smith); [paper](https://arxiv.org/abs/2504.21798) |
| SWE-Synth | LLM-agent-synthesised bug-fix pairs with tests and repair traces | size not retrieved | not retrieved | Marked "Work in progress" | [SWE-Synth](https://arxiv.org/abs/2504.14757) |
| BugPilot / FeatAdd | Bugs created unintentionally by an agent adding features | 785 tasks, 86 repos (comparison subset) | paper CC BY 4.0 | Needs a strong agent to generate | [BugPilot](https://arxiv.org/html/2510.19898v2) |
| PrimeVul | C/C++ vulnerable/benign functions, chronological split, paired subset | 6,968 vulnerable + 228,800 benign; 140 CWEs; 755 projects; 5,480 pairs | not retrieved | Security only; ~3% positive | [PrimeVul](https://arxiv.org/html/2403.18624v2) |
| R2Vul dataset | Function-level vulnerability data with valid and flawed reasoning traces | 18,000 samples in C#, JS, Java, Python, C; 93% label correctness on a 100-sample audit | not retrieved | Security only; labels filtered by GPT-4o | [R2Vul](https://arxiv.org/html/2504.04699v2) |
| ReDef | Function-level changes labelled by later reverts | 3,164 defective + 10,268 clean; 22 C/C++ projects; 92/100 audited labels correct | paper CC BY 4.0; dataset licence not stated | C/C++ only | [ReDef](https://arxiv.org/html/2509.09192v2) |
| ApacheJIT | Defect-inducing vs clean commits (SZZ-style) | not stated in the source read | not retrieved | Inherits SZZ noise | [DRS-OSS](https://arxiv.org/html/2511.21964v1) |

- Cleaning CodeReviewer with an LLM classifier (precision 66–85% at spotting valid comments) shrank training data by 25–66% and raised BLEU-4 by 7.5–13% for models tuned on the cleaned set [P] — [Too Noisy To Learn](https://arxiv.org/html/2502.02757v2)
- A 2026 follow-up argues cleaning alone is not enough, pointing to misaligned comment–code pairs and the need for explicit validity criteria [S] — [Rethinking Training Data for Generating Code Review Comments](https://arxiv.org/pdf/2607.25851)
- SZZ noise as summarised by the ReDef authors: only about half of SZZ-identified bug-inducing commits were correct (Herbold et al.); datasets contained on average 14.3% mislabelled instances (Afric et al.); 17.47% of bug-fixing commits are "ghost commits" SZZ cannot trace (Lyu et al.) [P, secondary citations] — [ReDef](https://arxiv.org/html/2509.09192v2)
- Why SZZ mislabels: it blames "the last modifier of the lines changed by a later fix", an assumption broken by renames and refactors [P] — [ReDef](https://arxiv.org/html/2509.09192v2)
- LLM-assisted SZZ variants exist (LLM4SZZ; a confident-learning approach to noisy labels) [S] — [LLM4SZZ](https://arxiv.org/abs/2504.01404); [BIC-Hunter](https://arxiv.org/abs/2605.27880)
- Vulnerability-fix commits "often fix one vulnerability but also make other changes", so function-level labels derived from them are wrong for the surrounding code [S] — [PrimeVul](https://arxiv.org/abs/2403.18624)

### Inferences
- For a verifier, the most useful real data is *paired* (buggy change, fixed change) with a test or revert as proof: ReDef, PrimeVul pairs, Defects4J/BugsInPy, SWE-Gym. Review-comment corpora teach phrasing more than correctness.
- Language mismatch matters: most clean sets are Java, Python or C/C++. Nothing found is Rust-specific.
- Reverting a known fix commit gives a "real planted bug" with ground truth, which is closer to the project's planted-bug eval than SZZ labels and avoids SZZ noise.

### Gaps
- Not found or not verified: RustSec/CVE fix-commit corpora as training sets; CommitBench size/licence; licences for CodeReviewer, Defects4J, BugsInPy, BugSwarm, ManySStuBs4J, SWE-Gym, R2E-Gym, PrimeVul; exact CodeReviewer split sizes; general GitHub review-comment corpora beyond CodeReviewer.
- The SWE-bench base dataset's own size and licence were not looked up.

---

## 4. Synthetic bug injection for training data: realism and transfer to real bugs

### Takeaway
The one direct study of *detectors* trained on synthetic bugs found them near-useless on real code (<10% precision) until a second training phase on real bugs was added. LLM-written bugs are measurably closer to real ones than rule-based mutants, but deliberately injected bugs remain shorter, more local and easier than real bugs.

### Cited Findings
- He, Beurer-Kellner and Vechev (ICML 2022): detectors trained on synthetically injected bugs reach >90% test accuracy yet <10% precision when scanning real repositories; cause is the mismatch between synthetic and real bug distributions. Their fix: train first on synthetic bugs, then on real bugs, with a multi-task hierarchy, focal loss and contrastive learning [S, older; pre-LLM models] — [On Distribution Shift in Learning-based Bug Detectors](https://arxiv.org/abs/2204.10049)
- A 2023 study found models fine-tuned on real bugs underperform on synthetic bugs across all metrics, attributing it to different projects and a different nature of real vs synthetic bugs [S] — [Challenging Bug Prediction and Repair Models with Synthetic Bugs](https://arxiv.org/pdf/2310.02407)
- A 2023 paper notes models trained on synthetic defect data "often perform poorly on real data" and proposes keeping only the most realistic synthetic subset [S] — [Learning Defect Prediction from Unrealistic Data](https://arxiv.org/pdf/2311.00931)
- SWE-smith injects bugs (LLM rewrites, procedural modifications) that break existing tests; 50k instances from 128 repos [P] — [SWE-smith](https://arxiv.org/abs/2504.21798)
- Measured locality of SWE-smith bugs vs FeatAdd bugs: 1.18 vs 2.19 files edited; 8.8 vs 206.5 lines changed. Claude Sonnet 4 resolves 65.9% of SWE-smith bugs but 41.4% of FeatAdd bugs. SWE-smith "skews toward logic and conditional bugs"; intentional injection yields bugs that "lack diversity and are typically far simpler than real-world bugs" [P] — [BugPilot](https://arxiv.org/html/2510.19898v2)
- Training benefit of more realistic bugs (repair agents, Qwen3-32B, SWE-bench Verified pass@1): base mix 49.87; +SWE-smith 50.53; +R2E-Gym 50.73; +intentional agent-injected bugs 49.87; +FeatAdd 51.93. For Qwen3-14B, adding FeatAdd scored 40.40, *below* the 41.13 base mix [P] — [BugPilot](https://arxiv.org/html/2510.19898v2)
- Compute for those runs: SFT on one node of 8 H100s for about 10 hours [P] — [BugPilot](https://arxiv.org/html/2510.19898v2)
- SWE-Synth: an agent trained on its synthetic data reached 15.3% on SWE-Bench Lite vs 13% for one trained on manually curated data [S] — [SWE-Synth](https://arxiv.org/abs/2504.14757)
- LLM mutants vs rule-based mutants on 851 real Java bugs (Defects4J 2.0 + ConDefects): real-bug detection rate for the best LLM setup 91.1% vs Major 66.9%, LEAM 63.9%, μBERT 60.5%, PIT 40.1%; behavioural similarity (Ochiai) 59.8% for the best LLM vs LEAM 32.4% and μBERT 29.3%; best coupling rate 52%. Cost: LLM mutants have worse non-compilable, duplicate and equivalent-mutant rates. Numbers differ between paper versions [P/S, version v5] — [A Comprehensive Study on LLMs for Mutation Testing](https://arxiv.org/html/2406.09843v5)
- A 2026 follow-up (SMART) uses retrieval over real bugs plus fine-tuning to raise validity and coupling of LLM mutants [S] — [SMART](https://arxiv.org/html/2603.24560v1)
- A Princeton thesis perturbed correct code with an LLM to make bug→fix pairs; Llama-3.1-8B fine-tuned on it "nearly matches" a model trained on an equally sized human dataset (repair task) [S] — [Princeton thesis](https://theses-dissertations.princeton.edu/handle/88435/dsp01765374831)
- Agentic vulnerability injection work acknowledges injected bugs limited to single-statement edits "may lack the semantic and contextual richness of real-world vulnerabilities" [S] — [AVIATOR](https://arxiv.org/html/2508.20866v1)

### Inferences
- Positive transfer evidence is almost all for *repair agents* judged by tests. For *detection precision* the only direct evidence (He et al.) is negative for synthetic-only training and positive for synthetic-then-real. A two-phase schedule is the defensible design.
- "Equivalent mutants" are a labelling hazard for a verifier: an injected change that does not alter behaviour, labelled as a bug, teaches false alarms. Synthetic positives should be confirmed by a failing test wherever possible.
- This project's eval suite is itself planted bugs. Training on planted bugs and scoring on planted bugs measures in-distribution skill and will flatter the result; a small real-bug held-out set (reverted fixes) is needed to claim anything general.
- The 14B FeatAdd result (slightly worse than baseline) hints that smaller models benefit less from harder synthetic data; not established.

### Gaps
- No study found that trains a diff-level *detector or verifier* on LLM-injected bugs and reports precision/recall on real bug-introducing commits. A 2025 preprint proposing synthetic vulnerability reviews for fine-tuning review models only "anticipates" gains.
- BugsJS was not researched. No human study rating whether LLM-injected bugs are distinguishable from real ones was found.

---

## 5. Distillation from a stronger teacher into a small local model

### Takeaway
Teacher-written rationales conditioned on a known label, distilled into a small student, is the best-supported recipe: R2Vul's 1.5B student beat its 32B teacher and several frontier models on its own test set. Evidence specific to code *review* distillation is thin and mostly from blogs.

### Cited Findings
- R2Vul: the teacher (Qwen2.5-Coder-32B) is given the true label and writes valid reasoning; flawed reasoning is produced by swapping the label; the student is trained to prefer the valid trace (ORPO preference objective, described as RLAIF plus structured reasoning distillation) [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- Results on its five-language test: R2Vul 1.5B student 81.03 macro-F1 vs teacher with chain-of-thought 66.48, Claude Opus 4 69.19, Claude Sonnet 4 68.95, GPT-4.1 61.62, GPT-4o 60.31; the paper says the student "surpasses its 32B teacher, and even outperforms all proprietary LLMs" [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- Out-of-distribution check (106 manually verified Java functions, 1.5B student): R2Vul F1 86.96, SFT-with-reasoning 81.36, classification-only 66.67 [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- Data scaling: plain SFT "plateaus at around 74%" macro-F1 across data sizes; the preference-trained variant reaches 80.9% at full data [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- R2Vul was later used as a reasoning-based filter stage inside a multi-agent CVE-discovery pipeline [S] — [TitanCA](https://arxiv.org/pdf/2604.17860)
- VulnLLM-R: a 7B reasoning model trained with data selection, reasoning-data generation, filtering and correction; the abstract claims better effectiveness and efficiency than static tools and open and commercial reasoning models, for Python, C/C++ and Java [P, abstract only] — [VulnLLM-R](https://arxiv.org/abs/2512.07533)
- NVIDIA blog: a teacher LLM builds a curriculum and grades a student; LoRA on Llama 3 8B for code-review *severity rating* is reported as an 18% accuracy gain [B] — [NVIDIA developer blog](https://developer.nvidia.com/blog/?p=94078)
- Distilling Step-by-Step: a 770M T5 trained on labels plus LLM-extracted rationales (multi-task) beat few-shot 540B PaLM using 80% of the data; rationales are not needed at test time [P, general NLP, 2023] — [Hsieh et al.](https://arxiv.org/abs/2305.02301)
- Cross-task distillation for review generation (DISCOREV) exists for comment-generation and refinement tasks [S] — [DISCOREV](https://arxiv.org/pdf/2309.03362); [follow-up](https://arxiv.org/pdf/2402.02063)
- An FSE 2025 study of logit distillation for code understanding (including defect detection) into 0.6M–124M RoBERTa students found code-specific pretrained models make better teachers [S] — [Empirical Study of KD for Code Understanding](https://arxiv.org/html/2508.15423v1)
- Caution: a 2026 preprint argues distilled students "often exhibit reduced robustness" and proposes multiple teachers [S] — [arXiv 2603.13213](https://arxiv.org/html/2603.13213v1)
- BitsAI-CR used its LLM to refine mined comments into training data, with manual sampling and annotation on top [P] — [BitsAI-CR](https://arxiv.org/html/2501.15134v1)

### Inferences
- The label-conditioned trick fits planted-bug data exactly: ground truth is known, so the teacher only has to *explain* why a claim is real or not, and never has to be right about the verdict. That removes the usual "teacher is wrong" failure of distillation.
- Privacy: if training data is public code only, sending it to a hosted teacher discloses nothing private, and the user's own code still never leaves the machine at inference time. No source discusses this directly; it follows from the setup.
- R2Vul's teacher is itself a 32B open model, so a hosted frontier teacher is optional; a rented GPU running a 32B open model for labelling is an alternative.
- Contrasting a valid and a flawed rationale for the *same* code is a training-time version of the paired evaluation recommended in Q2 and is the part of R2Vul that produced the gains over plain SFT.

### Gaps
- No peer-reviewed result found on distilling a frontier model into a 7B–32B *general code-review bug finder* with measured recall/precision on real or planted bugs.
- Hosted-model terms of service on using outputs to train other models were not researched and should be checked before publishing a distilled adapter.
- VulnLLM-R's teacher, numbers and weight availability were not confirmed beyond the abstract.

---

## 6. Rationale-then-verdict vs verdict-only fine-tuning for small models

### Takeaway
Rationales help as a *training signal*, less so as an *output format*. The two code-review-relevant data points disagree with the naive "reason first" intuition: ByteDance got its best filter precision from verdict-first-then-reason, and R2Vul's reasoning SFT beat verdict-only at 0.5B and 1.5B but not at 7B.

### Cited Findings
- BitsAI-CR ReviewFilter, three fine-tuning output formats: Direct Conclusion precision 63.27% / recall 77.50% / 1.7 s per sample; Reasoning-First 65.80% / 81.80% / 31.0 s; Conclusion-First 77.09% / 69.00% / 1.7 s. The authors chose Conclusion-First [P] — [BitsAI-CR](https://arxiv.org/html/2501.15134v1)
- R2Vul, reasoning SFT vs classification-only: 75.43 vs 71.49 (0.5B), 76.00 vs 72.17 (1.5B), 74.74 vs 75.58 (7B). Contrastive preference tuning over valid/flawed reasoning beat both at every size (78.35 / 81.03 / 81.47), significant by paired bootstrap p<0.05 [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- Out of distribution the gap widens: 86.96 (R2Vul) vs 81.36 (reasoning SFT) vs 66.67 (classification-only) [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- At 0.5B, chain-of-thought *prompting* without tuning scored 0.0 in every language [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- Distilling Step-by-Step trains rationale prediction as an auxiliary task, so "the rationale is not required in the test time" [P] — [Hsieh et al.](https://arxiv.org/abs/2305.02301)
- Symbolic chain-of-thought distillation: in all but one case, learning with rationales beat label-only distillation; sometimes several sampled rationales per example were needed to beat the label-only baseline [S] — [SCoTD](https://arxiv.org/pdf/2306.14050)
- On PrimeVul pairs, chain-of-thought prompting of GPT-4 (12.94%) stayed below random guessing (22.70%) [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- A 2026 paper on fine-tuning small code models for secure review reports better structured explanations but says it does not establish independent detection, because prompts already contained the verdict [S; arXiv ID looked unusual to the search tool, verify before citing] — [arXiv 2610.35477](https://arxiv.org/pdf/2610.35477)

### Inferences
- For this pipeline, "verdict first, explanation after" is the natural target: it keeps the single-token P("yes") read, costs no extra latency if generation stops after the first token, and is the format that won at ByteDance.
- Verdict-only tuning appears to learn shortcuts more readily (classification-only collapsed out of distribution in R2Vul; PrimeVul classifiers failed pairs). The rationale seems to act as a regulariser.
- At 14B the in-distribution benefit of rationale SFT over verdict-only is uncertain (it vanished at 7B); the contrastive valid/flawed variant is the one with consistent gains.

### Gaps
- No controlled comparison at 14B–32B was found. No study isolates verdict-first vs verdict-last on a public code-review benchmark; BitsAI-CR is one industrial system on internal data.
- A dedicated negative-results paper on rationale fine-tuning was not found.

---

## 7. Calibration after fine-tuning

### Takeaway
Fine-tuning, especially on small datasets, tends to make models overconfident and bakes the training class ratio into the prior. Post-hoc recalibration (Platt/temperature) usually repairs it but must be refit on held-out data and can fail in specific ways; label smoothing and focal loss are the training-time options.

### Cited Findings
- "fine-tuned LLMs often become overconfident especially when fine-tuned on small datasets"; Laplace-LoRA applies a Laplace approximation over LoRA parameters to counter this [P] — [Laplace-LoRA](https://arxiv.org/abs/2308.13111)
- A 2025 paper argues common supervised fine-tuning practice degrades calibration and proposes label smoothing; it also finds temperature scaling and logit capping can push toward overconfidence and cancel the benefit, and that label smoothing is costly for large vocabularies [S] — [Calibrated Language Models and How to Find Them with Label Smoothing](https://arxiv.org/html/2508.00264v1)
- Preference-optimised (DPO-style) models collapse onto one option and become overconfident; a calibration-aware fine-tuning step with an ECE-based regulariser is proposed, with temperature scaling as the baseline [S] — [Restoring Calibration for Aligned LLMs](https://arxiv.org/html/2505.01997v3)
- Prior knowledge drives overconfidence during fine-tuning; CogCalib adjusts training dynamically [S] — [CogCalib](https://arxiv.org/pdf/2505.20903v1)
- One paper reports temperature scaling "often ineffective" in its LoRA adaptation setting [S] — [OpenReview paper](https://openreview.net/pdf/62090795d31a761064a2a08c2b27bc04dc6af1eb.pdf)
- For code models, Platt scaling improved expected calibration error from 0.38 to 0.05 for confidence measures with real signal; but when a measure is poorly aligned with correctness, Platt scaling squashes all confidences to the base rate ("bucket collapse"), and it needs labelled correctness data [S] — [Calibration and Correctness of Language Models for Code](https://arxiv.org/abs/2402.02047)
- A 2026 paper argues a single global Platt scaler is often inadequate for program repair and proposes local Platt scaling [S] — [arXiv 2604.06723](https://arxiv.org/html/2604.06723)
- R2Vul does not train a calibrator; it thresholds a sigmoid of the log-likelihood margin between "vulnerable" and "safe" reasoning prefixes. At 1:1 a threshold of 0.73 cut false-positive rate from 28% to 20% (recall 77.56%); at 1:10 the threshold had to be 0.96 (recall 66.03%) [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- Fine-tuned GPT-3.5 reproduced the 1:3 class ratio of its training data in its predictions [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- Focal loss was one of the components used to make bug detectors work on real distributions [S] — [He et al.](https://arxiv.org/abs/2204.10049)
- DRS-OSS chooses its decision threshold by sweeping on a validation split and fixing it for test; it calls outputs "calibrated" without naming a method [P] — [DRS-OSS](https://arxiv.org/html/2511.21964v1)

### Inferences
- The existing logistic regression on P("yes") is Platt scaling. After any fine-tune it must be refit on data the adapter never saw; the old coefficients will be wrong because the score distribution shifts.
- The threshold depends on the real positive rate (0.73 vs 0.96 in R2Vul). Calibrate on a set with the class balance the verifier actually sees in the pipeline (candidate findings from investigation), not on a balanced synthetic set.
- With ~66 development cases the calibration set is the binding constraint. A fine-tuned verifier needs a separate, larger held-out calibration split, and its reliability on the real eval will still carry wide error bars.
- R2Vul-style preference tuning falls in the family that the alignment-calibration paper warns becomes overconfident; expect to need recalibration if that method is used.
- The stated symptom (subtle real bugs scoring 0.2–0.3) is a *ranking* problem, not only a calibration problem: recalibration is monotone and cannot reorder cases. Only training (or more evidence at inference) can lift those cases above false alarms.

### Gaps
- No study was found measuring calibration of a single-token yes/no logprob readout before and after LoRA tuning on a code task.
- The label-smoothing, CogCalib and OpenReview results are known only from search summaries.

---

## 8. Risks: eval overfitting, contamination, forgetting, licences

### Takeaway
The documented failure modes are leakage between train and test, shortcut learning that survives only in-distribution, and drift when the upstream generator or repo mix changes. With ~66 development cases, overfitting the eval is the most likely way this project fools itself.

### Cited Findings
- Up to 18.9% of test samples were exact copies of training samples in widely used vulnerability benchmarks; PrimeVul uses a chronological split to prevent this [P] — [PrimeVul](https://arxiv.org/html/2403.18624v2)
- Models reach high benchmark accuracy from spurious features, including word counts alone [S] — [Top Score on the Wrong Exam](https://arxiv.org/html/2408.12986v2)
- Fine-tuned change classifiers were insensitive to semantic perturbations of the change (≤1.26% F1 movement) [P] — [ReDef](https://arxiv.org/html/2509.09192v2)
- Distribution drift in production: Atlassian's filter dropped from ~40% to ~33% resolution rate when rolled out to more repos and needed retraining on five times the data; it did hold up when the generating LLM was swapped (GPT-4o → Claude Sonnet 3.5) [B] — [Atlassian engineering blog](https://www.atlassian.com/blog/atlassian-engineering/ml-classifier-improving-quality)
- Meta reports its production diff-risk model "has evolved to a logistic regression" for robustness and speed, while a later engineering post describes a fine-tuned Llama; the public sources disagree on what runs in production [P/B] — [Meta paper](https://arxiv.org/abs/2410.06351); [Meta engineering post](https://engineering.fb.com/2025/08/06/developer-tools/diff-risk-score-drs-ai-risk-aware-software-development-meta/)
- Distilled students can be less robust than their teachers [S] — [arXiv 2603.13213](https://arxiv.org/html/2603.13213v1)
- CodeReviewQA was built partly to "mitigate data contamination risks" in review benchmarks [S] — [CodeReviewQA](https://arxiv.org/abs/2503.16167)
- Licences confirmed: Qwen2.5-Coder-14B-Instruct is tagged "apache-2.0"; SWE-smith dataset card lists MIT [D] — [Qwen model card](https://huggingface.co/Qwen/Qwen2.5-Coder-14B-Instruct); [SWE-smith dataset card](https://huggingface.co/datasets/SWE-bench/SWE-smith)
- Qwen2.5-Coder-14B's default config covers 32,768 tokens; longer needs YaRN scaling [D] — [Qwen model card](https://huggingface.co/Qwen/Qwen2.5-Coder-14B-Instruct)

### Inferences
- Guardrails that follow from the literature: split by repository and by time, never by random row; keep the held-out set untouched until one final run; generate training bugs from repositories that appear nowhere in dev/validation/held-out; report paired accuracy (buggy vs fixed) alongside recall and precision.
- If the same person and the same prompts wrote both the eval's planted bugs and the synthetic training bugs, the model can learn the planting style. Use a different generator, or real reverted fixes, for at least one test split.
- Catastrophic forgetting matters here because one model serves screening, investigation and verification. A verifier adapter may degrade JSON generation in the investigation step. Loading the adapter only for the verification call (per-request `adapters` in `mlx_lm.server`) avoids the problem; a fused model does not.
- Seven prompt variants were already tried against the same ~66 cases; each further tuned variant evaluated on them increases the chance that an apparent gain is noise.

### Gaps
- No source was found quantifying catastrophic forgetting for LoRA-tuned code models on unrelated code tasks.
- Dataset licences for most corpora in Q3, and per-repository source licences inside them, were not verified. Hosted-teacher output-use terms were not checked.

---

## 9. Published cases of small fine-tuned models matching larger ones on code review / defect detection

### Takeaway
There are several, but each is in-distribution on the authors' own task definition: ByteDance (fine-tuned filter stack vs untuned 32B open model), Meta (13B diff-pretrained beats 34B), R2Vul (1.5B beats its 32B teacher and frontier models), LLaMA-Reviewer (6.7B matches specialised review models). Counter-examples exist where a LoRA-tuned 7B model did no better than CodeBERT.

### Cited Findings
- ByteDance BitsAI-CR: fine-tuned taxonomy-guided system 57.03% precision (65.59% with filter) vs untuned Qwen2.5-Coder-32B-instruct 10.14%; reported >12,000 weekly active users; outdated rate (flagged lines later changed) peaked at 26.7% for Go vs 35–46% for human comments [P] — [BitsAI-CR](https://arxiv.org/html/2501.15134v1)
- Meta: the change-aware "iDiffLlama-13B outperforms iCodeLlama-34B despite being smaller", attributed to pre-training on diffs plus risk-alignment fine-tuning; inputs are diff title, test plan and code changes [S] — [Moving Faster and Reducing Risk](https://arxiv.org/abs/2410.06351)
- Open-source replication: Llama 3.1 8B with a classification head (4-bit QLoRA) on ApacheJIT: F1 0.641, ROC-AUC 0.895, recall 0.84 at precision 0.491; vs CodeReviewer 0.622 / 0.815, JITGNN F1 0.50; gating the riskiest 30% of commits captures 86.4% of defect-inducing ones. No prompting or larger-model baseline [P] — [DRS-OSS](https://arxiv.org/html/2511.21964v1)
- R2Vul: 1.5B student 81.03 macro-F1 vs 32B teacher 66.48, Claude Opus 4 69.19, GPT-4.1 61.62 on its own test set [P] — [R2Vul](https://arxiv.org/html/2504.04699v2)
- LLaMA-Reviewer (ISSRE 2023): LoRA/prefix-tuning the smallest 6.7B LLaMA "equals the performance of existing code-review-focused models" [S, older] — [LLaMA-Reviewer](https://arxiv.org/abs/2308.11148)
- Industrial C# study: CodeReviewer, CodeLlama-7B and DeepSeek-R1-Distill fine-tuned on public plus industrial data; monolingual fine-tuning beats multilingual baselines [S] — [Fine-Tuning Multilingual LMs for Code Review](https://arxiv.org/abs/2507.19271)
- Atlassian: a fine-tuned encoder filter brings LLM review comments to roughly human-level resolution rate (~40–45% vs ~45%) [B] — [Atlassian engineering blog](https://www.atlassian.com/blog/atlassian-engineering/ml-classifier-improving-quality)
- HiThink's SGCR reports 42% developer adoption vs 22% for a baseline LLM in live deployment (specification-grounded, not clearly a fine-tune) [S] — [SGCR](https://arxiv.org/pdf/2512.17540v2)
- Counter-examples: LoRA-tuned Qwen2.5-7B scored F1 0.3536 on ReDef, below CodeBERT's 0.3971 [P] — [ReDef](https://arxiv.org/html/2509.09192v2); a replication on code refinement found ChatGPT best on one dataset and the small CodeReviewer model best on another [S] — [Llama replication study](https://arxiv.org/pdf/2412.02789)
- Tencent's published work in this area found uses prompting plus static analysis, not fine-tuning [S] — [Reducing False Positives in Static Bug Detection with LLMs](https://arxiv.org/html/2601.18844v1)

### Inferences
- The common thread in the wins is narrowing the task: a fixed taxonomy of rules (ByteDance), diff-specific pre-training (Meta), label-conditioned rationales (R2Vul). None shows a small tuned model matching a frontier model at *open-ended* bug finding.
- This project already has a taxonomy (about a dozen defect kinds). BitsAI-CR's 30.92% → 65.59% contrast between "without taxonomy" and taxonomy-guided training suggests training data should be organised per defect kind, with per-kind precision tracked and weak kinds retrained or dropped, as ByteDance does.
- The honest framing for a write-up: "a tuned 14B verifier can beat the untuned 14B, and possibly an untuned 32B, on this eval" is plausible; "matches a frontier model on real bugs" has no support.

### Gaps
- Nothing found for Google's review models or for "Carllm"; these were not located in the searches run. Tencent has no published fine-tuned reviewer in the results.
- Meta's current production model and its numbers are not public in the sources read.
- No published 2025–2026 case of a hobbyist-scale (single Mac or single rented GPU) fine-tune for diff-level bug detection with a rigorous held-out evaluation was found; that absence is itself what would make a small article novel.
