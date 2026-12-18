#!/usr/bin/env python3
"""Reproducible CLI benchmark: Python v0.3.0 vs Rust v0.4.0.

Measures wall-clock execution time (median of N runs), per-process peak RSS
memory (via os.wait4 ru_maxrss), and binary/package footprint on identical
workloads:
  - Workload A: examples/traces/sample_context_bloat.json (small realistic trace)
  - Workload B: deterministically generated 10,000-step trace (JSON + JSONL)

Usage:
    python benchmarks/benchmark_cli.py
"""

from __future__ import annotations

import json
import os
import platform
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
RUST_BIN = REPO_ROOT / "rust" / "target" / "release" / ("agentharness.exe" if os.name == "nt" else "agentharness")
SMALL_TRACE = REPO_ROOT / "examples" / "traces" / "sample_context_bloat.json"


def _run_measured(cmd: list[str]) -> tuple[float, float, int]:
    """Run cmd and return (wall_ms, peak_rss_mb, exit_code)."""
    t0 = time.perf_counter()
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if hasattr(os, "wait4"):
        _, status, rusage = os.wait4(proc.pid, 0)
        wall_ms = (time.perf_counter() - t0) * 1000.0
        exit_code = os.waitstatus_to_exitcode(status)
        # Linux reports ru_maxrss in KiB; macOS reports bytes.
        rss_bytes = rusage.ru_maxrss if sys.platform == "darwin" else rusage.ru_maxrss * 1024
        peak_rss_mb = rss_bytes / (1024 * 1024)
    else:
        exit_code = proc.wait()
        wall_ms = (time.perf_counter() - t0) * 1000.0
        peak_rss_mb = float("nan")
    return wall_ms, peak_rss_mb, exit_code


def _benchmark_cmd(cmd: list[str], warmup: int, runs: int) -> dict:
    for _ in range(warmup):
        _run_measured(cmd)
    times = []
    rss_vals = []
    codes = set()
    for _ in range(runs):
        ms, rss, code = _run_measured(cmd)
        times.append(ms)
        rss_vals.append(rss)
        codes.add(code)
    return {
        "median_ms": round(statistics.median(times), 2),
        "min_ms": round(min(times), 2),
        "max_ms": round(max(times), 2),
        "median_rss_mb": round(statistics.median(rss_vals), 2),
        "exit_codes": sorted(codes),
    }


