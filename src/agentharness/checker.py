"""CI budget gate for agent traces (``agentharness check``, v0.3.0).

Evaluates a trace against cost/efficiency thresholds and reports PASS/FAIL per
metric with evidence from the trace. Metric definitions live in docs/metrics.md.

Threshold selection (documented, no surprises):

* If **any** threshold flag (``--max-cost`` ...) or ``--config`` is given, only
  the configured thresholds are evaluated. CLI flags override config values.
* If **no** threshold flag and no ``--config`` is given, the built-in
  *default policy* is evaluated and the output is labeled ``[default policy]``.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from agentharness.context_analysis import _is_edit_tool, _tool_path
from agentharness.inspect import inspect_trace
from agentharness.secrets_scan import scan_trace, warning_lines
from agentharness.trace import Trace

# threshold key -> (metric name, comparison, value kind)
THRESHOLDS: dict[str, tuple[str, str, str]] = {
    "max_cost": ("total_cost_usd", "<=", "float"),
    "max_replay_ratio": ("replay_ratio", "<=", "ratio"),
    "max_duplicate_calls": ("duplicate_tool_calls", "<=", "int"),
    "max_tokens": ("total_tokens", "<=", "int"),
    "max_retries": ("retry_loops", "<=", "int"),
    "max_file_edits": ("repeated_file_edits", "<=", "int"),
    "min_cache_hit_rate": ("cache_hit_rate", ">=", "ratio"),
}
ORDER = list(THRESHOLDS)

DEFAULT_POLICY: dict[str, float] = {
    "max_cost": 1.00,
    "max_replay_ratio": 0.80,
    "max_duplicate_calls": 2,
    "max_retries": 3,
    "max_file_edits": 3,
}


class CheckConfigError(ValueError):
    """Invalid threshold, config file or usage (exit code 2)."""


def _validate(key: str, value: Any, source: str) -> float | int:
    if key not in THRESHOLDS:
        raise CheckConfigError(
            f"unknown threshold {key!r} in {source}; allowed: {', '.join(ORDER)}"
        )
    kind = THRESHOLDS[key][2]
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise CheckConfigError(f"{key} in {source} must be a number, got {value!r}")
    if value != value or value in (float("inf"), float("-inf")):
        raise CheckConfigError(f"{key} in {source} must be a finite number")
    if value < 0:
        raise CheckConfigError(f"{key} in {source} must be >= 0, got {value}")
    if kind == "ratio" and value > 1:
        raise CheckConfigError(f"{key} in {source} must be between 0 and 1, got {value}")
    if kind == "int":
        if float(value) != int(value):
            raise CheckConfigError(f"{key} in {source} must be a whole number, got {value}")
        return int(value)
    return float(value)


def load_config(path: str | Path) -> dict[str, float]:
    p = Path(path)
    if not p.exists():
        raise CheckConfigError(f"config file not found: {p}")
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise CheckConfigError(f"could not read config {p}: {exc}") from exc
    if not isinstance(data, dict):
        raise CheckConfigError(f"config {p} must be a JSON object of threshold names to numbers")
    if isinstance(data.get("thresholds"), dict):  # allow {"thresholds": {...}} wrapper
        extra = set(data) - {"thresholds"}
        if extra:
            raise CheckConfigError(f"unknown key(s) in config {p}: {', '.join(sorted(extra))}")
        data = data["thresholds"]
    out: dict[str, float] = {}
    for k, v in data.items():
        if v is None:
            continue
        out[k] = _validate(k, v, f"config {p}")
    return out


def resolve_thresholds(
    cli: dict[str, Any] | None = None, config_path: str | Path | None = None
) -> tuple[dict[str, float], str]:
    """Return (thresholds, policy) where policy is 'default' or 'configured'."""
    cli_vals = {k: v for k, v in (cli or {}).items() if v is not None}
    for k, v in cli_vals.items():
        cli_vals[k] = _validate(k, v, "--" + k.replace("_", "-"))
    if not cli_vals and config_path is None:
        return dict(DEFAULT_POLICY), "default"
    merged: dict[str, float] = {}
    if config_path is not None:
        merged.update(load_config(config_path))
    merged.update(cli_vals)
    if not merged:
        raise CheckConfigError(
            f"config {config_path} sets no thresholds; add at least one of: {', '.join(ORDER)}"
        )
    return {k: merged[k] for k in ORDER if k in merged}, "configured"


# ------------------------------------------------------------ measurements
def _steps(ix: list[int]) -> str:
    return ", ".join(str(i) for i in ix)


def measure(trace: Trace, pricing: dict | None = None) -> tuple[dict[str, Any], dict[str, Any]]:
    """Return (inspect result, metric values) for a trace."""
    r = inspect_trace(trace, pricing)
    ca = r["context_analysis"]
    edits: dict[str, list[int]] = {}
    for s in trace.steps:
        if s.type == "tool_call" and _is_edit_tool(s.tool_name):
            path = _tool_path(s.tool_args)
            if path:
                edits.setdefault(path, []).append(s.index)
    top_file = max(edits.items(), key=lambda kv: (len(kv[1]), kv[0]), default=None)
    m = {
        "total_cost_usd": r["cost"]["estimated_usd"],
        "replay_ratio": ca["replay"]["replay_ratio"],
        "duplicate_tool_calls": r["repeated_tool_calls"]["by_category"]["exact_duplicate"],
        "total_tokens": r["tokens"]["total"],
        "retry_loops": r["repeated_tool_calls"]["by_category"]["retry_after_error"],
        "repeated_file_edits": len(top_file[1]) if top_file else 0,
        "cache_hit_rate": ca["cache"]["cache_hit_rate"],
        "_edits": edits,
        "_top_file": top_file[0] if top_file else None,
    }
    return r, m


def _evidence(key: str, r: dict[str, Any], m: dict[str, Any]) -> tuple[list[str], list[dict[str, Any]]]:
    ca = r["context_analysis"]
    ev: list[str] = []
    data: list[dict[str, Any]] = []
    if key == "max_cost":
        t = r["tokens"]
        price = r["cost"]["price_per_1m"]
        if price:
            ev.append(
                f"{t['input']:,} input + {t['output']:,} output tokens at ${price['input']}/1M in, "
                f"${price['output']}/1M out (price key '{r['cost']['pricing_key']}')"
            )
        data.append({"input_tokens": t["input"], "output_tokens": t["output"], "pricing_key": r["cost"]["pricing_key"]})
    elif key == "max_replay_ratio":
        rp = ca["replay"]
        txt = (
            f"{rp['replayed_input_tokens']:,} of {ca['total_llm_input_tokens']:,} LLM input tokens were "
            f"replayed context; {ca['compaction']['compaction_events']} "
            f"compaction event(s), longest run without a context drop: {rp['longest_monotonic_run_llm_calls']} LLM calls"
        )
        ev.append(txt)
        for s in ca["spikes"]["top"][:2]:
            if s["downstream_replay_cost"]:
                tools = ", ".join(f"{t['tool_name']} (step {t['step_index']})" for t in s["attributed_tool_calls"]) or "no tool call"
                ev.append(
                    f"jump +{s['jump_tokens']:,} tokens between steps {s['from_step_index']} and "
                    f"{s['to_step_index']} after {tools}: up to {s['downstream_replay_cost']:,} downstream replayed tokens"
                )
                data.append(s)
    elif key == "max_duplicate_calls":
        for d in r["repeated_tool_calls"]["details"]:
            if d["category"] == "exact_duplicate":
                ev.append(
                    f"step {d['step_index']}: {d['tool_name']} repeated identical arguments from step "
                    f"{d['previous_step_index']} with no other tool call in between"
                )
                data.append(d)
    elif key == "max_tokens":
        t = r["tokens"]
        ev.append(f"{t['input']:,} input + {t['output']:,} output tokens across {r['steps']['llm_calls']} LLM calls")
        if ca["peak_step_index"] is not None:
            ev.append(f"largest prompt: {ca['peak_input_tokens']:,} input tokens at step {ca['peak_step_index']}")
    elif key == "max_retries":
        errs = {e["step_index"]: e.get("error_message") for e in r["tool_failures"]["errors"]}
        for d in r["repeated_tool_calls"]["details"]:
            if d["category"] == "retry_after_error":
                msg = errs.get(d["previous_step_index"])
                ev.append(
                    f"step {d['step_index']}: {d['tool_name']} retried after step {d['previous_step_index']} failed"
                    + (f" ({msg})" if msg else "")
                )
                data.append(d)
    elif key == "max_file_edits":
        for path, ix in sorted(m["_edits"].items(), key=lambda kv: (-len(kv[1]), kv[0]))[:3]:
            ev.append(f"'{path}' edited {len(ix)} time(s) at steps {_steps(ix)}")
            data.append({"path": path, "edits": len(ix), "step_indices": ix})
    elif key == "min_cache_hit_rate":
        c = ca["cache"]
        if c["reported"]:
            ev.append(
                f"{c['cached_input_tokens']:,} of {c['input_tokens_on_reporting_calls']:,} input tokens cached "
                f"on {c['llm_calls_reporting_cache']} of {c['llm_calls']} LLM calls reporting cache"
            )
            data.append({k: v for k, v in c.items()})
    return ev, data


def _fmt(metric: str, v: Any) -> str:
    if v is None:
        return "unknown"
    if metric == "total_cost_usd":
        return f"${v:.4f}"
    if metric in ("replay_ratio", "cache_hit_rate"):
        return f"{v:.4f}"
    if isinstance(v, float) and v.is_integer():
        return str(int(v))
    return f"{v:,}" if isinstance(v, int) else str(v)


def run_check(
    trace: Trace, thresholds: dict[str, float], policy: str, pricing: dict | None = None
) -> dict[str, Any]:
    r, m = measure(trace, pricing)
    checks = []
    for key in ORDER:
        if key not in thresholds:
            continue
        metric, cmp, _ = THRESHOLDS[key]
        limit = thresholds[key]
        actual = m[metric]
        ev, data = _evidence(key, r, m)
        status_note = None
        if metric == "total_cost_usd" and actual is None:
            passed = False
            status_note = "cost_unknown"
            explanation = (
                f"Cost could not be verified: no price is known for model '{r['model']}' "
                f"(provider '{r['provider']}') and the trace records no cost, so --max-cost "
                f"{_fmt(metric, limit)} cannot be checked. Unknown cost is NOT treated as $0.00. "
                "Add the model to a pricing JSON file and pass --pricing to evaluate this budget."
            )
        elif metric == "cache_hit_rate" and actual is None:
            passed = False
            status_note = "cache_not_reported"
            explanation = (
                "Cache hit rate could not be verified: no llm_call step reports 'cached_input_tokens'. "
                "Missing cache telemetry is not treated as a pass."
            )
        elif metric == "replay_ratio" and ca_n(r) < 2:
            passed = True
            status_note = "not_applicable"
            explanation = "Fewer than 2 LLM calls, so there is no replayed context to measure."
        else:
            passed = actual <= limit if cmp == "<=" else actual >= limit
            a, l = _fmt(metric, actual), _fmt(metric, limit)
            if passed:
                explanation = f"{metric} {a} is within the limit ({cmp} {l})."
            else:
                explanation = f"{metric} {a} violates the limit ({cmp} {l})."
        checks.append(
            {
                "threshold_key": key,
                "metric": metric,
                "actual": actual,
                "threshold": limit,
                "comparison": cmp,
                "passed": passed,
                "status": status_note or ("pass" if passed else "fail"),
                "explanation": explanation,
                "evidence": ev if (not passed or key in ("max_cost",)) else ev[:1],
                "evidence_data": data,
            }
        )
    failed = [c for c in checks if not c["passed"]]
    if not checks:
        raise CheckConfigError("no thresholds to evaluate")
    findings = scan_trace(trace)
    warnings = list(trace.warnings) + warning_lines(findings)
    cost_known = m["total_cost_usd"] is not None
    return {
        "passed": not failed,
        "trace": trace.path,
        "run_id": trace.run_id,
        "model": trace.model,
        "synthetic": trace.synthetic,
        "policy": policy,
        "thresholds": dict(thresholds),
        "pricing_status": "known" if cost_known else "unknown",
        "checks": checks,
        "summary": {
            "evaluated": len(checks),
            "passed": len(checks) - len(failed),
            "failed": len(failed),
            "failed_metrics": [c["metric"] for c in failed],
        },
        "sensitive_findings": findings,
        "warnings": warnings,
        "exit_code": 0 if not failed else 1,
    }


def ca_n(r: dict[str, Any]) -> int:
    return r["context_analysis"]["llm_calls"]


def render_text(res: dict[str, Any]) -> str:
    L = ["AgentHarness check - CI budget gate", "=" * 40]
    if res["synthetic"]:
        L.append("NOTE: this is a SYNTHETIC sample trace, not a real agent run.")
    L.append(f"File:    {res['trace']}")
    L.append(f"Model:   {res['model']}")
    if res["policy"] == "default":
        L.append(
            "Policy:  [default policy] no threshold flags or --config given, so the built-in defaults "
            "are evaluated: " + ", ".join(f"{k}={_num(v)}" for k, v in res["thresholds"].items())
        )
    else:
        L.append(
            "Policy:  [configured] only the thresholds given by flags/--config are evaluated: "
            + ", ".join(f"{k}={_num(v)}" for k, v in res["thresholds"].items())
        )
    if res["pricing_status"] == "unknown":
        L.append("Pricing: UNKNOWN - no price for this model; cost is not $0.00, it is unverified.")
    L.append("")
    rows = [("Metric", "Actual", "Limit", "Result")]
    for c in res["checks"]:
        rows.append(
            (
                c["metric"],
                _fmt(c["metric"], c["actual"]),
                f"{c['comparison']} {_fmt(c['metric'], c['threshold'])}",
                "PASS" if c["passed"] else ("FAIL (" + c["status"] + ")" if c["status"] not in ("fail",) else "FAIL"),
            )
        )
    widths = [max(len(row[i]) for row in rows) for i in range(4)]
    for i, row in enumerate(rows):
        L.append("  " + "  ".join(cell.ljust(widths[j]) for j, cell in enumerate(row)).rstrip())
        if i == 0:
            L.append("  " + "  ".join("-" * w for w in widths))
    failed = [c for c in res["checks"] if not c["passed"]]
    if failed:
        L.append("")
        L.append("Failures")
        for c in failed:
            L.append(f"  FAIL {c['metric']}: {c['explanation']}")
            for e in c["evidence"]:
                L.append(f"       - {e}")
    if res["warnings"]:
        L.append("")
        L.append("Warnings")
        for w in res["warnings"]:
            L.append(f"  - {w}")
    L.append("")
    s = res["summary"]
    L.append(
        f"Result: {'PASS' if res['passed'] else 'FAIL'} ({s['passed']}/{s['evaluated']} checks passed"
        + (f"; failed: {', '.join(s['failed_metrics'])}" if s["failed_metrics"] else "")
        + f") - exit code {res['exit_code']}"
    )
    return "\n".join(L)


def _num(v: Any) -> str:
    if isinstance(v, float) and v.is_integer() and float(v) == int(v) and v not in (0.0, 1.0):
        return str(int(v))
    return f"{v:.2f}" if isinstance(v, float) else str(v)
