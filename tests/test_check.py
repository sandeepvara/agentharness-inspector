import json

import pytest

from agentharness.checker import DEFAULT_POLICY, CheckConfigError, resolve_thresholds
from agentharness.cli import main
from agentharness.trace import load_trace


def run(capsys, *argv):
    code = main(list(argv))
    out = capsys.readouterr()
    return code, out.out, out.err


def unknown_model_trace(tmp_path, examples_dir):
    d = json.loads((examples_dir / "sample_efficient_run.json").read_text())
    d["model"] = "mystery-model-9"
    d["provider"] = "acme"
    p = tmp_path / "unknown.json"
    p.write_text(json.dumps(d))
    return p


def test_default_policy_fails_bloat(capsys, examples_dir):
    code, out, _ = run(capsys, "check", str(examples_dir / "sample_context_bloat.json"))
    assert code == 1
    assert "[default policy]" in out
    assert "FAIL total_cost_usd" in out and "FAIL replay_ratio" in out
    assert "read_file (step 9)" in out


def test_default_policy_passes_clean(capsys, examples_dir):
    code, out, _ = run(capsys, "check", str(examples_dir / "sample_efficient_run.json"))
    assert code == 0
    assert "Result: PASS (5/5 checks passed)" in out


def test_explicit_flags_evaluate_only_those(capsys, examples_dir):
    code, out, _ = run(
        capsys, "check", str(examples_dir / "sample_coding_run.json"),
        "--max-cost", "0.50", "--max-replay-ratio", "0.80", "--max-duplicate-calls", "2",
    )
    assert code == 1
    assert "[configured]" in out
    assert "retry_loops" not in out and "repeated_file_edits" not in out
    assert "duplicate_tool_calls  2" in out


BLOAT = {
    "max_cost": ("2.0", "0.5", 1),
    "max_replay_ratio": ("0.95", "0.8", 1),
    "max_duplicate_calls": ("0", None, 0),
    "max_tokens": ("600000", "1000", 1),
    "max_retries": ("3", "2", 1),
    "max_file_edits": ("3", "2", 1),
    "min_cache_hit_rate": ("0.05", "0.5", 1),
}


@pytest.mark.parametrize("key", list(BLOAT))
def test_each_threshold_flag(capsys, examples_dir, key):
    ok, bad, _ = BLOAT[key]
    flag = "--" + key.replace("_", "-")
    trace = str(examples_dir / "sample_context_bloat.json")
    code, out, _ = run(capsys, "check", trace, flag, ok, "--json")
    data = json.loads(out)
    assert code == 0 and data["passed"] is True
    assert [c["threshold_key"] for c in data["checks"]] == [key]
    if bad is not None:
        code, out, _ = run(capsys, "check", trace, flag, bad, "--json")
        data = json.loads(out)
        assert code == 1 and data["passed"] is False
        assert data["checks"][0]["evidence"], "failures must cite evidence"


def test_duplicate_calls_fail(capsys, examples_dir):
    code, out, _ = run(capsys, "check", str(examples_dir / "sample_coding_run.json"), "--max-duplicate-calls", "1")
    assert code == 1
    assert "step 9: read_file repeated identical arguments from step 7" in out


def test_retries_and_file_edits_evidence(capsys, examples_dir):
    t = str(examples_dir / "sample_context_bloat.json")
    code, out, _ = run(capsys, "check", t, "--max-retries", "2", "--max-file-edits", "2")
    assert code == 1
    assert "step 15: run_tests retried after step 11 failed" in out
    assert "'src/server/worker.py' edited 3 time(s) at steps 13, 19, 25" in out


def test_json_schema(capsys, examples_dir):
    for extra in ([], ["--format", "json"]):
        code, out, _ = run(capsys, "check", str(examples_dir / "sample_context_bloat.json"), "--json" if not extra else extra[0], *extra[1:])
        d = json.loads(out)
        assert code == 1
        for k in ("passed", "trace", "checks", "summary", "policy", "exit_code"):
            assert k in d
        for c in d["checks"]:
            for k in ("metric", "actual", "threshold", "passed", "explanation", "evidence"):
                assert k in c
        assert d["summary"]["failed_metrics"] == ["total_cost_usd", "replay_ratio"]


