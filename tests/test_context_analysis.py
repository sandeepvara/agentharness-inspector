import json

import pytest

from agentharness.cli import main
from agentharness.context_analysis import analyze_context
from agentharness.inspect import inspect_trace
from agentharness.trace import TraceError, load_trace, parse_trace
from conftest import llm, make_trace, tool


def ca(steps):
    return analyze_context(parse_trace(make_trace(steps)))


def cached_llm(i, c):
    d = llm(i)
    d["cached_input_tokens"] = c
    return d


# ------------------------------------------------------------ schema
def test_cached_input_tokens_parsed():
    t = parse_trace(make_trace([cached_llm(1000, 800)]))
    assert t.steps[0].cached_input_tokens == 800


def test_cached_input_tokens_optional():
    t = parse_trace(make_trace([llm(1000)]))
    assert t.steps[0].cached_input_tokens is None


def test_cached_equal_to_input_ok():
    assert parse_trace(make_trace([cached_llm(500, 500)])).steps[0].cached_input_tokens == 500


@pytest.mark.parametrize("c", [-1, "many", True])
def test_cached_invalid_values(c):
    with pytest.raises(TraceError, match="cached_input_tokens"):
        parse_trace(make_trace([cached_llm(500, c)]))


def test_cached_greater_than_input_rejected():
    with pytest.raises(TraceError, match="cannot be greater than input_tokens"):
        parse_trace(make_trace([cached_llm(500, 501)]))


def test_cached_without_input_tokens_rejected_if_positive():
    with pytest.raises(TraceError, match="cached_input_tokens"):
        parse_trace(make_trace([{"type": "llm_call", "output_tokens": 5, "cached_input_tokens": 3}]))


def test_cached_on_tool_call_ignored_with_warning():
    t = tool("read_file")
    t["cached_input_tokens"] = 10
    tr = parse_trace(make_trace([llm(), t]))
    assert tr.steps[1].cached_input_tokens is None
    assert any("cached_input_tokens" in w for w in tr.warnings)


# ------------------------------------------------------------ edge cases
def test_no_llm_calls():
    r = ca([tool("read_file")])
    assert r["llm_calls"] == 0
    assert r["replay"]["replayed_input_tokens"] == 0
    assert r["replay"]["replay_ratio"] == 0.0
    assert r["compaction"]["compaction_events"] == 0


def test_single_llm_call():
    r = ca([llm(1500)])
    assert r["llm_calls"] == 1
    assert r["baseline_input_tokens"] == 1500
    assert r["replay"]["transitions"] == 0
    assert r["replay"]["fully_monotonic"] is False
    assert r["compaction_savings_estimate"]["estimated_savings_tokens"] == 0
    assert inspect_trace(parse_trace(make_trace([llm(1500)])))["recommendations"]


def test_empty_trace():
    r = inspect_trace(parse_trace(make_trace([])))
    assert r["context_analysis"]["llm_calls"] == 0
    assert r["recommendations"] == ["The trace has no steps, so there is nothing to analyze."]


def test_replay_formula_monotonic():
    ins = [1000, 1500, 2000, 2600]
    steps = []
    for x in ins:
        steps += [llm(x), tool("read_file", {"path": f"{x}.py"})]
    r = ca(steps)
    expected = sum(min(a, b) for a, b in zip(ins, ins[1:]))
    assert r["replay"]["replayed_input_tokens"] == expected == 4500
    assert r["replay"]["replay_ratio"] == round(4500 / sum(ins), 4)
    assert r["replay"]["fully_monotonic"] is True
    assert r["replay"]["monotonic_steps"] == 3
    assert r["replay"]["longest_monotonic_run_llm_calls"] == 4
    assert r["replay"]["replay_ratio"] <= 1


def test_replay_uses_min_when_context_drops():
    r = ca([llm(1000), llm(3000), llm(1200)])
    assert r["replay"]["replayed_input_tokens"] == 1000 + 1200


def test_compaction_events_detected():
    r = ca([llm(1000), llm(5000), llm(9000), llm(3000), llm(3500), llm(2000)])
    cp = r["compaction"]
    assert cp["compaction_events"] == 2
    assert cp["tokens_dropped"] == 6000 + 1500
    assert [e["dropped_tokens"] for e in cp["events"]] == [6000, 1500]
    assert r["replay"]["fully_monotonic"] is False
    assert r["replay"]["longest_monotonic_run_llm_calls"] == 3


def test_compacted_trace_not_flagged_as_uncompacted_bloat():
    steps = [llm(2000), llm(6000), llm(10000), llm(3000), llm(4500), llm(6000), llm(2500)]
    res = inspect_trace(parse_trace(make_trace(steps)))
    recs = " ".join(res["recommendations"])
    assert "never compacted" not in recs
    assert res["context_analysis"]["compaction"]["compaction_events"] == 2


def test_baseline_never_counted_as_savings():
    # large fixed system prompt, tiny growth: nothing meaningful to compact
    r = ca([llm(50000), llm(50100), llm(50200), llm(50300), llm(50400)])
    sv = r["compaction_savings_estimate"]
    assert sv["baseline_input_tokens"] == 50000
    assert sv["cap_input_tokens"] == 50100
    assert sv["estimated_savings_tokens"] == 300 + 200 + 100
    assert sv["estimated_savings_tokens"] <= r["history_above_baseline_tokens"]
    # flat context equal to baseline -> zero savings
    r2 = ca([llm(8000)] * 6)
    assert r2["compaction_savings_estimate"]["estimated_savings_tokens"] == 0
    assert r2["history_above_baseline_tokens"] == 0


