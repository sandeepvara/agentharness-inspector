"""Context-replay and memory-efficiency diagnostics for agent traces (v0.2.0).

All numbers are computed from the ``input_tokens`` (and optional
``cached_input_tokens``) of the ``llm_call`` steps, in trace order. Traces do not
record what the context actually contained, so replay and savings figures are
*estimates* built from the formulas below. Every formula and threshold is also
included in the JSON report under ``context_analysis.formulas`` /
``context_analysis.thresholds`` so results can be checked by hand.

Notation: let ``in_1 .. in_n`` be the input tokens of the n LLM calls in order,
``T = sum(in_k)``, and ``B = in_1`` (baseline: the first prompt, treated as the
fixed system prompt + task that compaction cannot remove).

* replayed input tokens  R = sum over k=2..n of min(in_(k-1), in_k)
  (the part of each prompt that was at most as large as the previous prompt,
  i.e. context that was very likely re-sent).
* replay ratio = R / T.
* monotonic step: in_k >= in_(k-1);  compaction event: in_k < in_(k-1)
  (context shrank, e.g. compaction, truncation or a cleared history).
* input growth (jump) at call k: in_k - in_(k-1). Positive jumps are attributed
  to the tool calls that ran between LLM call k-1 and LLM call k.
* downstream replay cost of a jump J at call k: J * (n - k)
  (tokens re-sent if the J added tokens stay in context for every later call).
* cache hit rate = sum(cached_input_tokens) / sum(input_tokens) over the LLM
  calls that report ``cached_input_tokens``.
* compaction savings estimate: cap C = B + median(max(0, in_k - in_(k-1)))
  over k=2..n ("baseline + one typical turn's growth").
  Estimated savings S = sum over k of max(0, in_k - C), never more than the
  history above the baseline: S <= sum(max(0, in_k - B)).
"""

from __future__ import annotations

import statistics
from typing import Any

from agentharness.trace import Trace

# Thresholds used only to decide when to print a recommendation. They are
# heuristics, stated in the report; the metrics themselves do not depend on them.
HIGH_REPLAY_RATIO = 0.5
MIN_LLM_CALLS_FOR_REPLAY = 4
LOW_CACHE_HIT_RATE = 0.5
HIGH_CACHE_HIT_RATE = 0.7
SPIKE_SHARE_OF_GROWTH = 0.25
THRASH_MIN_EDITS = 3
TOP_SPIKES = 3

EDIT_TOOL_HINTS = ("edit", "patch", "write", "replace", "apply")
PATH_KEYS = ("path", "file_path", "filepath", "file", "filename", "target_file")

FORMULAS = {
    "replayed_input_tokens": "sum over consecutive LLM calls of min(prev_input_tokens, curr_input_tokens)",
    "replay_ratio": "replayed_input_tokens / total LLM input_tokens",
    "monotonic_step": "curr_input_tokens >= prev_input_tokens",
    "compaction_event": "curr_input_tokens < prev_input_tokens (context shrank)",
    "input_growth": "curr_input_tokens - prev_input_tokens; attributed to tool calls between the two LLM calls",
    "downstream_replay_cost": "jump_tokens * number of LLM calls after the jump (assumes the added tokens stay in context)",
    "cache_hit_rate": "sum(cached_input_tokens) / sum(input_tokens) over LLM calls that report cached_input_tokens",
    "baseline_input_tokens": "input_tokens of the first LLM call (treated as fixed system prompt + task)",
    "compaction_cap": "baseline_input_tokens + median of per-turn growth max(0, curr - prev)",
    "estimated_compaction_savings": "sum over LLM calls of max(0, input_tokens - compaction_cap); upper bound = sum of max(0, input_tokens - baseline)",
    "estimated_uncached_savings": "estimated_compaction_savings * (1 - cache_hit_rate), only when cached_input_tokens is reported",
}

THRESHOLDS = {
    "high_replay_ratio": HIGH_REPLAY_RATIO,
    "min_llm_calls_for_replay": MIN_LLM_CALLS_FOR_REPLAY,
    "low_cache_hit_rate": LOW_CACHE_HIT_RATE,
    "high_cache_hit_rate": HIGH_CACHE_HIT_RATE,
    "spike_share_of_growth": SPIKE_SHARE_OF_GROWTH,
    "thrash_min_edits_same_file": THRASH_MIN_EDITS,
}


def _ratio(a: float, b: float) -> float:
    return round(a / b, 4) if b else 0.0