def test_config_file_and_cli_override(capsys, tmp_path, examples_dir):
    cfg = tmp_path / "budget.json"
    cfg.write_text(json.dumps({"max_replay_ratio": 0.5, "max_cost": 5}))
    t = str(examples_dir / "sample_efficient_run.json")
    code, out, _ = run(capsys, "check", t, "--config", str(cfg), "--json")
    d = json.loads(out)
    assert code == 1 and d["policy"] == "configured"
    assert d["thresholds"] == {"max_cost": 5, "max_replay_ratio": 0.5}
    code, out, _ = run(capsys, "check", t, "--config", str(cfg), "--max-replay-ratio", "0.9", "--json")
    d = json.loads(out)
    assert code == 0 and d["thresholds"]["max_replay_ratio"] == 0.9
    wrapped = tmp_path / "w.json"
    wrapped.write_text(json.dumps({"thresholds": {"max_tokens": 10}}))
    code, _, _ = run(capsys, "check", t, "--config", str(wrapped))
    assert code == 1


def test_resolve_defaults():
    th, policy = resolve_thresholds({}, None)
    assert policy == "default" and th == DEFAULT_POLICY


BAD_CONFIGS = [
    {"max_foo": 1},
    {"max_replay_ratio": 1.5},
    {"max_cost": -1},
    {"max_retries": 1.5},
    {"max_cost": "cheap"},
    {"max_cost": True},
    [],
]


@pytest.mark.parametrize("cfg", BAD_CONFIGS)
def test_bad_config_exit_2(capsys, tmp_path, examples_dir, cfg):
    p = tmp_path / "c.json"
    p.write_text(json.dumps(cfg))
    code, _, err = run(capsys, "check", str(examples_dir / "sample_efficient_run.json"), "--config", str(p))
    assert code == 2 and "error" in err


def test_empty_config_exit_2(capsys, tmp_path, examples_dir):
    p = tmp_path / "c.json"
    p.write_text("{}")
    code, _, err = run(capsys, "check", str(examples_dir / "sample_efficient_run.json"), "--config", str(p))
    assert code == 2 and "no thresholds" in err


def test_usage_errors_exit_2(capsys, tmp_path, examples_dir):
    t = str(examples_dir / "sample_efficient_run.json")
    assert run(capsys, "check", str(tmp_path / "missing.json"))[0] == 2
    assert run(capsys, "check", t, "--config", str(tmp_path / "nope.json"))[0] == 2
    assert run(capsys, "check", t, "--max-replay-ratio", "2")[0] == 2
    assert run(capsys, "check", t, "--max-cost", "-3")[0] == 2
    with pytest.raises(SystemExit) as e2:
        main(["check", t, "--max-duplicate-calls", "1.5"])
    assert e2.value.code == 2
    bad = tmp_path / "bad.json"
    bad.write_text("{not json")
    assert run(capsys, "check", str(bad))[0] == 2
    with pytest.raises(SystemExit) as e:
        main(["check", t, "--max-cost", "abc"])
    assert e.value.code == 2


def test_unknown_pricing_not_treated_as_zero(capsys, tmp_path, examples_dir):
    p = unknown_model_trace(tmp_path, examples_dir)
    code, out, _ = run(capsys, "check", str(p), "--max-cost", "0.50", "--json")
    d = json.loads(out)
    assert code == 1
    assert d["pricing_status"] == "unknown"
    c = d["checks"][0]
    assert c["actual"] is None and c["status"] == "cost_unknown" and c["passed"] is False
    assert "could not be verified" in c["explanation"] and "NOT treated as $0.00" in c["explanation"]
    code, out, _ = run(capsys, "check", str(p))
    assert code == 1 and "Pricing: UNKNOWN" in out and "$0.0000" not in out


