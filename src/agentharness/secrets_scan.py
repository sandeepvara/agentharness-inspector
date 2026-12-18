"""Lightweight, deterministic detection of secret-looking strings in traces (v0.3.0).

Scans the raw JSON of a trace for a few well-known credential shapes (API keys,
GitHub/AWS tokens, bearer tokens, private key blocks). It is a best-effort
warning, not a security scanner: it can miss secrets and can flag look-alikes.

The secret value is **never** returned or printed. Each finding records only the
pattern name, where it was found (step index), and a redacted preview such as
``sk-***[redacted, 48 chars]``.
"""

from __future__ import annotations

import json
import re
from typing import Any

from agentharness.trace import Trace

PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("openai_or_anthropic_api_key", re.compile(r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_\-]{16,}")),
    ("xai_api_key", re.compile(r"\bxai-[A-Za-z0-9]{16,}")),
    ("github_token", re.compile(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}")),
    ("github_fine_grained_pat", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}")),
    ("aws_access_key_id", re.compile(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b")),
    ("google_api_key", re.compile(r"\bAIza[0-9A-Za-z_\-]{35}\b")),
    ("slack_token", re.compile(r"\bxox[abprs]-[A-Za-z0-9\-]{10,}")),
    ("private_key_block", re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH |DSA )?PRIVATE KEY-----")),
    ("bearer_token", re.compile(r"\bBearer\s+[A-Za-z0-9._\-]{20,}", re.IGNORECASE)),
]


def redact(match: str) -> str:
    """Return a safe preview that reveals at most a short prefix."""
    prefix = match[:4] if len(match) > 12 else match[:2]
    return f"{prefix}***[redacted, {len(match)} chars]"


def _scan_text(text: str, where: str, out: list[dict[str, Any]], seen: set) -> None:
    for name, rx in PATTERNS:
        for m in rx.finditer(text):
            key = (where, name, m.start())
            if key in seen:
                continue
            seen.add(key)
            out.append({"pattern": name, "location": where, "redacted": redact(m.group(0))})


def scan_trace(trace: Trace) -> list[dict[str, Any]]:
    """Find secret-looking strings in a trace. Never includes the secret itself."""
    findings: list[dict[str, Any]] = []
    seen: set = set()
    top = {k: v for k, v in (("task", trace.task), ("notes", trace.notes), ("run_id", trace.run_id)) if v}
    _scan_text(json.dumps(top, default=str), "trace metadata", findings, seen)
    for s in trace.steps:
        _scan_text(json.dumps(s.raw, default=str), f"step {s.index}", findings, seen)
    return findings


def warning_lines(findings: list[dict[str, Any]]) -> list[str]:
    return [
        f"Possible secret in trace ({f['pattern']}) at {f['location']}: {f['redacted']}. "
        "Review and redact the trace before sharing it."
        for f in findings
    ]
