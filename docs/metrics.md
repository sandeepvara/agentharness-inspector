# Metric definitions

Every metric used by `agentharness inspect`, `agentharness check` and
`agentharness advise`. Step numbers are the step `index` values from the trace.
All metrics are computed from the [normalized trace format](trace-format.md).

Notation: `in_1 .. in_n` are the `input_tokens` of the n LLM calls in trace order.

| Metric (`check` name) | Used by | Unit | Definition |
|---|---|---|---|
| `total_tokens` | inspect, check `--max-tokens` | tokens | Sum of `input_tokens` + `output_tokens` over all steps. |
| `total_cost_usd` | inspect, check `--max-cost` | USD | `input_tokens / 1e6 * input_price + output_tokens / 1e6 * output_price`, using the built-in price table (or `--pricing`). Cached-token discounts are **not** applied, so this is an upper-bound estimate. If the model has no known price, the cost is **unknown**, never $0.00. |
| Replayed input tokens | inspect, advise | tokens | `R = sum over k=2..n of min(in_(k-1), in_k)`: the part of each prompt no larger than the previous prompt, i.e. context very likely re-sent. |
| `replay_ratio` | inspect, check `--max-replay-ratio`, advise | ratio 0-1 | `R / sum(in_k)`. With fewer than 2 LLM calls it is not applicable (passes `check`). |
| `duplicate_tool_calls` | inspect, check `--max-duplicate-calls`, advise | count | Tool calls categorized `exact_duplicate`: same tool and identical arguments (key order ignored) repeated after a successful identical call, with no other tool call in between. |
| `retry_loops` | inspect, check `--max-retries`, advise | count | Tool calls categorized `retry_after_error`: the same tool called again after its previous call failed. A retry can be legitimate; many retries point to a loop. |
| Consecutive failure streak | advise | count | Consecutive calls of the same tool (in that tool's call order) that all have `status: "error"`. Advise flags streaks of 2 or more. |
| `repeated_file_edits` | inspect, check `--max-file-edits`, advise | count | Largest number of edit-like tool calls (tool name contains edit/patch/write/replace/apply) on any single file path. 0 if no file was edited. Repeated edits can be normal iteration. |
| `cache_hit_rate` | inspect, check `--min-cache-hit-rate`, advise | ratio 0-1 | `sum(cached_input_tokens) / sum(input_tokens)` over LLM calls that report `cached_input_tokens`. Unknown if no call reports it; `check --min-cache-hit-rate` then fails with `cache_not_reported`. |
| `context_jumps` (spikes) | inspect, check evidence, advise | tokens | Input growth at LLM call k: `in_k - in_(k-1)` when positive, attributed to the tool calls between LLM calls k-1 and k. The report lists the 3 largest. |
| Downstream replay cost | inspect, check evidence, advise | tokens | `jump_tokens * (LLM calls after the jump)`, assuming the added tokens stay in context. |
| Baseline input tokens | inspect, advise | tokens | `in_1`, treated as the fixed system prompt + task. |
| Compaction event | inspect, advise | count | `in_k < in_(k-1)`: the context shrank (compaction, truncation or cleared history). |
| Estimated compaction savings | inspect, advise | tokens | Sum of `max(0, in_k - C)` where `C = baseline + median per-turn growth`, capped at the history above the baseline. An estimate, not a measurement. |
| Failed tool calls | inspect | count / rate | Tool calls with `status: "error"`. |
| Latency | inspect | ms | `ended_at - started_at` if both exist, else the sum of step `latency_ms`. |

## Threshold comparisons

`check` passes a `max_*` threshold when `actual <= threshold`, and
`min_cache_hit_rate` when `actual >= threshold`. Equality passes.

## Advise trigger rules

| Signal | Triggered when |
|---|---|
| `large_tool_output` | A top-3 jump is at least 25% of total positive growth, adds at least as many tokens as the baseline, and has at least 1 later LLM call. |
| `context_replay` | At least 4 LLM calls, replay ratio above 0.80, and peak input at least 3x the baseline. |
| `repeated_file_edits` | One file edited 3 or more times. |
| `duplicate_tool_calls` | At least 1 exact duplicate tool call. |
| `retry_loop` | A tool failed on 2 or more consecutive calls of that tool. |
| `low_cache_hit_rate` | Cache reported, hit rate below 50%, at least 4 LLM calls, replay ratio at least 0.5. |

These triggers are heuristics; the evidence printed with each suggestion shows the
exact measured values so you can judge them yourself.

## Sensitive-data warnings

`inspect` and `check` scan the trace for strings shaped like credentials
(`sk-...`, `xai-...`, `ghp_...`, `github_pat_...`, `AKIA...`, `AIza...`, Slack
`xox...` tokens, bearer tokens, private-key blocks) and add a warning naming the
pattern and step, with the value redacted (for example `sk-p***[redacted, 28 chars]`).
The secret itself is never printed. This is best-effort and can miss secrets.
