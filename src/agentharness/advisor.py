"""Evidence-backed agent-rule suggestions (``agentharness advise``, v0.3.0).

Every suggestion is triggered by a verified signal in the trace and carries four
parts: Observed problem, Supporting evidence (exact steps/tools/tokens/files),
Suggested behavioral change, and Expected benefit. Nothing generic is added: a
trace with no detected waste signal produces no suggestions.

Step numbers are the trace's step ``index`` values (the same numbers ``inspect``
prints).
"""

from __future__ import annotations

from typing import Any

from agentharness.context_analysis import (
    LOW_CACHE_HIT_RATE,
    MIN_LLM_CALLS_FOR_REPLAY,
    SPIKE_SHARE_OF_GROWTH,
    THRASH_MIN_EDITS,
)
from agentharness.inspect import inspect_trace
from agentharness.trace import Trace, canonical_args

TARGETS = ("agents-md", "claude-md", "cursorrules", "json")
TARGET_FILES = {"agents-md": "AGENTS.md", "claude-md": "CLAUDE.md", "cursorrules": ".cursorrules", "json": "JSON"}

# Replay suggestion trigger: high replay ratio AND context grew well above the
# baseline. A short, efficient run naturally re-sends its small history, so the
# growth condition avoids flagging runs whose context stayed small.
ADVISE_REPLAY_RATIO = 0.80
ADVISE_PEAK_OVER_BASELINE = 3.0
# A context jump is "large" when it adds at least as many tokens as the whole
# first prompt (baseline) and is a big share of total growth.
SPIKE_MIN_JUMP_OVER_BASELINE = 1.0
RETRY_STREAK_MIN_FAILURES = 2

READ_HINTS = ("read", "cat", "open", "view")
LOG_HINTS = ("log",)
TEST_HINTS = ("test", "pytest", "jest", "spec")


def _steps(ix: list[int]) -> str:
    return ", ".join(str(i) for i in ix)


def _tools_label(tools: list[dict[str, Any]]) -> str:
    if not tools:
        return "no tool call (model output or a user message)"
    return ", ".join(
        f"`{t['tool_name']}` at step {t['step_index']}" + (" (failed)" if t["status"] == "error" else "")
        for t in tools
    )


def _rec(rid: str, title: str, problem: str, evidence: list[str], change: str, benefit: str, data: Any) -> dict:
    return {
        "id": rid,
        "title": title,
        "observed_problem": problem,
        "evidence": evidence,
        "suggested_change": change,
        "expected_benefit": benefit,
        "data": data,
    }


def _spike_change(tools: list[dict[str, Any]], trace: Trace) -> str:
    names = " ".join((t["tool_name"] or "").lower() for t in tools)
    paths = []
    idx = {s.index: s for s in trace.steps}
    for t in tools:
        s = idx.get(t["step_index"])
        if s is not None and isinstance(s.tool_args, dict):
            paths += [str(v).lower() for v in s.tool_args.values() if isinstance(v, str)]
    if any(h in names for h in TEST_HINTS):
        return (
            "When running tests, run only the relevant test file or a quiet mode first, and keep only the "
            "failing test names and the key error lines from long test output instead of the full log."
        )
    if any(h in names for h in READ_HINTS) or "shell" in names or "bash" in names:
        if any(h in p for p in paths for h in LOG_HINTS):
            return (
                "Do not read whole log files into context. Search them first (e.g. grep for the error), then read "
                "only the matching lines with a small surrounding range, or the last N lines."
            )
        return (
            "Read large files in targeted line ranges (offset/limit) around the code you need instead of "
            "loading the whole file, and avoid re-reading the same file in full."
        )
    return (
        "Before a large tool output enters the context, filter, truncate or summarize it to the parts "
        "needed for the task."
    )


