"""Cross-language parity tests: Python v0.3.0 reference vs Rust v0.4.0 CLI.

Runs both `python -m agentharness` and the compiled Rust binary on identical
fixtures and asserts matching exit codes, JSON schemas, metrics, budget-gate
decisions, advice triggers, security warnings, and overwrite protection.
"""

from __future__ import annotations

import json
import math
import os
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parent.parent
TRACES_DIR = REPO_ROOT / "examples" / "traces"
EXAMPLE_TRACES = sorted(TRACES_DIR.glob("*.json"))


def _find_rust_bin() -> Path | None:
    env_bin = os.environ.get("AGENTHARNESS_RUST_BIN")
    if env_bin:
        p = Path(env_bin)
        if p.exists():
            return p
    ext = ".exe" if os.name == "nt" else ""
    for profile in ("release", "debug"):
        candidate = REPO_ROOT / "rust" / "target" / profile / f"agentharness{ext}"
        if candidate.exists():
            return candidate
    return None


RUST_BIN = _find_rust_bin()
REQUIRE_PARITY = os.environ.get("AGENTHARNESS_REQUIRE_RUST_PARITY", "").strip().lower() in (
    "1",
    "true",
    "yes",
)

if RUST_BIN is None and not REQUIRE_PARITY:
    pytest.skip(
        "Rust binary not built (set AGENTHARNESS_REQUIRE_RUST_PARITY=1 to require it)",
        allow_module_level=True,
    )


def _run_py(args: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-m", "agentharness", *args],
        capture_output=True,
        text=True,
        cwd=REPO_ROOT,
    )


def _run_rs(args: list[str]) -> subprocess.CompletedProcess[str]:
    assert RUST_BIN is not None, "Rust binary is required for parity tests"
    return subprocess.run(
        [str(RUST_BIN), *args],
        capture_output=True,
        text=True,
        cwd=REPO_ROOT,
    )


def _assert_json_parity(py_val, rs_val, path: str = "$") -> None:
    if isinstance(py_val, bool) or isinstance(rs_val, bool):
        assert type(py_val) is type(rs_val) and py_val == rs_val, f"{path}: {py_val!r} != {rs_val!r}"
        return
    if isinstance(py_val, (int, float)) and isinstance(rs_val, (int, float)):
        assert math.isclose(float(py_val), float(rs_val), rel_tol=1e-6, abs_tol=1e-6), (
            f"{path}: {py_val!r} != {rs_val!r}"
        )
        return
    assert type(py_val) is type(rs_val), f"{path}: type {type(py_val).__name__} != {type(rs_val).__name__}"
    if isinstance(py_val, dict):
        assert set(py_val.keys()) == set(rs_val.keys()), (
            f"{path}: key diff py-rs={set(py_val) - set(rs_val)} rs-py={set(rs_val) - set(py_val)}"
        )
        for k in py_val:
            _assert_json_parity(py_val[k], rs_val[k], f"{path}.{k}")
    elif isinstance(py_val, list):
        assert len(py_val) == len(rs_val), f"{path}: len {len(py_val)} != {len(rs_val)}"
        for i, (a, b) in enumerate(zip(py_val, rs_val)):
            _assert_json_parity(a, b, f"{path}[{i}]")
    else:
        assert py_val == rs_val, f"{path}: {py_val!r} != {rs_val!r}"


@pytest.mark.parametrize("trace_path", EXAMPLE_TRACES, ids=lambda p: p.name)
def test_inspect_json_parity(trace_path: Path) -> None:
    args = ["inspect", str(trace_path), "--format", "json"]
    py, rs = _run_py(args), _run_rs(args)
    assert py.returncode == rs.returncode == 0
    _assert_json_parity(json.loads(py.stdout), json.loads(rs.stdout))


@pytest.mark.parametrize("trace_path", EXAMPLE_TRACES, ids=lambda p: p.name)
def test_check_default_policy_json_parity(trace_path: Path) -> None:
    args = ["check", str(trace_path), "--json"]
    py, rs = _run_py(args), _run_rs(args)
    assert py.returncode == rs.returncode
    _assert_json_parity(json.loads(py.stdout), json.loads(rs.stdout))


