"""Text, JSON and Markdown rendering for inspect, benchmark and compare."""

from __future__ import annotations

import json
from typing import Any


def _fmt_ms(ms: float | None) -> str:
    if ms is None:
        return "-"
    if ms >= 1000:
        return f"{ms / 1000:.2f} s"
    return f"{ms:.0f} ms"


def _fmt_cost(c: float | None) -> str:
    return "unknown" if c is None else f"${c:.4f}"


def to_json(data: Any) -> str:
    return json.dumps(data, indent=2, ensure_ascii=False)


# ------------------------------------------------------------------ inspect
def inspect_text(r: dict[str, Any]) -> str:
    L: list[str] = []
    L.append("AgentHarness Inspector - trace report")
    L.append("=" * 40)
    if r["synthetic"]:
        L.append("NOTE: this is a SYNTHETIC sample trace, not a real agent run.")
    L.append(f"File:      {r['trace_file']}")
    L.append(f"Run ID:    {r['run_id']}")
    L.append(f"Model:     {r['model']} (provider: {r['provider']})")
    if r.get("task"):
        L.append(f"Task:      {r['task']}")
    s = r["steps"]
    L.append(f"Steps:     {s['total']} ({s['llm_calls']} LLM calls, {s['tool_calls']} tool calls)")
    L.append("")
    t = r["tokens"]
    L.append("Tokens")
    L.append(f"  Input:   {t['input']:,}")
    L.append(f"  Output:  {t['output']:,}")
    L.append(f"  Total:   {t['total']:,}")
    tm = r["time"]
    L.append("Time")
    L.append(f"  Total execution time:   {_fmt_ms(tm['total_ms'])} (from {tm['total_source']})")
    L.append(f"  Sum of step latencies:  {_fmt_ms(tm['sum_step_latency_ms'])}")
    L.append(f"  Avg latency per step:   {_fmt_ms(tm['avg_step_latency_ms'])}")
    L.append(f"  Avg LLM call latency:   {_fmt_ms(tm['avg_llm_latency_ms'])}")
    L.append(f"  Avg tool call latency:  {_fmt_ms(tm['avg_tool_latency_ms'])}")
    f = r["tool_failures"]
    L.append("Failed tool calls")
    L.append(f"  {f['count']} of {s['tool_calls']} ({f['rate']:.1%})")
    for name, v in f["by_tool"].items():
        L.append(f"    {name}: {v['failures']} failed / {v['calls']} calls")
    for e in f["errors"]:
        msg = f" - {e['error_message']}" if e.get("error_message") else ""
        L.append(f"    step {e['step_index']}: {e['tool_name']}{msg}")
    rp = r["repeated_tool_calls"]
    L.append("Repeated tool calls (categorized, not automatically counted as waste)")
    L.append(f"  {rp['count']} repeated call(s)")
    for cat, n in rp["by_category"].items():
        L.append(f"    {cat}: {n}")
    for d in rp["details"]:
        L.append(
            f"      step {d['step_index']}: {d['tool_name']} -> {d['category']} "
            f"(previous call of this tool: step {d['previous_step_index']})"
        )
    c = r["cost"]
    L.append("Estimated cost")
    if c["estimated_usd"] is None:
        L.append("  unknown (no price for this model; use --pricing)")
    else:
        p = c["price_per_1m"]
        L.append(
            f"  {_fmt_cost(c['estimated_usd'])} (price key '{c['pricing_key']}': "
            f"${p['input']}/1M in, ${p['output']}/1M out)"
        )
    L.append(f"  {c['note']}")
    L.extend(_context_text(r.get("context_analysis")))
    L.append("")
    L.append("Recommendations")
    for i, rec in enumerate(r["recommendations"], 1):
        L.append(f"  {i}. {rec}")
    for w in r["warnings"]:
        L.append(f"Warning: {w}")
    return "\n".join(L)


def inspect_markdown(r: dict[str, Any]) -> str:
    s, t, tm, f, rp, c = (
        r["steps"], r["tokens"], r["time"], r["tool_failures"], r["repeated_tool_calls"], r["cost"],
    )
    L = [f"# AgentHarness Inspector: `{r['run_id']}`", ""]
    if r["synthetic"]:
        L += ["> **Synthetic sample trace** - not a real agent run.", ""]
    L += [f"- Model: `{r['model']}` (provider: `{r['provider']}`)"]
    if r.get("task"):
        L.append(f"- Task: {r['task']}")
    L += [
        "", "| Metric | Value |", "|---|---|",
        f"| Steps | {s['total']} ({s['llm_calls']} LLM, {s['tool_calls']} tool) |",
        f"| Input tokens | {t['input']:,} |",
        f"| Output tokens | {t['output']:,} |",
        f"| Total tokens | {t['total']:,} |",
        f"| Total execution time | {_fmt_ms(tm['total_ms'])} |",
        f"| Avg latency per step | {_fmt_ms(tm['avg_step_latency_ms'])} |",
        f"| Failed tool calls | {f['count']} of {s['tool_calls']} ({f['rate']:.1%}) |",
        f"| Repeated tool calls | {rp['count']} |",
    ]
    for cat, n in rp["by_category"].items():
        L.append(f"| &nbsp;&nbsp;{cat} | {n} |")
    L.append(f"| Estimated cost | {_fmt_cost(c['estimated_usd'])} |")
    if f["by_tool"]:
        L += ["", "## Tool calls by tool", "", "| Tool | Calls | Failures |", "|---|---|---|"]
        for name, v in f["by_tool"].items():
            L.append(f"| {name} | {v['calls']} | {v['failures']} |")
    L.extend(_context_markdown(r.get("context_analysis")))
    L += ["", "## Recommendations", ""]
    L += [f"{i}. {rec}" for i, rec in enumerate(r["recommendations"], 1)]
    L += ["", f"_{c['note']}_"]
    return "\n".join(L)


