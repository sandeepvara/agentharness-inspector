"""Metrics and recommendations for a single agent trace."""

from __future__ import annotations

from collections import Counter, defaultdict
from typing import Any

from agentharness.context_analysis import analyze_context, context_recommendations
from agentharness.pricing import PRICING_NOTE, estimate_cost, lookup_price
from agentharness.secrets_scan import scan_trace, warning_lines
from agentharness.trace import Trace, canonical_args

REPEAT_CATEGORIES = ("exact_duplicate", "retry_after_error", "iterative_exploration")

CATEGORY_MEANING = {
    "exact_duplicate": "same tool and identical arguments repeated after a successful identical call, with no other tool call in between (likely wasted)",
    "retry_after_error": "same tool called again after its previous call failed (usually a legitimate retry, but repeated failures point to a tool or argument problem)",
    "iterative_exploration": "same tool called again with different arguments, or repeated after other tool calls changed state (usually legitimate work)",
}


def analyze_repetitions(trace: Trace) -> list[dict[str, Any]]:
    """Categorize repeated tool calls.

    A tool call is a *repetition* when the same tool was already used earlier in
    the run. Each repetition is put in exactly one category:

    * `retry_after_error` - the previous call of the same tool failed.
    * `exact_duplicate` - identical arguments, the previous identical call
      succeeded, and no other tool call ran in between.
    * `iterative_exploration` - anything else (different arguments, or the
      same arguments re-run after other tool calls, so the state may have changed).
    """
    positions = [pos for pos, s in enumerate(trace.steps) if s.type == "tool_call"]
    last_same_tool: dict[str, int] = {}
    last_identical: dict[tuple[str, str], int] = {}
    repeats: list[dict[str, Any]] = []

    def tool_calls_between(a: int, b: int) -> int:
        return sum(1 for p in range(a + 1, b) if trace.steps[p].type == "tool_call")

    for pos in positions:
        step = trace.steps[pos]
        name = step.tool_name or ""
        key = (name, canonical_args(step.tool_args))
        if name in last_same_tool:
            prev_pos = last_same_tool[name]
            prev_step = trace.steps[prev_pos]
            ident_pos = last_identical.get(key)
            if prev_step.status == "error":
                category = "retry_after_error"
            elif (
                ident_pos is not None
                and trace.steps[ident_pos].status == "ok"
                and tool_calls_between(ident_pos, pos) == 0
            ):
                category = "exact_duplicate"
            else:
                category = "iterative_exploration"
            repeats.append(
                {
                    "step_index": step.index,
                    "tool_name": name,
                    "category": category,
                    "previous_step_index": prev_step.index,
                    "intervening_tool_calls": tool_calls_between(prev_pos, pos),
                    "status": step.status,
                }
            )
        last_same_tool[name] = pos
        last_identical[key] = pos
    return repeats


def inspect_trace(trace: Trace, pricing: dict | None = None) -> dict[str, Any]:
    steps = trace.steps
    llm = [s for s in steps if s.type == "llm_call"]
    tools = [s for s in steps if s.type == "tool_call"]

    input_tokens = sum(s.input_tokens or 0 for s in steps)
    output_tokens = sum(s.output_tokens or 0 for s in steps)
    total_tokens = input_tokens + output_tokens

    sum_latency = sum(s.latency_ms for s in steps)
    if trace.started_at and trace.ended_at:
        wall_ms = (trace.ended_at - trace.started_at).total_seconds() * 1000
        wall_source = "started_at/ended_at"
    else:
        wall_ms = sum_latency
        wall_source = "sum of step latency_ms"
    avg_latency = sum_latency / len(steps) if steps else 0.0

    failed = [s for s in tools if s.status == "error"]
    by_tool: dict[str, dict[str, int]] = defaultdict(lambda: {"calls": 0, "failures": 0})
    for s in tools:
        by_tool[s.tool_name or ""]["calls"] += 1
        if s.status == "error":
            by_tool[s.tool_name or ""]["failures"] += 1
    llm_errors = sum(1 for s in llm if s.status == "error")

    repeats = analyze_repetitions(trace)
    cat_counts = Counter(r["category"] for r in repeats)
    dup_by_tool = Counter(r["tool_name"] for r in repeats if r["category"] == "exact_duplicate")

    price, price_key = lookup_price(trace.model, trace.provider, pricing)
    cost = estimate_cost(input_tokens, output_tokens, trace.model, trace.provider, pricing)

    largest = max(llm, key=lambda s: s.input_tokens or 0, default=None)
    first_llm = llm[0] if llm else None

    result: dict[str, Any] = {
        "trace_file": trace.path,
        "schema_version": trace.schema_version,
        "run_id": trace.run_id,
        "model": trace.model,
        "provider": trace.provider,
        "task": trace.task,
        "synthetic": trace.synthetic,
        "steps": {"total": len(steps), "llm_calls": len(llm), "tool_calls": len(tools)},
        "tokens": {
            "input": input_tokens,
            "output": output_tokens,
            "total": total_tokens,
            "avg_input_per_llm_call": round(input_tokens / len(llm), 1) if llm else 0.0,
        },
        "time": {
            "total_ms": round(wall_ms, 1),
            "total_source": wall_source,
            "sum_step_latency_ms": round(sum_latency, 1),
            "avg_step_latency_ms": round(avg_latency, 1),
            "avg_llm_latency_ms": round(sum(s.latency_ms for s in llm) / len(llm), 1) if llm else 0.0,
            "avg_tool_latency_ms": round(sum(s.latency_ms for s in tools) / len(tools), 1) if tools else 0.0,
        },
        "tool_failures": {
            "count": len(failed),
            "rate": round(len(failed) / len(tools), 4) if tools else 0.0,
            "by_tool": {k: dict(v) for k, v in sorted(by_tool.items())},
            "errors": [
                {"step_index": s.index, "tool_name": s.tool_name, "error_message": s.error_message}
                for s in failed
            ],
        },
        "llm_errors": llm_errors,
        "repeated_tool_calls": {
            "count": len(repeats),
            "by_category": {c: cat_counts.get(c, 0) for c in REPEAT_CATEGORIES},
            "exact_duplicates_by_tool": dict(dup_by_tool),
            "details": repeats,
            "category_meaning": CATEGORY_MEANING,
        },
        "cost": {
            "estimated_usd": round(cost, 6) if cost is not None else None,
            "pricing_key": price_key,
            "price_per_1m": price,
            "note": PRICING_NOTE,
        },
        "context_growth": {
            "first_llm_input_tokens": (first_llm.input_tokens or 0) if first_llm else 0,
            "largest_llm_input_tokens": (largest.input_tokens or 0) if largest else 0,
            "largest_llm_step_index": largest.index if largest else None,
        },
        "warnings": list(trace.warnings),
    }
    findings = scan_trace(trace)
    result["sensitive_findings"] = findings
    result["warnings"] += warning_lines(findings)
    if result["cost"]["estimated_usd"] is None and total_tokens:
        result["cost"]["status"] = "unknown"
    else:
        result["cost"]["status"] = "known" if result["cost"]["estimated_usd"] is not None else "no_tokens"
    result["context_analysis"] = analyze_context(trace)
    result["recommendations"] = recommend(result) + context_recommendations(result["context_analysis"])
    return result


