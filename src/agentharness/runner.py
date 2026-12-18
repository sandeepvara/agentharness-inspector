"""Run benchmark tasks against one or more providers."""

from __future__ import annotations

from datetime import datetime, timezone
from typing import Any, Callable

from agentharness import __version__
from agentharness.benchmarks.tasks import Task
from agentharness.pricing import PRICING_NOTE, estimate_cost
from agentharness.providers.base import Provider, ProviderError

DEMO_NOTE = (
    "DEMO MODE: responses are simulated, pre-written sample answers from the offline demo provider. "
    "Latency and token counts are simulated/estimated. These results do NOT measure any real model."
)


def run_suite(
    provider: Provider,
    tasks: list[Task],
    pricing: dict | None = None,
    keep_responses: bool = True,
    progress: Callable[[str], None] | None = None,
) -> dict[str, Any]:
    results = []
    for task in tasks:
        if progress:
            progress(f"  {provider.label} -> {task.id}")
        row: dict[str, Any] = {"task_id": task.id, "title": task.title}
        try:
            c = provider.complete(task.prompt, task_id=task.id)
        except ProviderError as exc:
            row.update(
                passed=False, score=0.0, details=[f"provider error: {exc}"], error=str(exc),
                latency_ms=None, input_tokens=0, output_tokens=0, estimated_cost_usd=None,
            )
            results.append(row)
            continue
        ev = task.evaluate(c.text)
        cost = estimate_cost(c.input_tokens, c.output_tokens, c.model, provider.name, pricing)
        row.update(
            passed=ev.passed,
            score=round(ev.score, 3),
            details=ev.details,
            latency_ms=round(c.latency_ms, 1),
            input_tokens=c.input_tokens,
            output_tokens=c.output_tokens,
            tokens_estimated=c.tokens_estimated,
            estimated_cost_usd=round(cost, 6) if cost is not None else None,
            simulated=c.simulated,
        )
        if keep_responses:
            row["response"] = c.text
        results.append(row)

    n = len(results)
    passed = sum(1 for r in results if r["passed"])
    lat = [r["latency_ms"] for r in results if r.get("latency_ms") is not None]
    costs = [r["estimated_cost_usd"] for r in results if r.get("estimated_cost_usd") is not None]
    summary = {
        "tasks": n,
        "passed": passed,
        "pass_rate": round(passed / n, 4) if n else 0.0,
        "avg_latency_ms": round(sum(lat) / len(lat), 1) if lat else None,
        "input_tokens": sum(r["input_tokens"] for r in results),
        "output_tokens": sum(r["output_tokens"] for r in results),
        "estimated_cost_usd": round(sum(costs), 6) if len(costs) == n and n else None,
        "errors": sum(1 for r in results if "error" in r),
    }
    summary["total_tokens"] = summary["input_tokens"] + summary["output_tokens"]
    return {
        "model": provider.label,
        "provider": provider.name,
        "model_name": provider.model,
        "simulated": provider.name == "demo",
        "summary": summary,
        "results": results,
    }


def build_report(runs: list[dict[str, Any]], tasks: list[Task], demo: bool) -> dict[str, Any]:
    is_demo = demo or any(r["simulated"] for r in runs)
    return {
        "tool": "agentharness-inspector",
        "version": __version__,
        "generated_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "demo": is_demo,
        "note": DEMO_NOTE if is_demo else None,
        "cost_note": PRICING_NOTE,
        "tasks": [{"id": t.id, "title": t.title, "evaluation": t.evaluation} for t in tasks],
        "runs": runs,
    }
