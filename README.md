# AgentHarness Inspector

**Find token waste. Prevent expensive agent loops. Fix inefficient AI workflows.**

A small, local CLI for AI coding-agent traces. It reads normalized traces, or imports **Claude Code** and **OpenAI Codex** session logs directly, and reports where tokens and money go. Then it can fail CI when a run breaks your budget, and suggest rules for `AGENTS.md`, `CLAUDE.md` or `.cursorrules` that cite the steps behind each suggestion. Everything runs **offline with zero API keys**. MIT licensed.

The current release is the **Rust CLI v0.5.0**, shipped as standalone binaries for Linux, macOS and Windows. The **Python v0.3.0** CLI stays available as the reference implementation (`inspect`, `check`, `advise`; it has no `import` command).

## Quick install (Rust v0.5.0 standalone binary)

Each archive contains a single `agentharness` executable (`agentharness.exe` on Windows). No runtime is required.

```bash
# Linux x64
curl -fsSL -o agentharness.tar.gz https://github.com/sandeepvara/agentharness-inspector/releases/download/v0.5.0/agentharness-v0.5.0-x86_64-unknown-linux-gnu.tar.gz && tar xzf agentharness.tar.gz

# macOS Apple Silicon
curl -fsSL -o agentharness.tar.gz https://github.com/sandeepvara/agentharness-inspector/releases/download/v0.5.0/agentharness-v0.5.0-aarch64-apple-darwin.tar.gz && tar xzf agentharness.tar.gz

# macOS Intel
curl -fsSL -o agentharness.tar.gz https://github.com/sandeepvara/agentharness-inspector/releases/download/v0.5.0/agentharness-v0.5.0-x86_64-apple-darwin.tar.gz && tar xzf agentharness.tar.gz
```

```powershell
# Windows x64 (PowerShell)
curl.exe -fsSLO https://github.com/sandeepvara/agentharness-inspector/releases/download/v0.5.0/agentharness-v0.5.0-x86_64-pc-windows-msvc.zip; tar -xf agentharness-v0.5.0-x86_64-pc-windows-msvc.zip
```

