"""Transparent, configurable pricing table for cost estimates.

Prices are **approximate** list prices in USD per 1 million tokens, recorded for
v0.1 (December 2026). Providers change prices often, so always check the
provider's pricing page. You can override or extend this table with a JSON file:

    agentharness inspect trace.json --pricing my_prices.json

The file maps model names (or a "provider/model" or "provider/*" key) to
{"input": <USD per 1M input tokens>, "output": <USD per 1M output tokens>}.
"""

from __future__ import annotations

import json
from pathlib import Path

PRICING_NOTE = (
    "Cost estimates are approximate, based on the built-in pricing table "
    "(USD per 1M tokens, see src/agentharness/pricing.py). Override with --pricing."
)

# USD per 1,000,000 tokens. Approximate; verify against provider pages.
DEFAULT_PRICING: dict[str, dict[str, float]] = {
    # xAI
    "grok-4": {"input": 3.00, "output": 15.00},
    "grok-4-fast": {"input": 0.20, "output": 0.50},
    "grok-3": {"input": 3.00, "output": 15.00},
    "grok-3-mini": {"input": 0.30, "output": 0.50},
    "grok-code-fast-1": {"input": 0.20, "output": 1.50},
    # OpenAI
    "gpt-5": {"input": 1.25, "output": 10.00},
    "gpt-5-mini": {"input": 0.25, "output": 2.00},
    "gpt-4.1": {"input": 2.00, "output": 8.00},
    "gpt-4.1-mini": {"input": 0.40, "output": 1.60},
    "gpt-4o": {"input": 2.50, "output": 10.00},
    "gpt-4o-mini": {"input": 0.15, "output": 0.60},
    # Anthropic
    "claude-opus-4-1": {"input": 15.00, "output": 75.00},
    "claude-sonnet-4-5": {"input": 3.00, "output": 15.00},
    "claude-haiku-4-5": {"input": 1.00, "output": 5.00},
    # Local models have no per-token API charge
    "ollama/*": {"input": 0.0, "output": 0.0},
    "demo/*": {"input": 0.0, "output": 0.0},
}


def load_pricing(path: str | Path | None = None) -> dict[str, dict[str, float]]:
    table = {k: dict(v) for k, v in DEFAULT_PRICING.items()}
    if path is None:
        return table
    p = Path(path)
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"Could not load pricing file {p}: {exc}") from exc
    if not isinstance(data, dict):
        raise ValueError(f"Pricing file {p} must be a JSON object")
    for key, value in data.items():
        if not isinstance(value, dict) or "input" not in value or "output" not in value:
            raise ValueError(f"Pricing entry {key!r} must have 'input' and 'output'")
        table[str(key).lower()] = {"input": float(value["input"]), "output": float(value["output"])}
    return table


def lookup_price(
    model: str, provider: str | None = None, table: dict[str, dict[str, float]] | None = None
) -> tuple[dict[str, float] | None, str | None]:
    """Return (price, matched_key). price is None when the model is unknown."""
    table = table if table is not None else DEFAULT_PRICING
    m = (model or "").lower().strip()
    prov = (provider or "").lower().strip()
    candidates = [m]
    if prov:
        candidates.insert(0, f"{prov}/{m}")
    for c in candidates:
        if c in table:
            return table[c], c
    # tolerate version suffixes, e.g. claude-sonnet-4-5-20250929
    best = None
    for key in table:
        base = key.split("/")[-1]
        if base.endswith("*") or "/" in key and not key.startswith(prov + "/"):
            continue
        if m.startswith(base) and (best is None or len(base) > len(best.split("/")[-1])):
            best = key
    if best:
        return table[best], best
    if prov and f"{prov}/*" in table:
        return table[f"{prov}/*"], f"{prov}/*"
    return None, None


def estimate_cost(
    input_tokens: int,
    output_tokens: int,
    model: str,
    provider: str | None = None,
    table: dict[str, dict[str, float]] | None = None,
) -> float | None:
    price, _ = lookup_price(model, provider, table)
    if price is None:
        return None
    return input_tokens / 1_000_000 * price["input"] + output_tokens / 1_000_000 * price["output"]