def _tool_path(args: Any) -> str | None:
    if isinstance(args, dict):
        for k in PATH_KEYS:
            v = args.get(k)
            if isinstance(v, str) and v:
                return v
    return None


def _is_edit_tool(name: str | None) -> bool:
    n = (name or "").lower()
    return any(h in n for h in EDIT_TOOL_HINTS)


def analyze_edit_thrash(trace: Trace) -> dict[str, Any]:
    """Find files edited repeatedly by edit-like tools (possible edit oscillation)."""
    by_file: dict[str, list[int]] = {}
    for pos, s in enumerate(trace.steps):
        if s.type != "tool_call" or not _is_edit_tool(s.tool_name):
            continue
        path = _tool_path(s.tool_args)
        if path is None:
            continue
        by_file.setdefault(path, []).append(s.index)
    repeated = [
        {"path": p, "edits": len(ix), "step_indices": ix}
        for p, ix in sorted(by_file.items(), key=lambda kv: (-len(kv[1]), kv[0]))
        if len(ix) >= 2
    ]
    return {
        "files_edited": len(by_file),
        "repeatedly_edited_files": repeated,
        "thrash_candidates": [r for r in repeated if r["edits"] >= THRASH_MIN_EDITS],
        "note": (
            "Edit-like tool calls (tool name contains "
            + "/".join(EDIT_TOOL_HINTS)
            + ") grouped by file path argument. Repeated edits to one file can be normal "
            "iteration or back-and-forth oscillation; check the edits before treating them as waste."
        ),
    }


def analyze_context(trace: Trace) -> dict[str, Any]:
    steps = trace.steps
    llm_pos = [i for i, s in enumerate(steps) if s.type == "llm_call"]
    ins = [steps[i].input_tokens or 0 for i in llm_pos]
    idxs = [steps[i].index for i in llm_pos]
    n = len(ins)
    total_in = sum(ins)

    transitions: list[dict[str, Any]] = []
    for k in range(1, n):
        prev, curr = ins[k - 1], ins[k]
        between = [
            {"step_index": steps[p].index, "tool_name": steps[p].tool_name, "status": steps[p].status}
            for p in range(llm_pos[k - 1] + 1, llm_pos[k])
            if steps[p].type == "tool_call"
        ]
        transitions.append(
            {
                "from_step_index": idxs[k - 1],
                "to_step_index": idxs[k],
                "prev_input_tokens": prev,
                "curr_input_tokens": curr,
                "change": curr - prev,
                "replayed_tokens": min(prev, curr),
                "kind": "compaction" if curr < prev else "monotonic",
                "tool_calls_between": between,
                "llm_calls_after": n - 1 - k,
            }
        )

    replayed = sum(t["replayed_tokens"] for t in transitions)
    mono = sum(1 for t in transitions if t["kind"] == "monotonic")
    compactions = [t for t in transitions if t["kind"] == "compaction"]
    longest = cur = 1 if n else 0
    for t in transitions:
        cur = cur + 1 if t["kind"] == "monotonic" else 1
        longest = max(longest, cur)
    dropped = sum(-t["change"] for t in compactions)

    baseline = ins[0] if n else 0
    peak = max(ins) if n else 0
    history_above_baseline = sum(max(0, x - baseline) for x in ins)

    growths = [t["change"] for t in transitions if t["change"] > 0]
    total_growth = sum(growths)
    spikes = []
    for t in sorted(
        (t for t in transitions if t["change"] > 0), key=lambda t: (-t["change"], t["to_step_index"])
    )[:TOP_SPIKES]:
        spikes.append(
            {
                "from_step_index": t["from_step_index"],
                "to_step_index": t["to_step_index"],
                "jump_tokens": t["change"],
                "share_of_total_growth": _ratio(t["change"], total_growth),
                "attributed_tool_calls": t["tool_calls_between"],
                "llm_calls_after": t["llm_calls_after"],
                "downstream_replay_cost": t["change"] * t["llm_calls_after"],
            }
        )

    cached_steps = [steps[i] for i in llm_pos if steps[i].cached_input_tokens is not None]
    if cached_steps:
        cached = sum(s.cached_input_tokens or 0 for s in cached_steps)
        cached_base = sum(s.input_tokens or 0 for s in cached_steps)
        cache: dict[str, Any] = {
            "reported": True,
            "llm_calls_reporting_cache": len(cached_steps),
            "llm_calls": n,
            "cached_input_tokens": cached,
            "input_tokens_on_reporting_calls": cached_base,
            "uncached_input_tokens_on_reporting_calls": cached_base - cached,
            "cache_hit_rate": _ratio(cached, cached_base),
        }
    else:
        cache = {
            "reported": False,
            "llm_calls_reporting_cache": 0,
            "llm_calls": n,
            "cached_input_tokens": None,
            "cache_hit_rate": None,
        }

    per_turn_growth = [max(0, t["change"]) for t in transitions]
    median_growth = statistics.median(per_turn_growth) if per_turn_growth else 0
    cap = baseline + median_growth
    raw_savings = sum(max(0, x - cap) for x in ins)
    savings = int(min(raw_savings, history_above_baseline))
    comp: dict[str, Any] = {
        "assumption": (
            f"Working context capped at {cap:,.0f} input tokens per LLM call = baseline "
            f"{baseline:,} (first LLM call, treated as fixed system prompt + task) + median per-turn "
            f"growth {median_growth:,.0f}. Tokens above the cap on each call count as savings. "
            "The baseline itself is never counted as savable."
        ),
        "baseline_input_tokens": baseline,
        "median_per_turn_growth": median_growth,
        "cap_input_tokens": cap,
        "estimated_savings_tokens": savings,
        "estimated_savings_share_of_input": _ratio(savings, total_in),
        "history_above_baseline_tokens": history_above_baseline,
        "estimated_uncached_savings_tokens": None,
    }
    if cache["reported"] and cache["cache_hit_rate"] is not None:
        comp["estimated_uncached_savings_tokens"] = int(round(savings * (1 - cache["cache_hit_rate"])))
        comp["uncached_note"] = (
            "Assumes cached tokens are spread evenly; cached tokens are usually billed at a discount, "
            "so the money saved by compaction is smaller than the raw token savings suggest."
        )

    return {
        "llm_calls": n,
        "total_llm_input_tokens": total_in,
        "baseline_input_tokens": baseline,
        "peak_input_tokens": peak,
        "peak_step_index": idxs[ins.index(peak)] if n else None,
        "history_above_baseline_tokens": history_above_baseline,
        "replay": {
            "replayed_input_tokens": replayed,
            "replay_ratio": _ratio(replayed, total_in),
            "transitions": len(transitions),
            "monotonic_steps": mono,
            "longest_monotonic_run_llm_calls": longest,
            "fully_monotonic": n >= 2 and not compactions,
        },
        "compaction": {
            "compaction_events": len(compactions),
            "tokens_dropped": dropped,
            "events": [
                {
                    "from_step_index": t["from_step_index"],
                    "to_step_index": t["to_step_index"],
                    "prev_input_tokens": t["prev_input_tokens"],
                    "curr_input_tokens": t["curr_input_tokens"],
                    "dropped_tokens": -t["change"],
                }
                for t in compactions
            ],
        },
        "spikes": {"total_positive_growth": total_growth, "top": spikes},
        "cache": cache,
        "compaction_savings_estimate": comp,
        "edit_thrash": analyze_edit_thrash(trace),
        "input_tokens_by_llm_call": [{"step_index": i, "input_tokens": x} for i, x in zip(idxs, ins)],
        "formulas": FORMULAS,
        "thresholds": THRESHOLDS,
    }


