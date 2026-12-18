import pytest

from agentharness.inspect import analyze_repetitions, inspect_trace
from agentharness.pricing import estimate_cost, load_pricing, lookup_price
from agentharness.trace import load_trace, parse_trace
from conftest import llm, make_trace, tool


def cats(steps):
    return [r["category"] for r in analyze_repetitions(parse_trace(make_trace(steps)))]


def test_exact_duplicate():
    assert cats([tool("read_file", {"p": "a"}), llm(), tool("read_file", {"p": "a"})]) == ["exact_duplicate"]


def test_exact_duplicate_ignores_arg_key_order():
    assert cats([tool("grep", {"a": 1, "b": 2}), tool("grep", {"b": 2, "a": 1})]) == ["exact_duplicate"]


def test_retry_after_error():
    assert cats([tool("read_file", {"p": "a"}, status="error"), tool("read_file", {"p": "b"})]) == ["retry_after_error"]
    assert cats([tool("read_file", {"p": "a"}, status="error"), tool("read_file", {"p": "a"})]) == ["retry_after_error"]


def test_iterative_exploration_different_args():
    assert cats([tool("read_file", {"p": "a"}), tool("read_file", {"p": "b"})]) == ["iterative_exploration"]


def test_same_args_after_other_tool_is_exploration_not_duplicate():
    steps = [tool("read_file", {"p": "a"}), tool("edit_file", {"p": "a"}), tool("read_file", {"p": "a"})]
    assert cats(steps) == ["iterative_exploration"]


def test_different_tools_are_not_repetitions():
    assert cats([tool("read_file"), tool("grep"), tool("shell")]) == []


def test_sample_traces_categories(examples_dir):
    coding = inspect_trace(load_trace(examples_dir / "sample_coding_run.json"))
    assert coding["repeated_tool_calls"]["by_category"] == {
        "exact_duplicate": 2, "retry_after_error": 1, "iterative_exploration": 1,
    }
    failing = inspect_trace(load_trace(examples_dir / "sample_failing_tools.json"))
    assert failing["repeated_tool_calls"]["by_category"]["retry_after_error"] == 3
    assert failing["repeated_tool_calls"]["by_category"]["exact_duplicate"] == 0
    eff = inspect_trace(load_trace(examples_dir / "sample_efficient_run.json"))
    assert eff["repeated_tool_calls"]["by_category"]["exact_duplicate"] == 0


def test_token_time_failure_metrics():
    steps = [
        llm(100, 10, 1000),
        tool("read_file", {"p": "x"}, status="error", latency=50),
        llm(200, 20, 2000),
        tool("read_file", {"p": "y"}, latency=50),
        tool("shell", {}, status="error", latency=100),
    ]
    r = inspect_trace(parse_trace(make_trace(steps)))
    assert r["tokens"] == {"input": 300, "output": 30, "total": 330, "avg_input_per_llm_call": 150.0}
    assert r["steps"] == {"total": 5, "llm_calls": 2, "tool_calls": 3}
    assert r["time"]["sum_step_latency_ms"] == 3200
    assert r["time"]["total_ms"] == 3200
    assert r["time"]["total_source"] == "sum of step latency_ms"
    assert r["time"]["avg_step_latency_ms"] == 640
    f = r["tool_failures"]
    assert f["count"] == 2
    assert f["rate"] == pytest.approx(2 / 3, abs=1e-4)
    assert f["by_tool"]["read_file"] == {"calls": 2, "failures": 1}
    assert f["by_tool"]["shell"] == {"calls": 1, "failures": 1}


def test_wall_clock_time_from_timestamps():
    r = inspect_trace(parse_trace(make_trace(
        [llm()], started_at="2026-01-01T00:00:00Z", ended_at="2026-01-01T00:00:05Z")))
    assert r["time"]["total_ms"] == 5000
    assert r["time"]["total_source"] == "started_at/ended_at"


def test_empty_trace():
    r = inspect_trace(parse_trace(make_trace([])))
    assert r["tokens"]["total"] == 0
    assert r["recommendations"] == ["The trace has no steps, so there is nothing to analyze."]


# ---------------- pricing
def test_cost_calculation():
    assert estimate_cost(1_000_000, 1_000_000, "grok-4") == pytest.approx(18.0)
    assert estimate_cost(500_000, 0, "gpt-4o-mini") == pytest.approx(0.075)
    assert estimate_cost(1000, 1000, "llama3", "ollama") == 0.0


def test_price_lookup_prefix_and_unknown():
    price, key = lookup_price("claude-sonnet-4-5-20250929", "anthropic")
    assert key == "claude-sonnet-4-5"
    assert lookup_price("some-unknown-model", "acme")[0] is None
    assert estimate_cost(10, 10, "some-unknown-model") is None


def test_custom_pricing_file(tmp_path):
    p = tmp_path / "prices.json"
    p.write_text('{"my-model": {"input": 1.0, "output": 2.0}}')
    table = load_pricing(p)
    assert estimate_cost(1_000_000, 1_000_000, "my-model", table=table) == pytest.approx(3.0)
    assert "grok-4" in table


def test_bad_pricing_file(tmp_path):
    p = tmp_path / "prices.json"
    p.write_text('{"my-model": {"input": 1.0}}')
    with pytest.raises(ValueError):
        load_pricing(p)


def test_inspect_cost_and_unknown_model_recommendation():
    r = inspect_trace(parse_trace(make_trace([llm(1_000_000, 0)])))
    assert r["cost"]["estimated_usd"] == pytest.approx(3.0)
    r2 = inspect_trace(parse_trace(make_trace([llm(10, 10)], model="mystery", provider="acme")))
    assert r2["cost"]["estimated_usd"] is None
    assert any("--pricing" in x for x in r2["recommendations"])


# ---------------- recommendations
def test_recommendations_use_measured_numbers(examples_dir):
    r = inspect_trace(load_trace(examples_dir / "sample_coding_run.json"))
    text = " ".join(r["recommendations"])
    assert "2 of 9 tool calls (22%) are exact duplicates" in text
    assert "1 of 9 tool calls failed" in text
    assert f"{r['tokens']['total']:,} total" in text


def test_clean_run_recommendation():
    r = inspect_trace(parse_trace(make_trace([llm(), tool("read_file", {"p": "a"}), llm()])))
    assert r["recommendations"][0].startswith("No exact duplicate")


def test_context_growth_recommendation():
    steps = [llm(1000), tool("a"), llm(1500), tool("b"), llm(3000)]
    r = inspect_trace(parse_trace(make_trace(steps)))
    assert any("Context grew from 1,000" in x and "3,000" in x for x in r["recommendations"])