Verify downloads against [`SHA256SUMS.txt`](https://github.com/sandeepvara/agentharness-inspector/releases/download/v0.5.0/SHA256SUMS.txt). To build from source or install the Python reference instead, see [Install](#install).

## 30-second walkthrough

The examples below use the sample files in this repository. `examples/traces/` holds **synthetic** demo traces, and `examples/imports/` holds sanitized example session logs. All output is real output from the v0.5.0 release binary; `[...]` marks lines left out.

### 1. See what went wrong and how much it cost

```text
$ agentharness inspect examples/traces/sample_context_bloat.json
AgentHarness Inspector - trace report
========================================
NOTE: this is a SYNTHETIC sample trace, not a real agent run.
File:      examples/traces/sample_context_bloat.json
Run ID:    synthetic-context-bloat-001
Model:     claude-sonnet-4-5 (provider: anthropic)
Task:      Find why tests/test_worker.py fails with TimeoutError and fix it
Steps:     29 (15 LLM calls, 14 tool calls)

Tokens
  Input:   554,000
  Output:  1,735
  Total:   555,735
[...]
Estimated cost
  $1.6880 (price key 'claude-sonnet-4-5': $3.0/1M in, $15.0/1M out)
[...]
Context replay and memory efficiency (estimates from LLM input_tokens)
  Baseline (first LLM call):  2,400 tokens; peak 53,850 at step 28
  History above baseline:     518,000 tokens (sum over LLM calls)
  Replayed input tokens:      500,150 (replay ratio 90.3% of 554,000 LLM input tokens)
  Monotonic steps:            14 of 14 transitions; longest run without a drop: 15 LLM calls
  Compaction events:          0 (tokens dropped: 0)
  Largest context jumps (downstream replay cost = jump x later LLM calls)
      steps 8 -> 10: +19,300 (37.5% of growth) after read_file @ step 9; 9 later LLM call(s), downstream replay up to 173,700
      steps 4 -> 6: +18,400 (35.8% of growth) after read_file @ step 5; 11 later LLM call(s), downstream replay up to 202,400
      steps 6 -> 8: +3,800 (7.4% of growth) after read_file @ step 7; 10 later LLM call(s), downstream replay up to 38,000
  Prompt cache:               51,300 cached of 554,000 input tokens (9.3% hit rate, 15 of 15 LLM calls report cache)
[...]
```

What it shows: 554,000 input tokens at an estimated $1.6880, with 90.3% of that input being re-sent context. Two large `read_file` outputs (steps 5 and 9) account for up to 202,400 + 173,700 = 376,100 downstream replayed tokens, and the context was never compacted.

### 2. Stop the same regression in CI

```text
$ agentharness check examples/traces/sample_context_bloat.json --max-cost 0.50 --max-replay-ratio 0.80
AgentHarness check - CI budget gate
========================================
NOTE: this is a SYNTHETIC sample trace, not a real agent run.
File:    examples/traces/sample_context_bloat.json
Model:   claude-sonnet-4-5
Policy:  [configured] only the thresholds given by flags/--config are evaluated: max_cost=0.50, max_replay_ratio=0.80

  Metric          Actual   Limit       Result
  --------------  -------  ----------  ------
  total_cost_usd  $1.6880  <= $0.5000  FAIL
  replay_ratio    0.9028   <= 0.8000   FAIL

Failures
  FAIL total_cost_usd: total_cost_usd $1.6880 violates the limit (<= $0.5000).
       - 554,000 input + 1,735 output tokens at $3.0/1M in, $15.0/1M out (price key 'claude-sonnet-4-5')
  FAIL replay_ratio: replay_ratio 0.9028 violates the limit (<= 0.8000).
       - 500,150 of 554,000 LLM input tokens were replayed context; 0 compaction event(s), longest run without a context drop: 15 LLM calls
       - jump +19,300 tokens between steps 8 and 10 after read_file (step 9): up to 173,700 downstream replayed tokens
       - jump +18,400 tokens between steps 4 and 6 after read_file (step 5): up to 202,400 downstream replayed tokens

Result: FAIL (0/2 checks passed; failed: total_cost_usd, replay_ratio) - exit code 1
$ echo $?
1
```

Exit codes are `0` pass, `1` budget failed, `2` error. See [docs/ci-gate.md](docs/ci-gate.md) for all thresholds and a GitHub Actions example.

### 3. Get a concrete rule, with the evidence behind it

````text
$ agentharness advise examples/traces/sample_context_bloat.json --target agents-md
## Suggested rules for AGENTS.md (AgentHarness Inspector)
[...]
### 1. Keep large tool outputs out of the context

- **Observed problem:** A single step added +19,300 input tokens (38% of all context growth) and that output stayed in context.
- **Supporting evidence:**
  - Input tokens grew from 25,600 at step 8 to 44,900 at step 10 (+19,300).
  - Tool call(s) between those LLM calls: `read_file` at step 9.
  - The first prompt (baseline) was 2,400 tokens, so this jump added at least one full baseline.
  - Re-sent on the 9 later LLM call(s): up to 173,700 downstream replayed tokens.
- **Suggested behavioral change:** Do not read whole log files into context. Search them first (e.g. grep for the error), then read only the matching lines with a small surrounding range, or the last N lines.
- **Expected benefit:** Removing most of that +19,300-token output would avoid up to 173,700 replayed input tokens on later turns of runs like this one.
[...]
````

This run produced 6 suggestions in total; the full output is shown under [`advise`](#agentharness-advise-tracejson---target-agents-mdclaude-mdcursorrulesjson---json--o-file) below.

### 4. Run it on your own Claude Code or Codex logs

```text
$ agentharness import --source auto examples/imports/claude_code_session.jsonl -o trace.json
Wrote trace.json
```

```text
warning: Possible secret detected in raw input (openai_or_anthropic_api_key) at record 4: sk-p***[redacted, 35 chars]. Stripped from normalized output.
```
(printed to `stderr`)

`--source auto` detected the Claude Code format. The resulting `trace.json` is privacy-first: raw prompts, responses and tool outputs are left out, and only the metadata needed for diagnostics is kept:

```json
  "import_metadata": {
    "privacy_mode": "strict",
    "records_read": 12,
    "secret_warnings_count": 1,
    "skipped_lines": 0,
    "source": "claude-code"
  },
  "model": "claude-sonnet-4-5",
  "notes": "Imported from Claude Code session log (privacy-first: raw prompts, responses, and tool outputs omitted; 0 malformed line(s) skipped; 1 secret warning(s) redacted).",
```

The imported trace works with the same commands:

```text
$ agentharness inspect trace.json
[...]
Steps:     12 (5 LLM calls, 7 tool calls)

Tokens
  Input:   41,900
  Output:  535
  Total:   42,435
[...]
```

On your own machine, point it at a real log, for example `agentharness import --source auto ~/.claude/projects/<project>/<session>.jsonl -o trace.json`. Format details: [docs/importers.md](docs/importers.md).

---

Three core capabilities:

1. **Inspect** (`agentharness inspect`): understand where tokens and money are wasted: token usage, cost, failed and repeated tool calls, context replay, large context jumps, cache hit rate and repeated file edits.
2. **Enforce** (`agentharness check`): stop cost and efficiency regressions in CI with configurable budgets and exit codes (new in v0.3.0).
3. **Improve** (`agentharness advise`): generate evidence-backed rule suggestions for `AGENTS.md`, `CLAUDE.md` and `.cursorrules`, where every suggestion cites the exact steps, tools, tokens or files behind it (new in v0.3.0).

Secondary capabilities: **`benchmark`** runs 5 reproducible coding tasks against one model with automatic grading, and **`compare`** runs the same suite on several models side by side (Grok, OpenAI, Anthropic Claude, local Ollama).

All analysis works on one normalized trace schema ([docs/trace-format.md](docs/trace-format.md)), which future importers and guardrails will also target. Everything works **offline with zero API keys** thanks to clearly labeled synthetic sample traces and a simulated demo provider.

Requires Python 3.10+ for the Python reference. No runtime dependencies. MIT licensed.

## Install

### Python (default installation — v0.3.0 reference)

Python remains the default installation while the Rust CLI (v0.5.0) runs in parallel during cross-platform parity verification.

```bash
git clone https://github.com/sandeepvara/agentharness-inspector.git
cd agentharness-inspector
pip install -e .
```

For development (tests): `pip install -e ".[dev]"`.

### Rust standalone CLI (v0.5.0 — parallel release)

The Rust CLI implements `inspect`, `check`, `advise`, and native privacy-first **`import`** (Claude Code & OpenAI Codex session logs) with full schema, JSON, and exit-code parity against Python v0.3.0, streaming JSONL support, and zero runtime dependencies.

- **Prebuilt binaries:** Download standalone executables for Linux x64, macOS (Apple Silicon & Intel), and Windows x64 from [GitHub Releases](https://github.com/sandeepvara/agentharness-inspector/releases).
- **Build from source:**

```bash
cd rust
cargo build --release --locked
./target/release/agentharness inspect ../examples/traces/sample_context_bloat.json
./target/release/agentharness import --source auto ../examples/imports/claude_code_session.jsonl -o /tmp/claude.json
./target/release/agentharness check /tmp/claude.json --max-cost 0.50 --max-duplicate-calls 2
```

See [docs/benchmarks.md](docs/benchmarks.md) for measured Python-vs-Rust execution time, memory usage, and binary size benchmarks (1.08 MB standalone binary; ~1 ms on small traces; 4.3x–14.2x faster and ~35% lower peak RSS on 10,000-step traces).

## Quick start (offline, no API keys)

```bash
agentharness inspect examples/traces/sample_coding_run.json
agentharness check examples/traces/sample_context_bloat.json
agentharness advise examples/traces/sample_context_bloat.json --target agents-md
agentharness benchmark --model demo:grok --demo
agentharness compare --models demo:grok,demo:openai,demo:claude,demo:ollama --demo
```

> The files in `examples/traces/` are **synthetic** sample traces made for demos, and `--demo` returns **simulated**, pre-written answers. Demo results do not measure any real model.

## Commands

### Native Log Importers (Rust CLI v0.5.0)

Import real **Claude Code** (`~/.claude/projects/<project>/<session>.jsonl`) and **OpenAI Codex** (rollout JSONL and `codex exec --json`) session logs into normalized traces in **privacy-first mode** (raw prompts, assistant prose, diffs, and raw tool outputs are stripped; secrets are scanned and redacted to `stderr`; cumulative/streaming tokens are deduplicated):

```bash
agentharness import --source auto ~/.claude/projects/<project>/<session>.jsonl -o trace.json
agentharness import --source claude-code examples/imports/claude_code_session.jsonl -o claude.json
agentharness import --source codex examples/imports/codex_rollout_session.jsonl -o codex.json
agentharness inspect claude.json
agentharness check claude.json --max-cost 0.50 --max-duplicate-calls 2
agentharness advise claude.json --target agents-md
```

See [docs/importers.md](docs/importers.md) for format details, token accounting rules, and privacy guarantees.

### Core: Inspect, Enforce, Improve

### `agentharness inspect <trace.json> [--format text|json|markdown] [-o FILE] [--pricing FILE]`

Reads the [AgentHarness trace format](docs/trace-format.md) and reports:

| Metric | How it is computed |
|---|---|
| Tokens | Sum of `input_tokens` and `output_tokens` over all steps |
| Execution time | `ended_at - started_at` if both exist, otherwise the sum of step latencies; plus average latency per step, per LLM call and per tool call |
| Failed tool calls | Count, rate, and breakdown by tool, with error messages |
| Repeated tool calls | Each repeat of a tool is put in one category (below) |
| Estimated cost | Tokens x prices from the built-in table in [`src/agentharness/pricing.py`](src/agentharness/pricing.py) |
| Recommendations | Generated from the measured numbers of this trace only |

Repeated tool calls are **categorized, not blindly counted as waste**:

- `exact_duplicate`: same tool and identical arguments repeated after a successful identical call, with no other tool call in between. Likely wasted.
- `retry_after_error`: the same tool called again after its previous call failed. Usually a legitimate retry.
- `iterative_exploration`: same tool with different arguments, or the same call re-run after other tool calls changed state. Usually legitimate work.

Example (real output, on a synthetic sample trace):

```text
$ agentharness inspect examples/traces/sample_coding_run.json
AgentHarness Inspector - trace report
========================================
NOTE: this is a SYNTHETIC sample trace, not a real agent run.
File:      examples/traces/sample_coding_run.json
Run ID:    synthetic-coding-run-001
Model:     grok-code-fast-1 (provider: grok)
Task:      Fix the failing test_total_with_discount test in billing/invoice.py
Steps:     19 (10 LLM calls, 9 tool calls)

Tokens
  Input:   61,510
  Output:  895
  Total:   62,405
Time
  Total execution time:   25.09 s (from started_at/ended_at)
  Sum of step latencies:  25.09 s
  Avg latency per step:   1.32 s
  Avg LLM call latency:   1.87 s
  Avg tool call latency:  709 ms
Failed tool calls
  1 of 9 (11.1%)
    edit_file: 0 failed / 1 calls
    grep: 0 failed / 1 calls
    list_dir: 0 failed / 1 calls
    read_file: 0 failed / 4 calls
    run_tests: 1 failed / 2 calls
    step 13: run_tests - 1 failed: AssertionError: 108.0 != 90.0
Repeated tool calls (categorized, not automatically counted as waste)
  4 repeated call(s)
    exact_duplicate: 2
    retry_after_error: 1
    iterative_exploration: 1
      step 7: read_file -> iterative_exploration (previous call of this tool: step 5)
      step 9: read_file -> exact_duplicate (previous call of this tool: step 7)
      step 11: read_file -> exact_duplicate (previous call of this tool: step 9)
      step 17: run_tests -> retry_after_error (previous call of this tool: step 13)
Estimated cost
  $0.0136 (price key 'grok-code-fast-1': $0.2/1M in, $1.5/1M out)
  Cost estimates are approximate, based on the built-in pricing table (USD per 1M tokens, see src/agentharness/pricing.py). Override with --pricing.

Context replay and memory efficiency (estimates from LLM input_tokens)
  Baseline (first LLM call):  1,850 tokens; peak 10,300 at step 18
  History above baseline:     43,010 tokens (sum over LLM calls)
  Replayed input tokens:      51,210 (replay ratio 83.2% of 61,510 LLM input tokens)
  Monotonic steps:            9 of 9 transitions; longest run without a drop: 10 LLM calls
  Compaction events:          0 (tokens dropped: 0)
  Largest context jumps (downstream replay cost = jump x later LLM calls)
      steps 6 -> 8: +1,650 (19.5% of growth) after read_file @ step 7; 5 later LLM call(s), downstream replay up to 8,250
      steps 4 -> 6: +1,500 (17.8% of growth) after read_file @ step 5; 6 later LLM call(s), downstream replay up to 9,000
      steps 8 -> 10: +1,350 (16.0% of growth) after read_file @ step 9; 4 later LLM call(s), downstream replay up to 5,400
  Prompt cache:               not reported (no cached_input_tokens in trace)
  Compaction savings (est.):  35,950 tokens (58.5% of LLM input)
      assumption: Working context capped at 2,700 input tokens per LLM call = baseline 1,850 (first LLM call, treated as fixed system prompt + task) + median per-turn growth 850. Tokens above the cap on each call count as savings. The baseline itself is never counted as savable.

Recommendations
  1. 2 of 9 tool calls (22%) are exact duplicates (read_file x2). Cache or reuse the earlier result instead of calling the tool again.
  2. 1 of 9 tool calls failed (11%) [run_tests: 1/2 failed]. 1 call(s) were retries after an error. A failure can be expected (for example a test run that fails before the fix), but repeated failures of the same tool suggest wrong paths, arguments or permissions; clearer tool error feedback helps the agent avoid looping.
  3. 1 repeated tool call(s) look like iterative exploration (same tool with different arguments, or re-run after other tool calls). These are usually legitimate work, not waste.
  4. Context grew from 1,850 input tokens on the first LLM call to 10,300 on step 18 (5.6x). Summarizing or trimming old tool output would cut input tokens on later calls.
  5. Tokens: 61,510 input + 895 output = 62,405 total; output is 1% of the total across 10 LLM call(s).
  6. Input tokens are 99% of all tokens, so cost is driven mostly by context size. Smaller tool outputs and prompt caching (where the provider supports it) help most.
  7. Context replay: an estimated 51,210 input tokens (83% of 61,510 LLM input tokens) were re-sent context (sum of min(previous, current) input over 9 consecutive LLM-call pairs). Input tokens never dropped across all 10 LLM calls (longest monotonic run: 10 calls), so history was never compacted. Compaction, summarizing old turns, or retrieving only the needed parts of past output would reduce this replay.
  8. Estimated compaction savings: about 35,950 input tokens (58% of LLM input) if each call's context were capped at 2,700 tokens (baseline 1,850 + median per-turn growth 850). History above the baseline totals 43,010 tokens, the upper bound.
  9. No 'cached_input_tokens' was reported, so cache efficiency could not be measured. Record it on llm_call steps to see how much replayed context is billed at the cached rate.
```

#### Context replay and memory efficiency (new in v0.2.0)

`inspect` also checks how much context the agent re-sends on every turn:

| Metric | How it is computed |
|---|---|
| Replayed input tokens / replay ratio | Sum of `min(previous, current)` input tokens over consecutive LLM calls, divided by total LLM input tokens |
| Monotonic runs and compaction events | Consecutive calls where input tokens did not drop, and drops (`current < previous`) counted as compaction events |
| Context-jump attribution | Largest input-token jumps, the tool calls between those two LLM calls, and downstream replay cost = jump x later LLM calls |
| Prompt-cache hit rate | `cached_input_tokens` / `input_tokens` on LLM calls that report it (optional trace field) |
| Compaction savings (estimate) | Input tokens above a cap of baseline (first LLM call) + median per-turn growth; the fixed baseline is never counted as savable, and the uncached share is shown when cache data exists |
| Repeatedly edited files | Edit-like tool calls grouped by file path (possible back-and-forth edits) |

All formulas are documented in [docs/trace-format.md](docs/trace-format.md) and repeated in the JSON output.

Example (real output, on a synthetic sample trace):

```text
$ agentharness inspect examples/traces/sample_context_bloat.json
AgentHarness Inspector - trace report
========================================
NOTE: this is a SYNTHETIC sample trace, not a real agent run.
File:      examples/traces/sample_context_bloat.json
Run ID:    synthetic-context-bloat-001
Model:     claude-sonnet-4-5 (provider: anthropic)
Task:      Find why tests/test_worker.py fails with TimeoutError and fix it
Steps:     29 (15 LLM calls, 14 tool calls)

Tokens
  Input:   554,000
  Output:  1,735
  Total:   555,735
Time
  Total execution time:   80.26 s (from started_at/ended_at)
  Sum of step latencies:  80.26 s
  Avg latency per step:   2.77 s
  Avg LLM call latency:   4.58 s
  Avg tool call latency:  829 ms
Failed tool calls
  3 of 14 (21.4%)
    edit_file: 0 failed / 4 calls
    grep: 0 failed / 1 calls
    list_dir: 0 failed / 1 calls
    read_file: 0 failed / 4 calls
    run_tests: 3 failed / 4 calls
    step 11: run_tests - 1 failed: TimeoutError in test_retry
    step 15: run_tests - 1 failed: TimeoutError in test_retry
    step 23: run_tests - 1 failed: TimeoutError in test_retry
Repeated tool calls (categorized, not automatically counted as waste)
  9 repeated call(s)
    exact_duplicate: 0
    retry_after_error: 3
    iterative_exploration: 6
      step 7: read_file -> iterative_exploration (previous call of this tool: step 5)
      step 9: read_file -> iterative_exploration (previous call of this tool: step 7)
      step 15: run_tests -> retry_after_error (previous call of this tool: step 11)
      step 17: read_file -> iterative_exploration (previous call of this tool: step 9)
      step 19: edit_file -> iterative_exploration (previous call of this tool: step 13)
      step 21: edit_file -> iterative_exploration (previous call of this tool: step 19)
      step 23: run_tests -> retry_after_error (previous call of this tool: step 15)
      step 25: edit_file -> iterative_exploration (previous call of this tool: step 21)
      step 27: run_tests -> retry_after_error (previous call of this tool: step 23)
Estimated cost
  $1.6880 (price key 'claude-sonnet-4-5': $3.0/1M in, $15.0/1M out)
  Cost estimates are approximate, based on the built-in pricing table (USD per 1M tokens, see src/agentharness/pricing.py). Override with --pricing.

Context replay and memory efficiency (estimates from LLM input_tokens)
  Baseline (first LLM call):  2,400 tokens; peak 53,850 at step 28
  History above baseline:     518,000 tokens (sum over LLM calls)
  Replayed input tokens:      500,150 (replay ratio 90.3% of 554,000 LLM input tokens)
  Monotonic steps:            14 of 14 transitions; longest run without a drop: 15 LLM calls
  Compaction events:          0 (tokens dropped: 0)
  Largest context jumps (downstream replay cost = jump x later LLM calls)
      steps 8 -> 10: +19,300 (37.5% of growth) after read_file @ step 9; 9 later LLM call(s), downstream replay up to 173,700
      steps 4 -> 6: +18,400 (35.8% of growth) after read_file @ step 5; 11 later LLM call(s), downstream replay up to 202,400
      steps 6 -> 8: +3,800 (7.4% of growth) after read_file @ step 7; 10 later LLM call(s), downstream replay up to 38,000
  Prompt cache:               51,300 cached of 554,000 input tokens (9.3% hit rate, 15 of 15 LLM calls report cache)
  Compaction savings (est.):  505,850 tokens (91.3% of LLM input)
      assumption: Working context capped at 3,300 input tokens per LLM call = baseline 2,400 (first LLM call, treated as fixed system prompt + task) + median per-turn growth 900. Tokens above the cap on each call count as savings. The baseline itself is never counted as savable.
      of which uncached (est.): 459,008 tokens
  Repeatedly edited files:    src/server/worker.py x3

Recommendations
  1. 3 of 14 tool calls failed (21%) [run_tests: 3/4 failed]. 3 call(s) were retries after an error. A failure can be expected (for example a test run that fails before the fix), but repeated failures of the same tool suggest wrong paths, arguments or permissions; clearer tool error feedback helps the agent avoid looping.
  2. 6 repeated tool call(s) look like iterative exploration (same tool with different arguments, or re-run after other tool calls). These are usually legitimate work, not waste.
  3. Context grew from 2,400 input tokens on the first LLM call to 53,850 on step 28 (22.4x). Summarizing or trimming old tool output would cut input tokens on later calls.
  4. Tokens: 554,000 input + 1,735 output = 555,735 total; output is 0% of the total across 15 LLM call(s).
  5. Input tokens are 100% of all tokens, so cost is driven mostly by context size. Smaller tool outputs and prompt caching (where the provider supports it) help most.
  6. Context replay: an estimated 500,150 input tokens (90% of 554,000 LLM input tokens) were re-sent context (sum of min(previous, current) input over 14 consecutive LLM-call pairs). Input tokens never dropped across all 15 LLM calls (longest monotonic run: 15 calls), so history was never compacted. Compaction, summarizing old turns, or retrieving only the needed parts of past output would reduce this replay.
  7. Largest context jump: +19,300 input tokens between steps 8 and 10 (38% of all positive growth), after read_file (step 9). If those tokens stayed in context, they were re-sent on the 9 later LLM call(s): up to 173,700 replayed tokens. Truncate, filter or summarize that output before it enters the context.
  8. Estimated compaction savings: about 505,850 input tokens (91% of LLM input) if each call's context were capped at 3,300 tokens (baseline 2,400 + median per-turn growth 900). History above the baseline totals 518,000 tokens, the upper bound. About 459,008 of those saved tokens would be uncached (cache hit rate 9%).
  9. Low prompt-cache hit rate: 51,300 of 554,000 input tokens were cached (9%) on a run where 90% of input was replayed context. Keeping the prompt prefix stable (no changing timestamps or reordered tool definitions) lets providers cache the replayed part.
  10. File 'src/server/worker.py' was edited 3 times (steps 13, 19, 25). Repeated edits to one file can be normal iteration or back-and-forth changes; review them for oscillation.
```

### `agentharness check <trace.json> [--max-cost USD] [--max-replay-ratio R] [--max-duplicate-calls N] [--max-tokens N] [--max-retries N] [--max-file-edits N] [--min-cache-hit-rate R] [--config budget.json] [--json] [-o FILE]`

The CI budget gate. Exit code `0` = all evaluated thresholds pass, `1` = at least one fails, `2` = invalid input or usage.

- With **no** threshold flags and no `--config`, a labeled **`[default policy]`** is evaluated: `max_cost=1.00`, `max_replay_ratio=0.80`, `max_duplicate_calls=2`, `max_retries=3`, `max_file_edits=3`.
- With **any** threshold flag or `--config`, **only** those thresholds are evaluated (`[configured]`); flags override the config file.
- If the model's price is unknown, cost is reported as `unknown`, never $0.00, and `--max-cost` fails because the cost could not be verified.
- `--json` gives structured output (`passed`, `trace`, `checks[]` with metric, actual, threshold, passed, explanation, evidence, and `summary`).

Details, metric definitions and a GitHub Actions workflow: [docs/ci-gate.md](docs/ci-gate.md), [docs/metrics.md](docs/metrics.md).

Example (real output, on a synthetic sample trace; exits with code 1):

```text
$ agentharness check examples/traces/sample_context_bloat.json
AgentHarness check - CI budget gate
========================================
NOTE: this is a SYNTHETIC sample trace, not a real agent run.
File:    examples/traces/sample_context_bloat.json
Model:   claude-sonnet-4-5
Policy:  [default policy] no threshold flags or --config given, so the built-in defaults are evaluated: max_cost=1.00, max_replay_ratio=0.80, max_duplicate_calls=2, max_retries=3, max_file_edits=3

  Metric                Actual   Limit       Result
  --------------------  -------  ----------  ------
  total_cost_usd        $1.6880  <= $1.0000  FAIL
  replay_ratio          0.9028   <= 0.8000   FAIL
  duplicate_tool_calls  0        <= 2        PASS
  retry_loops           3        <= 3        PASS
  repeated_file_edits   3        <= 3        PASS

Failures
  FAIL total_cost_usd: total_cost_usd $1.6880 violates the limit (<= $1.0000).
       - 554,000 input + 1,735 output tokens at $3.0/1M in, $15.0/1M out (price key 'claude-sonnet-4-5')
  FAIL replay_ratio: replay_ratio 0.9028 violates the limit (<= 0.8000).
       - 500,150 of 554,000 LLM input tokens were replayed context; 0 compaction event(s), longest run without a context drop: 15 LLM calls
       - jump +19,300 tokens between steps 8 and 10 after read_file (step 9): up to 173,700 downstream replayed tokens
       - jump +18,400 tokens between steps 4 and 6 after read_file (step 5): up to 202,400 downstream replayed tokens

Result: FAIL (3/5 checks passed; failed: total_cost_usd, replay_ratio) - exit code 1
```

GitHub Actions snippet:

```yaml
- name: Check agent traces against the budget
  run: |
    pip install git+https://github.com/sandeepvara/agentharness-inspector.git
    for trace in agent-traces/*.json; do
      agentharness check "$trace" --config budget.json
    done
```

### `agentharness advise <trace.json> [--target agents-md|claude-md|cursorrules|json] [--json] [-o FILE]`

Turns the waste signals found in a trace into rule suggestions for your agent instruction files. Every suggestion has four parts: **Observed problem**, **Supporting evidence** (exact steps, tools, token counts, files), **Suggested behavioral change**, and **Expected benefit**. Nothing generic is added; a trace with no detected waste signal gets "No rule changes are recommended based on this trace."

Signals: large tool output that is replayed on later turns, high context replay without compaction, repeated edits to one file, exact duplicate tool calls, consecutive failures of the same tool, and low prompt-cache hit rate (when cache data is reported).

Output goes to **stdout for human review**. `advise` never edits `AGENTS.md`, `CLAUDE.md` or `.cursorrules`; if `--output` points to an existing file it refuses to overwrite it and exits with code 2. Suggestions are proposals: review them before adding them to your files.

Example (real output, on a synthetic sample trace):

```text
$ agentharness advise examples/traces/sample_context_bloat.json --target agents-md
## Suggested rules for AGENTS.md (AgentHarness Inspector)

Generated by AgentHarness Inspector from `examples/traces/sample_context_bloat.json` (run `synthetic-context-bloat-001`, model `claude-sonnet-4-5`). NOTE: synthetic sample trace, not a real agent run.
Review these suggestions before adding them. Each one is backed by evidence from this trace.

### 1. Keep large tool outputs out of the context

- **Observed problem:** A single step added +19,300 input tokens (38% of all context growth) and that output stayed in context.
- **Supporting evidence:**
  - Input tokens grew from 25,600 at step 8 to 44,900 at step 10 (+19,300).
  - Tool call(s) between those LLM calls: `read_file` at step 9.
  - The first prompt (baseline) was 2,400 tokens, so this jump added at least one full baseline.
  - Re-sent on the 9 later LLM call(s): up to 173,700 downstream replayed tokens.
- **Suggested behavioral change:** Do not read whole log files into context. Search them first (e.g. grep for the error), then read only the matching lines with a small surrounding range, or the last N lines.
- **Expected benefit:** Removing most of that +19,300-token output would avoid up to 173,700 replayed input tokens on later turns of runs like this one.

### 2. Keep large tool outputs out of the context

- **Observed problem:** A single step added +18,400 input tokens (36% of all context growth) and that output stayed in context.
- **Supporting evidence:**
  - Input tokens grew from 3,400 at step 4 to 21,800 at step 6 (+18,400).
  - Tool call(s) between those LLM calls: `read_file` at step 5.
  - The first prompt (baseline) was 2,400 tokens, so this jump added at least one full baseline.
  - Re-sent on the 11 later LLM call(s): up to 202,400 downstream replayed tokens.
- **Suggested behavioral change:** Do not read whole log files into context. Search them first (e.g. grep for the error), then read only the matching lines with a small surrounding range, or the last N lines.
- **Expected benefit:** Removing most of that +18,400-token output would avoid up to 202,400 replayed input tokens on later turns of runs like this one.

### 3. Compact or reset context before it keeps growing

- **Observed problem:** An estimated 90% of all LLM input tokens were re-sent history.
- **Supporting evidence:**
  - 500,150 of 554,000 LLM input tokens replayed (replay ratio 0.9028) over 15 LLM calls.
  - Input tokens never dropped across all 15 LLM calls, so the history was never compacted.
  - Context grew from 2,400 tokens on the first LLM call to a peak of 53,850 at step 28 (22.4x the baseline).
- **Suggested behavioral change:** When a subtask is finished (bug located, fix verified) or the context has grown past roughly 3x the starting prompt, summarize what was learned (files, findings, decisions) and continue from that summary, or hand the subtask to a fresh context, instead of carrying every earlier tool output forward.
- **Expected benefit:** About 505,850 input tokens (91% of LLM input) could be saved if each call's context were capped at 3,300 tokens; about 459,008 of them are uncached.

### 4. Plan before editing `src/server/worker.py` again

- **Observed problem:** `src/server/worker.py` was edited 3 times in one run.
- **Supporting evidence:**
  - Edit-like tool calls on `src/server/worker.py` at steps 13, 19, 25.
- **Suggested behavioral change:** After `src/server/worker.py` has been edited twice without the check passing, stop editing, re-read the current file and the latest error output, and write down the root cause and planned change before making another edit. Do not undo and redo earlier edits without new evidence.
- **Expected benefit:** Fewer edit/test cycles on the same file, which means fewer turns and less replayed context. (Repeated edits can be normal iteration; review the edits to confirm oscillation.)

### 5. Stop and rethink after repeated `run_tests` failures

- **Observed problem:** `run_tests` failed 3 times in a row before the approach changed or it succeeded.
- **Supporting evidence:**
  - `run_tests` failed on 3 consecutive calls of that tool with identical arguments, at steps 11, 15, 23.
  - Error message(s): 1 failed: TimeoutError in test_retry.
- **Suggested behavioral change:** If `run_tests` fails twice in a row, do not run it again unchanged: read the error, check the assumption behind the call (path, arguments, root cause), and change the approach or ask for clarification.
- **Expected benefit:** Avoids retry loops that spend turns and tokens without new information. A single retry after a transient error is still fine.

### 6. Keep the prompt prefix stable so it can be cached

- **Observed problem:** Only 9% of input tokens were served from the prompt cache, while most input was replayed context.
- **Supporting evidence:**
  - 51,300 of 554,000 input tokens cached (9.3%) across 15 LLM calls reporting cache.
  - Replay ratio 0.9028: 500,150 replayed input tokens.
- **Suggested behavioral change:** Keep the system prompt, tool definitions and instruction files unchanged and in the same order across turns (no timestamps, counters or reordered tools near the start), and append new information at the end.
- **Expected benefit:** More of the replayed context can be billed at the cheaper cached-token rate and served faster.
```

### Secondary: model benchmarks

### `agentharness benchmark --model <provider:model> [--tasks all|id1,id2] [--demo] [--format table|json|markdown] [-o report.json]`

The five tasks and how they are graded:

```text
bug_identification: Bug identification and fix - Runs the corrected median() against 6 cases (odd/even lengths, negatives) in a subprocess.
code_explanation: Code explanation - Checks the explanation mentions at least 4 of 5 expected concepts (frequency, ordering, tie-break, empty input, large k).
sql_query_generation: SQL query generation - Executes the query on an in-memory SQLite database and compares rows and order with a reference query.
code_refactoring: Code refactoring - Runs the refactored get_score() against 6 behaviour-preserving cases in a subprocess.
structured_json_generation: Structured JSON generation - Parses the output as strict JSON and validates required keys, types, enums and extra keys.
```

Model-written Python is run in a separate subprocess with a timeout. This stops crashes and infinite loops from breaking the run, but it is **not a security sandbox**; only benchmark models you trust.

Example (real output, simulated demo provider):

```text
$ agentharness benchmark --model demo:grok --demo
AgentHarness benchmark
======================
*** DEMO MODE: responses are simulated, pre-written sample answers from the offline demo provider. Latency and token counts are simulated/estimated. These results do NOT measure any real model.

Model                  Passed  Pass rate  Avg latency  Input tok  Output tok  Est. cost
---------------------  ------  ---------  -----------  ---------  ----------  ---------
demo:grok (simulated)     5/5       100%       820 ms        597         313    $0.0000

Results by task
Model      bug_identification  code_explanation  sql_query_generation  code_refactoring  structured_json_generation
---------  ------------------  ----------------  --------------------  ----------------  --------------------------
demo:grok                PASS              PASS                  PASS              PASS                        PASS

Details
  bug_identification: PASS (score 1.0) - 6/6 test cases passed
  code_explanation: PASS (score 1.0) - mentioned 5/5 expected concepts (need 4)
  sql_query_generation: PASS (score 1.0) - result matches reference (4 rows)
  code_refactoring: PASS (score 1.0) - 6/6 test cases passed
  structured_json_generation: PASS (score 1.0) - valid JSON matching the schema

Cost estimates are approximate, based on the built-in pricing table (USD per 1M tokens, see src/agentharness/pricing.py). Override with --pricing.
```

### `agentharness compare --models <m1,m2,...> [--tasks ...] [--demo] [--format table|json|markdown] [-o FILE]`

Example (real output, simulated demo provider):

```text
$ agentharness compare --models demo:grok,demo:openai,demo:claude,demo:ollama --demo
AgentHarness model comparison
=============================
*** DEMO MODE: responses are simulated, pre-written sample answers from the offline demo provider. Latency and token counts are simulated/estimated. These results do NOT measure any real model.

Model                    Passed  Pass rate  Avg latency  Input tok  Output tok  Est. cost
-----------------------  ------  ---------  -----------  ---------  ----------  ---------
demo:grok (simulated)       5/5       100%       820 ms        597         313    $0.0000
demo:openai (simulated)     4/5        80%       1.10 s        597         307    $0.0000
demo:claude (simulated)     4/5        80%       1.35 s        597         227    $0.0000
demo:ollama (simulated)     3/5        60%       2.40 s        597         246    $0.0000

Results by task
Model        bug_identification  code_explanation  sql_query_generation  code_refactoring  structured_json_generation
-----------  ------------------  ----------------  --------------------  ----------------  --------------------------
demo:grok                  PASS              PASS                  PASS              PASS                        PASS
demo:openai                PASS              PASS                  PASS              PASS                        FAIL
demo:claude                PASS              FAIL                  PASS              PASS                        PASS
demo:ollama                FAIL              PASS                  FAIL              PASS                        PASS

Cost estimates are approximate, based on the built-in pricing table (USD per 1M tokens, see src/agentharness/pricing.py). Override with --pricing.
```

## Using real models

Models are written as `provider:model`. Live providers call the provider API directly over HTTPS using the Python standard library.

| Provider | Example | API key environment variable |
|---|---|---|
| xAI Grok | `grok:grok-4` | `XAI_API_KEY` |
| OpenAI | `openai:gpt-4o-mini` | `OPENAI_API_KEY` |
| Anthropic Claude | `anthropic:claude-sonnet-4-5` | `ANTHROPIC_API_KEY` |
| Ollama (local) | `ollama:llama3` | none (optional `OLLAMA_HOST`, default `http://localhost:11434`) |
| Demo (offline, simulated) | `demo:grok` | none |

```bash
export XAI_API_KEY=...
agentharness compare --models grok:grok-4,openai:gpt-4o-mini,anthropic:claude-sonnet-4-5
```

If a key is missing, the command stops before any request and tells you which variable to set:

```text
$ agentharness benchmark --model openai:gpt-4o-mini
error: openai needs an API key, but OPENAI_API_KEY is not set. Set it (export OPENAI_API_KEY=...) or run offline with --demo, e.g. --model demo:openai.
```

Passing `--demo` sends every listed model to the simulated demo provider, so `--model grok:grok-4 --demo` never calls the network.

## Cost estimates

Prices live in [`src/agentharness/pricing.py`](src/agentharness/pricing.py) as approximate USD per 1M tokens. Providers change prices, so treat costs as estimates. Override or add models with a JSON file:

```json
{"my-model": {"input": 1.0, "output": 2.0}}
```

```bash
agentharness inspect trace.json --pricing my_prices.json
```

## Trace format

See [docs/trace-format.md](docs/trace-format.md). It supports this one documented JSON format; native Claude Code and Codex CLI importers that map their logs into this schema are next on the roadmap. Metric definitions for all commands: [docs/metrics.md](docs/metrics.md).

## Development

```bash
# Python reference tests
pip install -e ".[dev]"
pytest

# Rust formatting, Clippy, tests, and cross-language parity
cd rust
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
cd ..
AGENTHARNESS_REQUIRE_RUST_PARITY=1 pytest tests/test_rust_parity.py
```

GitHub Actions runs the Python test matrix (3.10, 3.11, 3.12), Rust formatting/Clippy/tests + cross-language parity tests, and cross-platform release builds for Linux, macOS (Apple Silicon & Intel), and Windows.

## Roadmap

1. **Current (v0.5.0):** Rust CLI (`inspect`, `check`, `advise`) with native privacy-first Claude Code and OpenAI Codex session log importers (`import`), running in parallel with Python v0.3.0, which is preserved as the reference implementation.
2. **Next (v0.6.0):** OpenCode and Hermes log importers.
3. **Then (v0.7.0):** opt-in live guardrails with a dry-run mode, designed not to cache side-effecting calls, truncate needed information, block legitimate retries or silently change agent behavior.
4. **Later (v0.8.0):** OpenTelemetry support.
5. **v1.0:** stable Rust-first release.

## Limitations (v0.3)

- Trace formats: the Rust CLI (v0.5.0) reads the documented JSON/JSONL trace format and natively imports Claude Code and OpenAI Codex session logs (privacy-first). The Python v0.3.0 reference CLI reads the documented JSON trace format.
- The benchmark suite has 5 small tasks and one sample per task; treat results as a quick check, not a definitive ranking.
- The `code_explanation` grader checks for expected concepts by keyword, so a correct explanation worded differently can be marked wrong.
- Cost estimates depend on the built-in price table and do not apply cached-token discounts.
- `advise` suggestions are heuristics backed by trace evidence; review them before changing agent instructions.
- Secret detection is best-effort pattern matching and can miss secrets.

## License

[MIT](LICENSE) (c) 2026 Sandeep Vara