def _pct(x: float | None) -> str:
    return "-" if x is None else f"{x:.1%}"


def _tools_short(tools: list[dict[str, Any]]) -> str:
    if not tools:
        return "no tool call in between"
    return ", ".join(f"{t['tool_name']} @ step {t['step_index']}" for t in tools)


def _context_text(ca: dict[str, Any] | None) -> list[str]:
    if not ca:
        return []
    rp, cp, cache, sv = ca["replay"], ca["compaction"], ca["cache"], ca["compaction_savings_estimate"]
    L = ["", "Context replay and memory efficiency (estimates from LLM input_tokens)"]
    if ca["llm_calls"] == 0:
        L.append("  No LLM calls in this trace.")
        return L
    L.append(
        f"  Baseline (first LLM call):  {ca['baseline_input_tokens']:,} tokens; "
        f"peak {ca['peak_input_tokens']:,} at step {ca['peak_step_index']}"
    )
    L.append(f"  History above baseline:     {ca['history_above_baseline_tokens']:,} tokens (sum over LLM calls)")
    if ca["llm_calls"] < 2:
        L.append("  Only one LLM call; replay needs at least two.")
        return L
    L.append(
        f"  Replayed input tokens:      {rp['replayed_input_tokens']:,} "
        f"(replay ratio {_pct(rp['replay_ratio'])} of {ca['total_llm_input_tokens']:,} LLM input tokens)"
    )
    L.append(
        f"  Monotonic steps:            {rp['monotonic_steps']} of {rp['transitions']} transitions; "
        f"longest run without a drop: {rp['longest_monotonic_run_llm_calls']} LLM calls"
    )
    L.append(f"  Compaction events:          {cp['compaction_events']} (tokens dropped: {cp['tokens_dropped']:,})")
    for e in cp["events"]:
        L.append(
            f"      steps {e['from_step_index']} -> {e['to_step_index']}: "
            f"{e['prev_input_tokens']:,} -> {e['curr_input_tokens']:,} (-{e['dropped_tokens']:,})"
        )
    if ca["spikes"]["top"]:
        L.append("  Largest context jumps (downstream replay cost = jump x later LLM calls)")
        for sp in ca["spikes"]["top"]:
            L.append(
                f"      steps {sp['from_step_index']} -> {sp['to_step_index']}: +{sp['jump_tokens']:,} "
                f"({_pct(sp['share_of_total_growth'])} of growth) after {_tools_short(sp['attributed_tool_calls'])}; "
                f"{sp['llm_calls_after']} later LLM call(s), downstream replay up to {sp['downstream_replay_cost']:,}"
            )
    if cache["reported"]:
        L.append(
            f"  Prompt cache:               {cache['cached_input_tokens']:,} cached of "
            f"{cache['input_tokens_on_reporting_calls']:,} input tokens "
            f"({_pct(cache['cache_hit_rate'])} hit rate, {cache['llm_calls_reporting_cache']} of "
            f"{cache['llm_calls']} LLM calls report cache)"
        )
    else:
        L.append("  Prompt cache:               not reported (no cached_input_tokens in trace)")
    L.append(
        f"  Compaction savings (est.):  {sv['estimated_savings_tokens']:,} tokens "
        f"({_pct(sv['estimated_savings_share_of_input'])} of LLM input)"
    )
    L.append(f"      assumption: {sv['assumption']}")
    if sv.get("estimated_uncached_savings_tokens") is not None:
        L.append(f"      of which uncached (est.): {sv['estimated_uncached_savings_tokens']:,} tokens")
    th = ca["edit_thrash"]["repeatedly_edited_files"]
    if th:
        L.append(
            "  Repeatedly edited files:    "
            + "; ".join(f"{f['path']} x{f['edits']}" for f in th)
        )
    return L


