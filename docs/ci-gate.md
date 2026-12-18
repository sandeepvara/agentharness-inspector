# CI budget gate: `agentharness check`

`agentharness check` fails a build when an agent run goes over a cost or
efficiency budget, so prompt or harness changes that cause runaway spend or tool
loops are caught before they merge.

```bash
agentharness check trace.json --max-cost 0.50 --max-replay-ratio 0.80 --max-duplicate-calls 2
```

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Every evaluated threshold passed. |
| 1 | One or more thresholds failed (or could not be verified, see below). |
| 2 | Invalid input or usage: missing/invalid trace, bad config, invalid threshold value. |

## Thresholds

| Flag | Config key | Metric |
|---|---|---|
| `--max-cost` | `max_cost` | estimated cost in USD |
| `--max-replay-ratio` | `max_replay_ratio` | replay ratio (0-1) |
| `--max-duplicate-calls` | `max_duplicate_calls` | exact duplicate tool calls |
| `--max-tokens` | `max_tokens` | total tokens |
| `--max-retries` | `max_retries` | retries after a failed call of the same tool |
| `--max-file-edits` | `max_file_edits` | edits to any single file |
| `--min-cache-hit-rate` | `min_cache_hit_rate` | prompt-cache hit rate (0-1) |

Definitions: [metrics.md](metrics.md).

### Defaults vs explicit thresholds

- **No threshold flags and no `--config`**: the built-in **default policy** is
  evaluated and the output says `[default policy]`:
  `max_cost=1.00`, `max_replay_ratio=0.80`, `max_duplicate_calls=2`,
  `max_retries=3`, `max_file_edits=3`.
- **Any threshold flag or `--config`**: only the configured thresholds are
  evaluated, and the output says `[configured]`. CLI flags override values from
  `--config`.

Config file (`budget.json`), either flat or wrapped in `"thresholds"`:

```json
{"max_cost": 0.50, "max_replay_ratio": 0.80, "max_duplicate_calls": 2}
```

Unknown keys, non-numeric, negative, or out-of-range ratio values are errors (exit 2).

## Unknown cost is never $0.00

If the model has no known price, the cost is reported as `unknown`. When
`max_cost` is evaluated, the check **fails** with status `cost_unknown` and an
explanation that the cost could not be verified. Add the model's price with
`--pricing prices.json` to evaluate the budget. Likewise, `--min-cache-hit-rate`
fails with `cache_not_reported` if the trace has no `cached_input_tokens`.

## JSON output

`agentharness check trace.json --json` (or `--format json`) prints:

```json
{
  "passed": false,
  "trace": "trace.json",
  "policy": "configured",
  "thresholds": {"max_cost": 0.5},
  "pricing_status": "known",
  "checks": [
    {"metric": "total_cost_usd", "actual": 1.688025, "threshold": 0.5,
     "comparison": "<=", "passed": false, "explanation": "...", "evidence": ["..."]}
  ],
  "summary": {"evaluated": 1, "passed": 0, "failed": 1, "failed_metrics": ["total_cost_usd"]},
  "warnings": [],
  "exit_code": 1
}
```

## GitHub Actions example

Save agent traces from your evaluation job as JSON files (for example under
`agent-traces/`), commit a `budget.json`, and add:

```yaml
name: Agent budget gate

on: [pull_request]

jobs:
  agent-budget:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-python@v5
        with:
          python-version: "3.12"
      - name: Install AgentHarness Inspector
        run: pip install git+https://github.com/sandeepvara/agentharness-inspector.git
      # ... your step that runs the agent and writes agent-traces/*.json ...
      - name: Check agent traces against the budget
        run: |
          status=0
          for trace in agent-traces/*.json; do
            agentharness check "$trace" --config budget.json || status=1
            agentharness check "$trace" --config budget.json --json > "${trace%.json}.check.json" || true
          done
          exit $status
      - name: Upload check results
        if: always()
        uses: actions/upload-artifact@v4
        with:
          name: agent-budget-results
          path: agent-traces/*.check.json
```

The job fails when any trace exceeds the budget. Traces can contain source code
or secrets, so review them before uploading artifacts from public repositories;
`check` warns about secret-looking strings but does not remove them.