def test_savings_never_exceed_history_above_baseline():
    for ins in ([100, 900, 50, 7000, 300], [5000, 100, 200, 300], [10, 20, 30, 40, 50, 60]):
        r = ca([llm(x) for x in ins])
        sv = r["compaction_savings_estimate"]
        assert 0 <= sv["estimated_savings_tokens"] <= r["history_above_baseline_tokens"]


def test_spike_attribution_multiple_tool_calls():
    steps = [
        llm(1000),
        tool("read_file", {"path": "big.log"}),
        tool("grep", {"pattern": "x"}),
        llm(9000),
        tool("edit_file", {"path": "a.py"}),
        llm(9300),
        llm(9600),
    ]
    r = ca(steps)
    top = r["spikes"]["top"][0]
    assert top["jump_tokens"] == 8000
    assert top["from_step_index"] == 0 and top["to_step_index"] == 3
    assert [t["tool_name"] for t in top["attributed_tool_calls"]] == ["read_file", "grep"]
    assert top["llm_calls_after"] == 2
    assert top["downstream_replay_cost"] == 16000
    assert r["spikes"]["total_positive_growth"] == 8600


def test_spike_with_no_tool_between():
    r = ca([llm(1000), llm(4000), llm(4200)])
    assert r["spikes"]["top"][0]["attributed_tool_calls"] == []
    res = inspect_trace(parse_trace(make_trace([llm(1000), llm(4000), llm(4200), llm(4400)])))
    assert any("no tool call between" in x for x in res["recommendations"])


def test_drops_are_not_spikes():
    r = ca([llm(5000), llm(1000), llm(1100)])
    assert all(s["jump_tokens"] > 0 for s in r["spikes"]["top"])
    assert len(r["spikes"]["top"]) == 1


# ------------------------------------------------------------ cache
def test_cache_metrics():
    r = ca([cached_llm(1000, 0), cached_llm(2000, 900), cached_llm(3000, 1900)])
    c = r["cache"]
    assert c["reported"] is True
    assert c["cached_input_tokens"] == 2800
    assert c["cache_hit_rate"] == round(2800 / 6000, 4)


def test_cache_partial_reporting_uses_reporting_calls_only():
    r = ca([cached_llm(1000, 500), llm(2000), cached_llm(3000, 2500)])
    c = r["cache"]
    assert c["llm_calls_reporting_cache"] == 2
    assert c["input_tokens_on_reporting_calls"] == 4000
    assert c["cache_hit_rate"] == 0.75


def test_cache_not_reported():
    c = ca([llm(100), llm(200)])["cache"]
    assert c["reported"] is False and c["cache_hit_rate"] is None


def test_low_cache_high_replay_flagged():
    steps = [cached_llm(x, int(x * 0.1)) for x in (1000, 3000, 5000, 7000, 9000)]
    recs = " ".join(inspect_trace(parse_trace(make_trace(steps)))["recommendations"])
    assert "Low prompt-cache hit rate" in recs


def test_high_cache_reduces_uncached_savings_note():
    steps = [cached_llm(x, int(x * 0.9)) for x in (1000, 3000, 5000, 7000, 9000, 11000)]
    res = inspect_trace(parse_trace(make_trace(steps)))
    sv = res["context_analysis"]["compaction_savings_estimate"]
    assert sv["estimated_uncached_savings_tokens"] == round(sv["estimated_savings_tokens"] * 0.1)
    recs = " ".join(res["recommendations"])
    assert "already served from cache" in recs
    assert "Prompt cache is working well" in recs
    assert "Low prompt-cache" not in recs


# ------------------------------------------------------------ edit thrash
def test_edit_thrash_detected():
    steps = [llm(100), tool("edit_file", {"path": "a.py"}), llm(200),
             tool("apply_patch", {"file_path": "a.py"}), llm(300),
             tool("edit_file", {"path": "a.py"}), llm(400), tool("edit_file", {"path": "b.py"})]
    r = ca(steps)
    th = r["edit_thrash"]["thrash_candidates"]
    assert len(th) == 1 and th[0]["path"] == "a.py" and th[0]["edits"] == 3
    recs = " ".join(inspect_trace(parse_trace(make_trace(steps)))["recommendations"])
    assert "'a.py' was edited 3 times" in recs


def test_reads_are_not_edits():
    steps = [tool("read_file", {"path": "a.py"})] * 4
    assert ca(steps)["edit_thrash"]["thrash_candidates"] == []


# ------------------------------------------------------------ sample + outputs
def test_sample_context_bloat(examples_dir):
    t = load_trace(
        examples_dir / "sample_context_bloat.json")
    assert t.synthetic
    res = inspect_trace(t)
    c = res["context_analysis"]
    assert c["llm_calls"] >= 12
    assert c["replay"]["fully_monotonic"] is True
    assert c["cache"]["reported"] is True
    assert all(s.cached_input_tokens is not None for s in t.steps if s.type == "llm_call")


@pytest.mark.parametrize("fmt", ["text", "markdown", "json"])
def test_cli_context_section_all_formats(examples_dir, capsys, fmt):
    assert main(["inspect", str(examples_dir / "sample_context_bloat.json"), "--format", fmt]) == 0
    out = capsys.readouterr().out
    if fmt == "json":
        data = json.loads(out)
        c = data["context_analysis"]
        for key in ("replay", "compaction", "spikes", "cache", "compaction_savings_estimate",
                    "edit_thrash", "formulas", "thresholds", "baseline_input_tokens"):
            assert key in c
        assert "assumption" in c["compaction_savings_estimate"]
    else:
        assert "Context replay and memory efficiency" in out
        assert "assumption" in out.lower() or "Savings assumption" in out