def _context_markdown(ca: dict[str, Any] | None) -> list[str]:
    if not ca:
        return []
    rp, cp, cache, sv = ca["replay"], ca["compaction"], ca["cache"], ca["compaction_savings_estimate"]
    L = ["", "## Context replay and memory efficiency", "", "| Metric | Value |", "|---|---|"]
    L.append(f"| LLM calls | {ca['llm_calls']} |")
    L.append(f"| Baseline input tokens (first LLM call) | {ca['baseline_input_tokens']:,} |")
    L.append(f"| Peak input tokens | {ca['peak_input_tokens']:,} (step {ca['peak_step_index']}) |")
    L.append(f"| History above baseline | {ca['history_above_baseline_tokens']:,} |")
    L.append(f"| Replayed input tokens (est.) | {rp['replayed_input_tokens']:,} |")
    L.append(f"| Replay ratio | {_pct(rp['replay_ratio'])} |")
    L.append(f"| Monotonic steps | {rp['monotonic_steps']} of {rp['transitions']} |")
    L.append(f"| Longest run without a drop | {rp['longest_monotonic_run_llm_calls']} LLM calls |")
    L.append(f"| Compaction events | {cp['compaction_events']} ({cp['tokens_dropped']:,} tokens dropped) |")
    if cache["reported"]:
        L.append(f"| Prompt cache hit rate | {_pct(cache['cache_hit_rate'])} ({cache['cached_input_tokens']:,} cached) |")
    else:
        L.append("| Prompt cache hit rate | not reported |")
    L.append(f"| Compaction savings (est.) | {sv['estimated_savings_tokens']:,} tokens |")
    if sv.get("estimated_uncached_savings_tokens") is not None:
        L.append(f"| &nbsp;&nbsp;of which uncached (est.) | {sv['estimated_uncached_savings_tokens']:,} |")
    if ca["spikes"]["top"]:
        L += ["", "### Largest context jumps", "",
              "| Steps | Jump | Share of growth | After tool call(s) | Later LLM calls | Downstream replay cost |",
              "|---|---|---|---|---|---|"]
        for sp in ca["spikes"]["top"]:
            L.append(
                f"| {sp['from_step_index']} -> {sp['to_step_index']} | +{sp['jump_tokens']:,} | "
                f"{_pct(sp['share_of_total_growth'])} | {_tools_short(sp['attributed_tool_calls'])} | "
                f"{sp['llm_calls_after']} | {sp['downstream_replay_cost']:,} |"
            )
    L += ["", f"_Savings assumption: {sv['assumption']}_"]
    return L


# ------------------------------------------------------------------ benchmark / compare
def _rows(report: dict[str, Any]) -> list[list[str]]:
    rows = []
    for run in report["runs"]:
        s = run["summary"]
        rows.append([
            run["model"] + (" (simulated)" if run["simulated"] else ""),
            f"{s['passed']}/{s['tasks']}",
            f"{s['pass_rate']:.0%}",
            _fmt_ms(s["avg_latency_ms"]),
            f"{s['input_tokens']:,}",
            f"{s['output_tokens']:,}",
            _fmt_cost(s["estimated_cost_usd"]),
        ])
    return rows


HEADERS = ["Model", "Passed", "Pass rate", "Avg latency", "Input tok", "Output tok", "Est. cost"]


def _task_matrix(report: dict[str, Any]) -> tuple[list[str], list[list[str]]]:
    ids = [t["id"] for t in report["tasks"]]
    rows = []
    for run in report["runs"]:
        by_id = {r["task_id"]: r for r in run["results"]}
        rows.append([run["model"]] + [
            (("PASS" if by_id[i]["passed"] else "FAIL") if i in by_id else "-") for i in ids
        ])
    return ["Model"] + ids, rows


def _ascii_table(headers: list[str], rows: list[list[str]]) -> str:
    widths = [
        max([len(h)] + [len(r[i]) for r in rows]) for i, h in enumerate(headers)
    ]

    def line(cells: list[str]) -> str:
        return "  ".join(c.ljust(widths[i]) if i == 0 else c.rjust(widths[i]) for i, c in enumerate(cells))

    out = [line(headers), "  ".join("-" * w for w in widths)]
    out += [line(r) for r in rows]
    return "\n".join(out)


def _md_table(headers: list[str], rows: list[list[str]]) -> str:
    out = ["| " + " | ".join(headers) + " |", "|" + "|".join("---" for _ in headers) + "|"]
    out += ["| " + " | ".join(r) + " |" for r in rows]
    return "\n".join(out)


def compare_render(report: dict[str, Any], fmt: str = "table") -> str:
    if fmt == "json":
        return to_json(report)
    single = len(report["runs"]) == 1
    title = "AgentHarness benchmark" if single else "AgentHarness model comparison"
    th, trows = _task_matrix(report)
    if fmt == "markdown":
        L = [f"# {title}", ""]
        if report["demo"]:
            L += [f"> **{report['note']}**", ""]
        L += [_md_table(HEADERS, _rows(report)), "", "## Results by task", "", _md_table(th, trows), "", f"_{report['cost_note']}_"]
        return "\n".join(L)
    L = [title, "=" * len(title)]
    if report["demo"]:
        L += ["*** " + report["note"], ""]
    L.append(_ascii_table(HEADERS, _rows(report)))
    L += ["", "Results by task", _ascii_table(th, trows)]
    if single:
        run = report["runs"][0]
        L += ["", "Details"]
        for r in run["results"]:
            L.append(
                f"  {r['task_id']}: {'PASS' if r['passed'] else 'FAIL'} (score {r['score']}) - "
                + "; ".join(r["details"])
            )
    L += ["", report["cost_note"]]
    return "\n".join(L)