def _generate_large_traces(tmp: Path, total_steps: int = 10_000) -> tuple[Path, Path]:
    """Deterministically generate a 10,000-step trace in both JSON and JSONL."""
    meta = {
        "schema_version": "1.0",
        "run_id": "bench-synthetic-10k",
        "model": "claude-sonnet-4-5",
        "provider": "anthropic",
        "synthetic": True,
        "started_at": "2026-12-18T10:00:00Z",
        "ended_at": "2026-12-18T10:45:00Z",
        "task": "Synthetic 10,000-step benchmark workload",
    }
    steps = []
    input_tokens = 2000
    for i in range(total_steps):
        if i % 2 == 0:
            input_tokens = 2000 + ((i // 2) % 250) * 120
            steps.append(
                {
                    "index": i,
                    "type": "llm_call",
                    "input_tokens": input_tokens,
                    "output_tokens": 180,
                    "cached_input_tokens": input_tokens // 4,
                    "latency_ms": 420.0,
                    "status": "ok",
                }
            )
        else:
            tool = "read_file" if i % 6 == 1 else ("edit_file" if i % 6 == 3 else "run_tests")
            steps.append(
                {
                    "index": i,
                    "type": "tool_call",
                    "tool_name": tool,
                    "tool_args": {"path": f"src/module_{i % 20}.py", "line": i},
                    "latency_ms": 18.0,
                    "status": "error" if i % 50 == 5 else "ok",
                    "error_message": "File locked" if i % 50 == 5 else None,
                }
            )

    json_path = tmp / "large_10k.json"
    jsonl_path = tmp / "large_10k.jsonl"

    full_doc = dict(meta)
    full_doc["steps"] = steps
    json_path.write_text(json.dumps(full_doc), encoding="utf-8")

    with jsonl_path.open("w", encoding="utf-8") as fh:
        fh.write(json.dumps(meta) + "\n")
        for s in steps:
            fh.write(json.dumps(s) + "\n")

    return json_path, jsonl_path


def main() -> int:
    if not RUST_BIN.exists():
        print(f"error: Rust release binary not found at {RUST_BIN}. Run 'cargo build --release' in rust/.", file=sys.stderr)
        return 2

    py_src_bytes = sum(p.stat().st_size for p in (REPO_ROOT / "src" / "agentharness").rglob("*.py"))
    rust_bin_bytes = RUST_BIN.stat().st_size

    rustc_ver = subprocess.check_output(["rustc", "--version"], text=True).strip()

    results = {
        "environment": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
            "python_version": platform.python_version(),
            "rustc_version": rustc_ver,
        },
        "footprint": {
            "rust_release_binary_bytes": rust_bin_bytes,
            "rust_release_binary_mb": round(rust_bin_bytes / (1024 * 1024), 2),
            "python_source_bytes": py_src_bytes,
            "python_source_kb": round(py_src_bytes / 1024, 1),
        },
        "workload_a_small": {},
        "workload_b_large_10k": {},
    }

    py_cmd = [sys.executable, "-m", "agentharness"]
    rs_cmd = [str(RUST_BIN)]

    # Workload A: sample_context_bloat.json (15 runs, 2 warmup)
    for label, args in [
        ("inspect", ["inspect", str(SMALL_TRACE), "--format", "json"]),
        ("check", ["check", str(SMALL_TRACE), "--json"]),
        ("advise", ["advise", str(SMALL_TRACE), "--json"]),
    ]:
        py_res = _benchmark_cmd(py_cmd + args, warmup=2, runs=15)
        rs_res = _benchmark_cmd(rs_cmd + args, warmup=2, runs=15)
        results["workload_a_small"][label] = {
            "python": py_res,
            "rust": rs_res,
            "speedup_x": round(py_res["median_ms"] / rs_res["median_ms"], 1) if rs_res["median_ms"] else None,
        }

    # Workload B: 10,000-step trace (5 runs, 1 warmup)
    with tempfile.TemporaryDirectory() as td:
        large_json, large_jsonl = _generate_large_traces(Path(td), total_steps=10_000)
        results["workload_b_large_10k"]["file_sizes_kb"] = {
            "json_kb": round(large_json.stat().st_size / 1024, 1),
            "jsonl_kb": round(large_jsonl.stat().st_size / 1024, 1),
        }
        for label, json_args, jsonl_args in [
            ("inspect", ["inspect", str(large_json), "--format", "json"], ["inspect", str(large_jsonl), "--format", "json"]),
            ("check", ["check", str(large_json), "--json"], ["check", str(large_jsonl), "--json"]),
            ("advise", ["advise", str(large_json), "--json"], ["advise", str(large_jsonl), "--json"]),
        ]:
            py_res = _benchmark_cmd(py_cmd + json_args, warmup=1, runs=5)
            rs_json = _benchmark_cmd(rs_cmd + json_args, warmup=1, runs=5)
            rs_jsonl = _benchmark_cmd(rs_cmd + jsonl_args, warmup=1, runs=5)
            results["workload_b_large_10k"][label] = {
                "python_json": py_res,
                "rust_json": rs_json,
                "rust_jsonl": rs_jsonl,
                "speedup_json_x": round(py_res["median_ms"] / rs_json["median_ms"], 1) if rs_json["median_ms"] else None,
                "speedup_jsonl_x": round(py_res["median_ms"] / rs_jsonl["median_ms"], 1) if rs_jsonl["median_ms"] else None,
            }

    print(json.dumps(results, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