def _tool_label(tools: list[dict[str, Any]]) -> str:
    if not tools:
        return "no tool call between these LLM calls (model output or user message)"
    return ", ".join(
        f"{t['tool_name']} (step {t['step_index']}{', failed' if t['status'] == 'error' else ''})" for t in tools
    )


def context_recommendations(ca: dict[str, Any]) -> list[str]:
    recs: list[str] = []
    n = ca["llm_calls"]
    rp = ca["replay"]
    comp = ca["compaction"]
    cache = ca["cache"]
    sav = ca["compaction_savings_estimate"]

    if n >= 2:
        high_replay = (
            n >= MIN_LLM_CALLS_FOR_REPLAY
            and rp["replay_ratio"] >= HIGH_REPLAY_RATIO
            and rp["replayed_input_tokens"] > 0
        )
        if high_replay:
            txt = (
                f"Context replay: an estimated {rp['replayed_input_tokens']:,} input tokens "
                f"({rp['replay_ratio']:.0%} of {ca['total_llm_input_tokens']:,} LLM input tokens) were re-sent "
                f"context (sum of min(previous, current) input over {rp['transitions']} consecutive LLM-call pairs). "
            )
            if rp["fully_monotonic"]:
                txt += (
                    f"Input tokens never dropped across all {n} LLM calls (longest monotonic run: "
                    f"{rp['longest_monotonic_run_llm_calls']} calls), so history was never compacted. "
                )
            else:
                txt += (
                    f"{comp['compaction_events']} compaction event(s) dropped {comp['tokens_dropped']:,} tokens; "
                    f"the longest run without a drop was {rp['longest_monotonic_run_llm_calls']} LLM calls. "
                )
            txt += (
                "Compaction, summarizing old turns, or retrieving only the needed parts of past output "
                "would reduce this replay."
            )
            recs.append(txt)
        elif comp["compaction_events"]:
            recs.append(
                f"Context was compacted or truncated {comp['compaction_events']} time(s) "
                f"({comp['tokens_dropped']:,} input tokens dropped in total); replay ratio is "
                f"{rp['replay_ratio']:.0%}. This looks like healthy context management."
            )

        top = ca["spikes"]["top"]
        if top and n >= 3:
            s = top[0]
            if s["share_of_total_growth"] >= SPIKE_SHARE_OF_GROWTH and s["llm_calls_after"] >= 1:
                recs.append(
                    f"Largest context jump: +{s['jump_tokens']:,} input tokens between steps "
                    f"{s['from_step_index']} and {s['to_step_index']} ({s['share_of_total_growth']:.0%} of all "
                    f"positive growth), after {_tool_label(s['attributed_tool_calls'])}. If those tokens stayed in "
                    f"context, they were re-sent on the {s['llm_calls_after']} later LLM call(s): up to "
                    f"{s['downstream_replay_cost']:,} replayed tokens. Truncate, filter or summarize that output "
                    "before it enters the context."
                )

        if sav["estimated_savings_tokens"] > 0 and n >= MIN_LLM_CALLS_FOR_REPLAY:
            txt = (
                f"Estimated compaction savings: about {sav['estimated_savings_tokens']:,} input tokens "
                f"({sav['estimated_savings_share_of_input']:.0%} of LLM input) if each call's context were capped at "
                f"{sav['cap_input_tokens']:,.0f} tokens (baseline {sav['baseline_input_tokens']:,} + median per-turn "
                f"growth {sav['median_per_turn_growth']:,.0f}). History above the baseline totals "
                f"{sav['history_above_baseline_tokens']:,} tokens, the upper bound."
            )
            if cache["reported"] and cache["cache_hit_rate"] is not None:
                unc = sav["estimated_uncached_savings_tokens"]
                if cache["cache_hit_rate"] >= HIGH_CACHE_HIT_RATE:
                    txt += (
                        f" Cache hit rate is {cache['cache_hit_rate']:.0%}, so much of the replayed context is already "
                        f"served from cache; only about {unc:,} of the saved tokens would be uncached. Compaction "
                        "still helps latency and context-window limits, but the cost saving is smaller."
                    )
                else:
                    txt += (
                        f" About {unc:,} of those saved tokens would be uncached "
                        f"(cache hit rate {cache['cache_hit_rate']:.0%})."
                    )
            recs.append(txt)

        if cache["reported"] and cache["cache_hit_rate"] is not None:
            rate = cache["cache_hit_rate"]
            if rate < LOW_CACHE_HIT_RATE and rp["replay_ratio"] >= HIGH_REPLAY_RATIO and n >= MIN_LLM_CALLS_FOR_REPLAY:
                recs.append(
                    f"Low prompt-cache hit rate: {cache['cached_input_tokens']:,} of "
                    f"{cache['input_tokens_on_reporting_calls']:,} input tokens were cached ({rate:.0%}) on a run "
                    f"where {rp['replay_ratio']:.0%} of input was replayed context. Keeping the prompt prefix stable "
                    "(no changing timestamps or reordered tool definitions) lets providers cache the replayed part."
                )
            elif rate >= HIGH_CACHE_HIT_RATE:
                recs.append(
                    f"Prompt cache is working well: {rate:.0%} of input tokens on the "
                    f"{cache['llm_calls_reporting_cache']} LLM call(s) reporting cache were cached."
                )
        elif n >= MIN_LLM_CALLS_FOR_REPLAY and rp["replay_ratio"] >= HIGH_REPLAY_RATIO:
            recs.append(
                "No 'cached_input_tokens' was reported, so cache efficiency could not be measured. "
                "Record it on llm_call steps to see how much replayed context is billed at the cached rate."
            )

    for f in ca["edit_thrash"]["thrash_candidates"]:
        steps_txt = ", ".join(str(i) for i in f["step_indices"])
        recs.append(
            f"File '{f['path']}' was edited {f['edits']} times (steps {steps_txt}). Repeated edits to one file "
            "can be normal iteration or back-and-forth changes; review them for oscillation."
        )
    return recs