def recommend(r: dict[str, Any]) -> list[str]:
    """Build recommendations using only numbers measured from this trace."""
    recs: list[str] = []
    tools = r["steps"]["tool_calls"]
    tokens = r["tokens"]
    cats = r["repeated_tool_calls"]["by_category"]
    fails = r["tool_failures"]

    if not tools and not r["steps"]["llm_calls"]:
        return ["The trace has no steps, so there is nothing to analyze."]

    dups = cats["exact_duplicate"]
    if dups and tools:
        names = ", ".join(
            f"{k} x{v}" for k, v in r["repeated_tool_calls"]["exact_duplicates_by_tool"].items()
        )
        recs.append(
            f"{dups} of {tools} tool calls ({dups / tools:.0%}) are exact duplicates ({names}). "
            "Cache or reuse the earlier result instead of calling the tool again."
        )

    retries = cats["retry_after_error"]
    if fails["count"]:
        worst = sorted(fails["by_tool"].items(), key=lambda kv: (-kv[1]["failures"], kv[0]))
        worst_txt = "; ".join(f"{k}: {v['failures']}/{v['calls']} failed" for k, v in worst if v["failures"])
        recs.append(
            f"{fails['count']} of {tools} tool calls failed ({fails['rate']:.0%}) [{worst_txt}]. "
            f"{retries} call(s) were retries after an error. "
            "A failure can be expected (for example a test run that fails before the fix), but repeated "
            "failures of the same tool suggest wrong paths, arguments or permissions; clearer tool error "
            "feedback helps the agent avoid looping."
        )

    explore = cats["iterative_exploration"]
    if explore:
        recs.append(
            f"{explore} repeated tool call(s) look like iterative exploration (same tool with different "
            "arguments, or re-run after other tool calls). These are usually legitimate work, not waste."
        )

    cg = r["context_growth"]
    first, largest = cg["first_llm_input_tokens"], cg["largest_llm_input_tokens"]
    if first and largest >= 2 * first and r["steps"]["llm_calls"] >= 3:
        recs.append(
            f"Context grew from {first:,} input tokens on the first LLM call to {largest:,} on step "
            f"{cg['largest_llm_step_index']} ({largest / first:.1f}x). Summarizing or trimming old tool "
            "output would cut input tokens on later calls."
        )

    if tokens["total"]:
        out_share = tokens["output"] / tokens["total"]
        recs.append(
            f"Tokens: {tokens['input']:,} input + {tokens['output']:,} output = {tokens['total']:,} total; "
            f"output is {out_share:.0%} of the total across {r['steps']['llm_calls']} LLM call(s)."
        )
        if (
            r["cost"]["estimated_usd"] is not None
            and tokens["input"] / tokens["total"] >= 0.8
            and r["steps"]["llm_calls"] >= 3
        ):
            recs.append(
                f"Input tokens are {tokens['input'] / tokens['total']:.0%} of all tokens, so cost is driven "
                "mostly by context size. Smaller tool outputs and prompt caching (where the provider supports it) help most."
            )

    if r["cost"]["estimated_usd"] is None and tokens["total"]:
        recs.append(
            f"No price found for model '{r['model']}'. Add it to a pricing JSON file and pass --pricing to estimate cost."
        )

    if r["llm_errors"]:
        recs.append(f"{r['llm_errors']} LLM call(s) ended with an error; check provider errors or rate limits.")

    if dups == 0 and fails["count"] == 0:
        recs.insert(0, "No exact duplicate tool calls or tool failures were found in this run.")
    return recs