def failure_streaks(trace: Trace) -> list[dict[str, Any]]:
    """Consecutive calls of the same tool (in tool-call order for that tool) that failed."""
    per_tool: dict[str, list] = {}
    for s in trace.steps:
        if s.type == "tool_call":
            per_tool.setdefault(s.tool_name or "", []).append(s)
    streaks = []
    for name, calls in per_tool.items():
        cur: list = []
        groups: list[list] = []
        for s in calls:
            if s.status == "error":
                cur.append(s)
            else:
                if cur:
                    groups.append(cur)
                cur = []
        if cur:
            groups.append(cur)
        for g in groups:
            if len(g) >= RETRY_STREAK_MIN_FAILURES:
                streaks.append(
                    {
                        "tool_name": name,
                        "failures": len(g),
                        "step_indices": [s.index for s in g],
                        "identical_arguments": len({canonical_args(s.tool_args) for s in g}) == 1,
                        "error_messages": [s.error_message for s in g if s.error_message],
                    }
                )
    return sorted(streaks, key=lambda x: x["step_indices"][0])


def build_advice(trace: Trace, pricing: dict | None = None) -> dict[str, Any]:
    r = inspect_trace(trace, pricing)
    ca = r["context_analysis"]
    n = ca["llm_calls"]
    recs: list[dict[str, Any]] = []
    baseline = ca["baseline_input_tokens"]

    # 1. Large context jumps attributed to tool output
    for s in ca["spikes"]["top"]:
        if (
            s["share_of_total_growth"] >= SPIKE_SHARE_OF_GROWTH
            and s["llm_calls_after"] >= 1
            and baseline > 0
            and s["jump_tokens"] >= SPIKE_MIN_JUMP_OVER_BASELINE * baseline
        ):
            tools = s["attributed_tool_calls"]
            recs.append(
                _rec(
                    "large_tool_output",
                    "Keep large tool outputs out of the context",
                    f"A single step added +{s['jump_tokens']:,} input tokens "
                    f"({s['share_of_total_growth']:.0%} of all context growth) and that output stayed in context.",
                    [
                        f"Input tokens grew from {_tok(ca, s['from_step_index'])} at step {s['from_step_index']} to "
                        f"{_tok(ca, s['to_step_index'])} at step {s['to_step_index']} (+{s['jump_tokens']:,}).",
                        f"Tool call(s) between those LLM calls: {_tools_label(tools)}.",
                        f"The first prompt (baseline) was {baseline:,} tokens, so this jump added at least one full baseline.",
                        f"Re-sent on the {s['llm_calls_after']} later LLM call(s): up to "
                        f"{s['downstream_replay_cost']:,} downstream replayed tokens.",
                    ],
                    _spike_change(tools, trace),
                    f"Removing most of that +{s['jump_tokens']:,}-token output would avoid up to "
                    f"{s['downstream_replay_cost']:,} replayed input tokens on later turns of runs like this one.",
                    s,
                )
            )

    # 2. High replay / uncompacted growth
    rp = ca["replay"]
    comp = ca["compaction"]
    if (
        n >= MIN_LLM_CALLS_FOR_REPLAY
        and rp["replay_ratio"] > ADVISE_REPLAY_RATIO
        and baseline > 0
        and ca["peak_input_tokens"] >= ADVISE_PEAK_OVER_BASELINE * baseline
    ):
        sav = ca["compaction_savings_estimate"]
        if rp["fully_monotonic"]:
            growth = (
                f"Input tokens never dropped across all {n} LLM calls, so the history was never compacted."
            )
        else:
            growth = (
                f"{comp['compaction_events']} compaction event(s) dropped {comp['tokens_dropped']:,} tokens, but "
                f"the longest run without a drop was {rp['longest_monotonic_run_llm_calls']} LLM calls."
            )
        benefit = (
            f"About {sav['estimated_savings_tokens']:,} input tokens "
            f"({sav['estimated_savings_share_of_input']:.0%} of LLM input) could be saved if each call's context "
            f"were capped at {sav['cap_input_tokens']:,.0f} tokens"
        )
        if sav.get("estimated_uncached_savings_tokens") is not None:
            benefit += f"; about {sav['estimated_uncached_savings_tokens']:,} of them are uncached"
        benefit += "."
        recs.append(
            _rec(
                "context_replay",
                "Compact or reset context before it keeps growing",
                f"An estimated {rp['replay_ratio']:.0%} of all LLM input tokens were re-sent history.",
                [
                    f"{rp['replayed_input_tokens']:,} of {ca['total_llm_input_tokens']:,} LLM input tokens replayed "
                    f"(replay ratio {rp['replay_ratio']:.4f}) over {n} LLM calls.",
                    growth,
                    f"Context grew from {baseline:,} tokens on the first LLM call to a peak of "
                    f"{ca['peak_input_tokens']:,} at step {ca['peak_step_index']} "
                    f"({ca['peak_input_tokens'] / baseline:.1f}x the baseline).",
                ],
                "When a subtask is finished (bug located, fix verified) or the context has grown past roughly "
                f"{ADVISE_PEAK_OVER_BASELINE:.0f}x the starting prompt, summarize what was learned (files, findings, "
                "decisions) and continue from that summary, or hand the subtask to a fresh context, instead of "
                "carrying every earlier tool output forward.",
                benefit,
                {"replay": rp, "compaction_events": comp["compaction_events"], "savings": sav},
            )
        )

    # 3. Repeated edits to the same file
    for f in ca["edit_thrash"]["thrash_candidates"]:
        if f["edits"] >= THRASH_MIN_EDITS:
            recs.append(
                _rec(
                    "repeated_file_edits",
                    f"Plan before editing `{f['path']}` again",
                    f"`{f['path']}` was edited {f['edits']} times in one run.",
                    [f"Edit-like tool calls on `{f['path']}` at steps {_steps(f['step_indices'])}."],
                    f"After `{f['path']}` has been edited twice without the check passing, stop editing, re-read "
                    "the current file and the latest error output, and write down the root cause and planned "
                    "change before making another edit. Do not undo and redo earlier edits without new evidence.",
                    "Fewer edit/test cycles on the same file, which means fewer turns and less replayed context. "
                    "(Repeated edits can be normal iteration; review the edits to confirm oscillation.)",
                    f,
                )
            )

    # 4. Exact duplicate tool calls
    dups = [d for d in r["repeated_tool_calls"]["details"] if d["category"] == "exact_duplicate"]
    if dups:
        by_tool: dict[str, list] = {}
        for d in dups:
            by_tool.setdefault(d["tool_name"], []).append(d)
        tools_total = r["steps"]["tool_calls"]
        recs.append(
            _rec(
                "duplicate_tool_calls",
                "Reuse earlier tool results instead of repeating identical calls",
                f"{len(dups)} of {tools_total} tool calls repeated an identical earlier call that had succeeded, "
                "with no other tool call in between.",
                [
                    f"Step {d['step_index']}: `{d['tool_name']}` repeated the identical call from step "
                    f"{d['previous_step_index']}."
                    for d in dups
                ],
                "Before calling "
                + ", ".join(f"`{t}`" for t in sorted(by_tool))
                + ", check whether the same call with the same arguments already ran and nothing changed since; "
                "if so, reuse that earlier result.",
                f"Avoids {len(dups)} redundant tool call(s) and the LLM turns and output tokens spent on them.",
                dups,
            )
        )

    # 5. Consecutive failures of the same tool
    for st in failure_streaks(trace):
        same = " with identical arguments" if st["identical_arguments"] else ""
        msgs = sorted(set(st["error_messages"]))
        ev = [
            f"`{st['tool_name']}` failed on {st['failures']} consecutive calls of that tool{same}, at steps "
            f"{_steps(st['step_indices'])}."
        ]
        if msgs:
            ev.append("Error message(s): " + "; ".join(m[:160] for m in msgs[:3]) + ".")
        recs.append(
            _rec(
                "retry_loop",
                f"Stop and rethink after repeated `{st['tool_name']}` failures",
                f"`{st['tool_name']}` failed {st['failures']} times in a row before the approach changed or it succeeded.",
                ev,
                f"If `{st['tool_name']}` fails twice in a row, do not run it again unchanged: read the error, "
                "check the assumption behind the call (path, arguments, root cause), and change the approach or "
                "ask for clarification.",
                "Avoids retry loops that spend turns and tokens without new information. A single retry after a "
                "transient error is still fine.",
                st,
            )
        )

    # 6. Low prompt-cache hit rate
    cache = ca["cache"]
    if (
        cache["reported"]
        and cache["cache_hit_rate"] is not None
        and cache["cache_hit_rate"] < LOW_CACHE_HIT_RATE
        and n >= MIN_LLM_CALLS_FOR_REPLAY
        and rp["replay_ratio"] >= 0.5
    ):
        recs.append(
            _rec(
                "low_cache_hit_rate",
                "Keep the prompt prefix stable so it can be cached",
                f"Only {cache['cache_hit_rate']:.0%} of input tokens were served from the prompt cache, while most "
                "input was replayed context.",
                [
                    f"{cache['cached_input_tokens']:,} of {cache['input_tokens_on_reporting_calls']:,} input tokens "
                    f"cached ({cache['cache_hit_rate']:.1%}) across {cache['llm_calls_reporting_cache']} LLM calls "
                    "reporting cache.",
                    f"Replay ratio {rp['replay_ratio']:.4f}: {rp['replayed_input_tokens']:,} replayed input tokens.",
                ],
                "Keep the system prompt, tool definitions and instruction files unchanged and in the same order "
                "across turns (no timestamps, counters or reordered tools near the start), and append new "
                "information at the end.",
                "More of the replayed context can be billed at the cheaper cached-token rate and served faster.",
                cache,
            )
        )

    return {
        "trace": trace.path,
        "run_id": trace.run_id,
        "model": trace.model,
        "synthetic": trace.synthetic,
        "recommendations": recs,
        "recommendation_count": len(recs),
        "clean": not recs,
        "signals_checked": [
            "large_tool_output",
            "context_replay",
            "repeated_file_edits",
            "duplicate_tool_calls",
            "retry_loop",
            "low_cache_hit_rate",
        ],
        "warnings": list(trace.warnings),
    }


