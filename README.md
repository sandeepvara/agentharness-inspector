# AgentHarness Inspector

A small, dependency-free Python CLI that helps you **measure AI coding agents**:

- **`inspect`** analyzes an agent execution trace (JSON) and reports token usage, execution time, failed tool calls, *categorized* repeated tool calls, estimated API cost, context-replay and memory-efficiency diagnostics (v0.2.0), and optimization tips based only on the numbers in that trace.
- **`benchmark`** runs 5 reproducible coding tasks against one model and grades the answers automatically.
- **`compare`** runs the same suite on several models side by side (Grok, OpenAI, Anthropic Claude, local Ollama).

Everything works **offline with zero API keys** thanks to clearly labeled synthetic sample traces and a simulated demo provider.

Requires Python 3.10+. No runtime dependencies. MIT licensed.

## Install

```bash
git clone https://github.com/sandeepvara/agentharness-inspector.git
cd agentharness-inspector
pip install -e .
```

For development (tests): `pip install -e ".[dev]"`.

## Quick start (offline, no API keys)

```bash
agentharness inspect examples/traces/sample_coding_run.json
agentharness benchmark --model demo:grok --demo
agentharness compare --models demo:grok,demo:openai,demo:claude,demo:ollama --demo
```

> The files in `examples/traces/` are **synthetic** sample traces made for demos, and `--demo` returns **simulated**, pre-written answers. Demo results do not measure any real model.

## Commands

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

See [docs/trace-format.md](docs/trace-format.md). It supports this one documented JSON format; converters from OpenCode, Hermes or Claude Code logs are future work.

## Development

```bash
pip install -e ".[dev]"
pytest
```

GitHub Actions runs the tests on Python 3.10, 3.11 and 3.12.

## Limitations (v0.2)

- Only the documented JSON trace format is supported.
- The benchmark suite has 5 small tasks and one sample per task; treat results as a quick check, not a definitive ranking.
- The `code_explanation` grader checks for expected concepts by keyword, so a correct explanation worded differently can be marked wrong.
- Cost estimates depend on the built-in price table.

## License

[MIT](LICENSE) (c) 2026 Sandeep Vara
