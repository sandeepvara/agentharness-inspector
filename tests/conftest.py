import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
EXAMPLES = ROOT / "examples" / "traces"


@pytest.fixture
def examples_dir() -> Path:
    return EXAMPLES


def make_trace(steps, **extra):
    data = {
        "schema_version": "1.0",
        "run_id": "t",
        "model": "grok-4",
        "provider": "grok",
        "steps": steps,
    }
    data.update(extra)
    return data


def tool(name, args=None, status="ok", latency=10):
    return {"type": "tool_call", "tool_name": name, "tool_args": args or {}, "status": status, "latency_ms": latency}


def llm(i=100, o=10, latency=1000):
    return {"type": "llm_call", "input_tokens": i, "output_tokens": o, "latency_ms": latency}
