# Benchmarks: Python v0.3.0 vs Rust v0.4.0

All measurements below were collected by running the reproducible benchmark script [`benchmarks/benchmark_cli.py`](../benchmarks/benchmark_cli.py) against identical workloads using both the Python v0.3.0 reference CLI (`python -m agentharness`) and the compiled Rust v0.4.0 release binary (`rust/target/release/agentharness`).

## Environment & Versions

- **OS / Kernel:** Linux 6.12.115+ (`x86_64`, glibc 2.41)
- **CPU:** Intel Xeon (8 vCPUs)
- **Python:** 3.13.5 (reference implementation, zero third-party runtime dependencies)
- **Rust:** `rustc 1.100.1` (2024 edition; `opt-level = "s"`, `lto = true`, `codegen-units = 1`, `strip = true`)

## Methodology

- **Wall-clock time:** End-to-end subprocess execution time (including process startup, file parsing, analysis, secret scanning, and JSON serialization to stdout), measured with `time.perf_counter()`. Reported values are the **median** of 15 runs (after 2 warmups) for Workload A, and the **median** of 5 runs (after 1 warmup) for Workload B.
- **Peak RSS memory:** Per-child maximum resident set size measured via `os.wait4(pid, 0)[2].ru_maxrss` (reported in MiB).
- **Footprint:** Exact file size of the stripped standalone Rust executable compared with the Python source package (noting that Python requires a Python 3.10+ interpreter on the host).
- **Workloads:**
  - **Workload A (realistic trace):** `examples/traces/sample_context_bloat.json` (27 steps, ~8 KB).
  - **Workload B (large synthetic trace):** Deterministically generated 10,000-step trace (~1.60 MB JSON / ~1.59 MB streaming JSONL) with mixed `llm_call` and `tool_call` events, cache telemetry, and periodic tool errors.

Reproduce locally:

```bash
cd rust && cargo build --release && cd ..
python benchmarks/benchmark_cli.py
```

## Measured Results

### Footprint

| Implementation | Artifact | Size | Runtime Requirement |
|---|---|---|---|
| **Rust v0.4.0** | Stripped standalone binary (`rust/target/release/agentharness`) | **1.08 MB** (1,131,584 bytes) | None (native binary, libc only) |
| **Python v0.3.0** | Source files (`src/agentharness/*.py`) | **134.8 KB** (138,005 bytes) | Requires Python 3.10+ interpreter |

### Workload A: Small Realistic Trace (`sample_context_bloat.json`, median of 15 runs)

| Command | Python Median | Rust Median | Speedup | Python Peak RSS | Rust Peak RSS | Exit Code |
|---|---:|---:|---:|---:|---:|---:|
| `inspect --format json` | 78.26 ms | **1.12 ms** | **69.9x** | 24.98 MB | **14.00 MB** | `0` |
| `check --json` | 78.01 ms | **0.99 ms** | **78.8x** | 24.95 MB | **14.00 MB** | `1` |
| `advise --json` | 80.69 ms | **1.08 ms** | **74.7x** | 24.97 MB | **14.00 MB** | `0` |

> On small traces, most of the wall-clock difference comes from Python interpreter startup (~75 ms) versus native binary startup (~1 ms).

### Workload B: Large Synthetic Trace (10,000 steps, ~1.6 MB, median of 5 runs)

| Command | Python (JSON) | Rust (JSON) | Rust (Streaming JSONL) | Speedup (JSON / JSONL) | Peak RSS (Py / Rs JSON / Rs JSONL) |
|---|---:|---:|---:|---:|---:|
| `inspect --format json` | 393.27 ms | 79.72 ms | **52.10 ms** | **4.9x / 7.5x** | 40.99 / 34.40 / **26.86 MB** |
| `check --json` | 622.00 ms | 75.25 ms | **43.77 ms** | **8.3x / 14.2x** | 38.79 / 34.46 / **25.42 MB** |
| `advise --json` | 379.97 ms | 89.15 ms | **45.03 ms** | **4.3x / 8.4x** | 38.90 / 34.51 / **25.42 MB** |

> Streaming JSONL avoids loading a single giant JSON AST into memory before step validation, cutting peak RSS by ~35% compared to Python and ~26% compared to standard JSON in Rust.