def test_unknown_pricing_with_pricing_override(capsys, tmp_path, examples_dir):
    p = unknown_model_trace(tmp_path, examples_dir)
    prices = tmp_path / "prices.json"
    prices.write_text(json.dumps({"mystery-model-9": {"input": 1.0, "output": 2.0}}))
    code, out, _ = run(capsys, "check", str(p), "--max-cost", "0.50", "--pricing", str(prices), "--json")
    d = json.loads(out)
    assert code == 0 and d["pricing_status"] == "known" and d["checks"][0]["actual"] > 0


def test_unknown_pricing_only_flagged_when_cost_not_checked(capsys, tmp_path, examples_dir):
    p = unknown_model_trace(tmp_path, examples_dir)
    code, out, _ = run(capsys, "check", str(p), "--max-tokens", "1000000")
    assert code == 0 and "Pricing: UNKNOWN" in out


def test_min_cache_without_telemetry_fails(capsys, examples_dir):
    code, out, _ = run(capsys, "check", str(examples_dir / "sample_efficient_run.json"), "--min-cache-hit-rate", "0.5", "--json")
    d = json.loads(out)
    assert code == 1 and d["checks"][0]["status"] == "cache_not_reported"


def test_single_llm_call_replay_not_applicable(capsys, tmp_path):
    p = tmp_path / "one.json"
    p.write_text(json.dumps({"run_id": "x", "model": "grok-4", "steps": [{"type": "llm_call", "input_tokens": 10, "output_tokens": 1}]}))
    code, out, _ = run(capsys, "check", str(p), "--max-replay-ratio", "0.1", "--json")
    assert code == 0 and json.loads(out)["checks"][0]["status"] == "not_applicable"


def test_check_output_file(capsys, tmp_path, examples_dir):
    o = tmp_path / "r.json"
    code = main(["check", str(examples_dir / "sample_context_bloat.json"), "--json", "-o", str(o)])
    capsys.readouterr()
    assert code == 1 and json.loads(o.read_text())["passed"] is False


SECRETS = {
    "openai": "sk-proj-" + "a1B2" * 8,
    "xai": "xai-" + "Z9y8" * 6,
    "github": "ghp_" + "Q7w6" * 9,
    "aws": "AKIA" + "B3C4D5E6F7G8H9J1",
}


def secret_trace(tmp_path, examples_dir):
    d = json.loads((examples_dir / "sample_efficient_run.json").read_text())
    d["steps"][3]["result"] = "keys: " + " ".join(SECRETS.values())
    d["notes"] = "Authorization: Bearer " + "tok3n" * 6
    p = tmp_path / "secret.json"
    p.write_text(json.dumps(d))
    return p


def test_secret_warning_in_inspect_and_check_is_redacted(capsys, tmp_path, examples_dir):
    p = secret_trace(tmp_path, examples_dir)
    for argv in (["inspect", str(p)], ["inspect", str(p), "--format", "json"], ["check", str(p)], ["check", str(p), "--json"]):
        code, out, err = run(capsys, *argv)
        assert "Possible secret" in out
        assert "redacted" in out
        for v in SECRETS.values():
            assert v not in out and v not in err
            assert v[5:] not in out
        assert "tok3n" * 6 not in out


def test_no_secret_warning_on_samples(capsys, examples_dir):
    for f in examples_dir.glob("*.json"):
        _, out, _ = run(capsys, "inspect", str(f), "--format", "json")
        assert json.loads(out)["sensitive_findings"] == []


def test_library_measure(examples_dir):
    t = load_trace(examples_dir / "sample_context_bloat.json")
    from agentharness.checker import measure

    _, m = measure(t)
    assert m["repeated_file_edits"] == 3 and m["retry_loops"] == 3
    with pytest.raises(CheckConfigError):
        resolve_thresholds({"max_cost": float("nan")})