@pytest.mark.parametrize("trace_path", EXAMPLE_TRACES, ids=lambda p: p.name)
def test_advise_json_parity(trace_path: Path) -> None:
    args = ["advise", str(trace_path), "--json"]
    py, rs = _run_py(args), _run_rs(args)
    assert py.returncode == rs.returncode == 0
    _assert_json_parity(json.loads(py.stdout), json.loads(rs.stdout))


@pytest.mark.parametrize("target", ["agents-md", "claude-md", "cursorrules"])
def test_advise_text_targets_parity(target: str) -> None:
    trace = TRACES_DIR / "sample_context_bloat.json"
    args = ["advise", str(trace), "--target", target]
    py, rs = _run_py(args), _run_rs(args)
    assert py.returncode == rs.returncode == 0
    assert py.stdout == rs.stdout


def test_unknown_pricing_parity(tmp_path: Path) -> None:
    trace = tmp_path / "unknown_model.json"
    trace.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "run_id": "unk-parity",
                "model": "unpriced-future-model",
                "provider": "future",
                "steps": [
                    {"index": 0, "type": "llm_call", "input_tokens": 1200, "output_tokens": 200}
                ],
            }
        ),
        encoding="utf-8",
    )
    for args in (
        ["inspect", str(trace), "--format", "json"],
        ["check", str(trace), "--max-cost", "1.00", "--json"],
    ):
        py, rs = _run_py(args), _run_rs(args)
        assert py.returncode == rs.returncode
        _assert_json_parity(json.loads(py.stdout), json.loads(rs.stdout))


def test_secret_detection_parity(tmp_path: Path) -> None:
    fake_secret = "sk-proj-PARITY1234567890abcdef1234"
    trace = tmp_path / "secret_trace.json"
    trace.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "run_id": "sec-parity",
                "model": "gpt-4o",
                "provider": "openai",
                "steps": [
                    {
                        "index": 0,
                        "type": "tool_call",
                        "tool_name": "shell",
                        "tool_args": {"cmd": f"export KEY={fake_secret}"},
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    for args in (
        ["inspect", str(trace), "--format", "json"],
        ["check", str(trace), "--json"],
    ):
        py, rs = _run_py(args), _run_rs(args)
        assert py.returncode == rs.returncode
        assert fake_secret not in rs.stdout
        assert fake_secret not in rs.stderr
        _assert_json_parity(json.loads(py.stdout), json.loads(rs.stdout))


def test_config_file_and_cli_override_parity(tmp_path: Path) -> None:
    cfg = tmp_path / "policy.json"
    cfg.write_text(
        json.dumps({"thresholds": {"max_cost": 0.05, "max_replay_ratio": 0.99, "max_duplicate_calls": 0}}),
        encoding="utf-8",
    )
    trace = TRACES_DIR / "sample_coding_run.json"
    args = ["check", str(trace), "--config", str(cfg), "--max-cost", "2.0", "--json"]
    py, rs = _run_py(args), _run_rs(args)
    assert py.returncode == rs.returncode
    _assert_json_parity(json.loads(py.stdout), json.loads(rs.stdout))


def test_advise_overwrite_refusal_parity(tmp_path: Path) -> None:
    out = tmp_path / "AGENTS.md"
    out.write_text("KEEP ME", encoding="utf-8")
    trace = TRACES_DIR / "sample_context_bloat.json"
    args = ["advise", str(trace), "--output", str(out)]
    py, rs = _run_py(args), _run_rs(args)
    assert py.returncode == rs.returncode == 2
    assert out.read_text(encoding="utf-8") == "KEEP ME"


def test_malformed_trace_exit_code_parity(tmp_path: Path) -> None:
    bad = tmp_path / "broken.json"
    bad.write_text("{broken json", encoding="utf-8")
    for sub in ("inspect", "check", "advise"):
        py, rs = _run_py([sub, str(bad)]), _run_rs([sub, str(bad)])
        assert py.returncode == rs.returncode == 2
