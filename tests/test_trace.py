import json

import pytest

from agentharness.trace import TraceError, canonical_args, load_trace, parse_trace
from conftest import llm, make_trace, tool


def test_load_all_sample_traces(examples_dir):
    files = sorted(examples_dir.glob("*.json"))
    assert len(files) == 4
    for f in files:
        t = load_trace(f)
        assert t.synthetic is True, f"{f.name} must be labeled synthetic"
        assert t.steps
        assert t.started_at and t.ended_at and t.ended_at >= t.started_at


def test_missing_file():
    with pytest.raises(TraceError, match="not found"):
        load_trace("does-not-exist.json")


def test_invalid_json(tmp_path):
    p = tmp_path / "bad.json"
    p.write_text("{not json")
    with pytest.raises(TraceError, match="not valid JSON"):
        load_trace(p)


@pytest.mark.parametrize(
    "data,msg",
    [
        ([], "JSON object"),
        ({"model": "m", "steps": []}, "run_id"),
        ({"run_id": "r", "steps": []}, "model"),
        ({"run_id": "r", "model": "m"}, "steps"),
        (make_trace("x"), "list"),
        (make_trace([{"type": "other"}]), "type"),
        (make_trace([{"type": "tool_call"}]), "tool_name"),
        (make_trace([{"type": "llm_call", "status": "weird"}]), "status"),
        (make_trace([{"type": "llm_call", "latency_ms": -1}]), "latency_ms"),
        (make_trace([{"type": "llm_call", "input_tokens": -5}]), "input_tokens"),
    ],
)
def test_validation_errors(data, msg):
    with pytest.raises(TraceError, match=msg):
        parse_trace(data)


def test_defaults_and_warnings():
    t = parse_trace({"run_id": "r", "model": "m", "steps": [llm(), tool("read_file")]})
    assert t.provider == "unknown"
    assert t.steps[1].status == "ok"
    assert any("schema_version" in w for w in t.warnings)


def test_bad_timestamp():
    with pytest.raises(TraceError, match="ISO-8601"):
        parse_trace(make_trace([], started_at="yesterday"))


def test_naive_timestamp_treated_as_utc():
    t = parse_trace(make_trace([], started_at="2026-01-01T00:00:00", ended_at="2026-01-01T00:00:01Z"))
    assert (t.ended_at - t.started_at).total_seconds() == 1


def test_canonical_args_ignores_key_order():
    assert canonical_args({"a": 1, "b": 2}) == canonical_args({"b": 2, "a": 1})
    assert canonical_args({"a": 1}) != canonical_args({"a": 2})


def test_roundtrip_json(tmp_path):
    p = tmp_path / "t.json"
    p.write_text(json.dumps(make_trace([llm(5, 6)])))
    t = load_trace(p)
    assert t.steps[0].input_tokens == 5
