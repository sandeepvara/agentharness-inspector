"""Loading and validation for the AgentHarness trace format (see docs/trace-format.md)."""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCHEMA_VERSION = "1.0"
STEP_TYPES = ("llm_call", "tool_call")
STATUSES = ("ok", "error")


class TraceError(ValueError):
    """Raised when a trace file cannot be read or does not match the format."""


@dataclass
class Step:
    index: int
    type: str
    latency_ms: float = 0.0
    status: str = "ok"
    input_tokens: int | None = None
    output_tokens: int | None = None
    tool_name: str | None = None
    tool_args: Any = None
    error_message: str | None = None
    cached_input_tokens: int | None = None
    raw: dict = field(default_factory=dict, repr=False)


@dataclass
class Trace:
    path: str
    schema_version: str
    run_id: str
    model: str
    provider: str
    steps: list[Step]
    started_at: datetime | None = None
    ended_at: datetime | None = None
    task: str | None = None
    synthetic: bool = False
    notes: str | None = None
    warnings: list[str] = field(default_factory=list)


def _parse_time(value: Any, label: str) -> datetime | None:
    if value is None:
        return None
    if not isinstance(value, str):
        raise TraceError(f"'{label}' must be an ISO-8601 string")
    text = value.strip()
    if text.endswith("Z") or text.endswith("z"):
        text = text[:-1] + "+00:00"
    try:
        dt = datetime.fromisoformat(text)
    except ValueError as exc:
        raise TraceError(f"'{label}' is not a valid ISO-8601 timestamp: {value!r}") from exc
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return dt


def _int_or_none(value: Any, label: str) -> int | None:
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value < 0:
        raise TraceError(f"'{label}' must be a non-negative number")
    return int(value)


def parse_trace(data: Any, path: str = "<memory>") -> Trace:
    if not isinstance(data, dict):
        raise TraceError("Trace must be a JSON object")
    for key in ("run_id", "model", "steps"):
        if key not in data:
            raise TraceError(f"Missing required field '{key}'")
    raw_steps = data["steps"]
    if not isinstance(raw_steps, list):
        raise TraceError("'steps' must be a list")

    warnings: list[str] = []
    version = str(data.get("schema_version", SCHEMA_VERSION))
    if "schema_version" not in data:
        warnings.append("No 'schema_version' field; assuming " + SCHEMA_VERSION)
    elif version.split(".")[0] != SCHEMA_VERSION.split(".")[0]:
        warnings.append(f"Trace schema_version {version} is newer than supported {SCHEMA_VERSION}")

    steps: list[Step] = []
    for i, raw in enumerate(raw_steps):
        if not isinstance(raw, dict):
            raise TraceError(f"steps[{i}] must be an object")
        stype = raw.get("type")
        if stype not in STEP_TYPES:
            raise TraceError(f"steps[{i}].type must be one of {STEP_TYPES}, got {stype!r}")
        status = raw.get("status", "ok")
        if status not in STATUSES:
            raise TraceError(f"steps[{i}].status must be one of {STATUSES}, got {status!r}")
        latency = raw.get("latency_ms", 0)
        if latency is None:
            latency = 0
        if isinstance(latency, bool) or not isinstance(latency, (int, float)) or latency < 0:
            raise TraceError(f"steps[{i}].latency_ms must be a non-negative number")
        tool_name = raw.get("tool_name")
        if stype == "tool_call" and not tool_name:
            raise TraceError(f"steps[{i}] is a tool_call but has no 'tool_name'")
        if stype == "llm_call" and raw.get("input_tokens") is None and raw.get("output_tokens") is None:
            warnings.append(f"steps[{i}] (llm_call) has no token counts; counted as 0")
        cached = _int_or_none(raw.get("cached_input_tokens"), f"steps[{i}].cached_input_tokens")
        if cached is not None:
            if stype != "llm_call":
                warnings.append(f"steps[{i}] is a {stype}; 'cached_input_tokens' is ignored")
                cached = None
            else:
                inp = _int_or_none(raw.get("input_tokens"), f"steps[{i}].input_tokens") or 0
                if cached > inp:
                    raise TraceError(
                        f"steps[{i}].cached_input_tokens ({cached}) cannot be greater than input_tokens ({inp})"
                    )
        steps.append(
            Step(
                index=int(raw.get("index", i)),
                type=stype,
                latency_ms=float(latency),
                status=status,
                input_tokens=_int_or_none(raw.get("input_tokens"), f"steps[{i}].input_tokens"),
                output_tokens=_int_or_none(raw.get("output_tokens"), f"steps[{i}].output_tokens"),
                tool_name=str(tool_name) if tool_name is not None else None,
                tool_args=raw.get("tool_args"),
                error_message=raw.get("error_message"),
                cached_input_tokens=cached,
                raw=raw,
            )
        )

    return Trace(
        path=path,
        schema_version=version,
        run_id=str(data["run_id"]),
        model=str(data["model"]),
        provider=str(data.get("provider", "unknown")),
        steps=steps,
        started_at=_parse_time(data.get("started_at"), "started_at"),
        ended_at=_parse_time(data.get("ended_at"), "ended_at"),
        task=data.get("task"),
        synthetic=bool(data.get("synthetic", False)),
        notes=data.get("notes"),
        warnings=warnings,
    )


def load_trace(path: str | Path) -> Trace:
    p = Path(path)
    if not p.exists():
        raise TraceError(f"Trace file not found: {p}")
    try:
        text = p.read_text(encoding="utf-8")
    except OSError as exc:
        raise TraceError(f"Could not read {p}: {exc}") from exc
    try:
        data = json.loads(text)
    except json.JSONDecodeError as exc:
        raise TraceError(f"{p} is not valid JSON: {exc}") from exc
    return parse_trace(data, str(p))


def canonical_args(args: Any) -> str:
    """Stable string form of tool arguments, ignoring key order."""
    try:
        return json.dumps(args, sort_keys=True, separators=(",", ":"), default=str)
    except (TypeError, ValueError):
        return repr(args)