def _tok(ca: dict[str, Any], step_index: int) -> str:
    for x in ca["input_tokens_by_llm_call"]:
        if x["step_index"] == step_index:
            return f"{x['input_tokens']:,}"
    return "?"


CLEAN_MESSAGE = "No rule changes are recommended based on this trace."


def _header_note(a: dict[str, Any]) -> str:
    note = f"Generated by AgentHarness Inspector from `{a['trace']}` (run `{a['run_id']}`, model `{a['model']}`)."
    if a["synthetic"]:
        note += " NOTE: synthetic sample trace, not a real agent run."
    return note


def render(a: dict[str, Any], target: str) -> str:
    if target not in TARGETS:
        raise ValueError(f"unknown target {target!r}; choose from {', '.join(TARGETS)}")
    recs = a["recommendations"]
    fname = TARGET_FILES[target]
    if target == "cursorrules":
        L = [f"# Suggested additions for {fname}", f"# {_header_note(a)}",
             "# Review before adding. Every suggestion below is backed by evidence from this trace."]
        if not recs:
            L += ["", f"# {CLEAN_MESSAGE}"]
            return "\n".join(L)
        for i, rc in enumerate(recs, 1):
            L += ["", f"# {i}. {rc['title']}", f"- {rc['suggested_change']}",
                  f"  # Observed problem: {rc['observed_problem']}"]
            for j, e in enumerate(rc["evidence"]):
                L.append(f"  # {'Evidence: ' if j == 0 else '          '}{e}")
            L.append(f"  # Expected benefit: {rc['expected_benefit']}")
        return "\n".join(L)

    L = [f"## Suggested rules for {fname} (AgentHarness Inspector)", "", _header_note(a),
         "Review these suggestions before adding them. Each one is backed by evidence from this trace."]
    if not recs:
        L += ["", CLEAN_MESSAGE]
        return "\n".join(L)
    for i, rc in enumerate(recs, 1):
        L += [
            "",
            f"### {i}. {rc['title']}",
            "",
            f"- **Observed problem:** {rc['observed_problem']}",
            "- **Supporting evidence:**",
        ]
        L += [f"  - {e}" for e in rc["evidence"]]
        L += [
            f"- **Suggested behavioral change:** {rc['suggested_change']}",
            f"- **Expected benefit:** {rc['expected_benefit']}",
        ]
    return "\n".join(L)
