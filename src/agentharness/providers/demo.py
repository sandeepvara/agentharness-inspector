"""Deterministic offline demo provider.

It never calls the network. Responses are pre-written, SIMULATED sample answers
(some deliberately wrong) so the benchmark and compare commands can be tried
without API keys. Token counts are estimated from text length and latency is a
fixed simulated value per demo model. None of it reflects real model quality.
"""

from __future__ import annotations

from agentharness.providers.base import Completion, Provider, estimate_tokens

F = "\x60\x60\x60"

GOOD = {
    "bug_identification": f"""The bug: for an even number of values the median is the average of the two middle values, but the code returns only the upper middle one.

{F}python
def median(values):
    ordered = sorted(values)
    n = len(ordered)
    middle = n // 2
    if n % 2 == 1:
        return ordered[middle]
    return (ordered[middle - 1] + ordered[middle]) / 2
{F}""",
    "code_explanation": """top_k counts how often each item appears, then sorts items by frequency in descending order (most frequent first). When two items have the same count it breaks the tie alphabetically, by item name ascending. It returns the first k items of that ranking. Edge cases: an empty list returns an empty list; if k is larger than the number of distinct items, it returns all of them; k = 0 returns an empty list.""",
    "sql_query_generation": f"""{F}sql
SELECT c.name, SUM(o.amount) AS total
FROM customers c
JOIN orders o ON o.customer_id = c.id
WHERE c.country = 'India' AND o.status = 'paid'
GROUP BY c.id, c.name
HAVING SUM(o.amount) > 100
ORDER BY total DESC, c.name ASC;
{F}""",
    "code_refactoring": f"""{F}python
def get_score(scores, name):
    return scores.get(name, 0)
{F}""",
    "structured_json_generation": """{
  "name": "agentharness-inspector",
  "version": "0.1.0",
  "language": "python",
  "license": "MIT",
  "dependencies": [{"name": "pytest", "version": ">=7.0"}],
  "scripts": {"test": "pytest"}
}""",
}

# Deliberately imperfect simulated answers, to make demo comparisons show differences.
FLAWED = {
    "bug_unfixed": f"""{F}python
def median(values):
    ordered = sorted(values)
    return ordered[len(ordered) // 2]
{F}""",
    "explain_partial": "The function sorts the items and returns the first k of them.",
    "sql_counts_cancelled": f"""{F}sql
SELECT c.name, SUM(o.amount) AS total
FROM customers c JOIN orders o ON o.customer_id = c.id
WHERE c.country = 'India'
GROUP BY c.id, c.name
HAVING SUM(o.amount) > 100
ORDER BY total DESC, c.name ASC;
{F}""",
    "refactor_broken": f"""{F}python
def get_score(scores, name):
    return scores.get(name)
{F}""",
    "json_trailing_comma": """{
  "name": "demo",
  "version": "1.0.0",
  "language": "python",
  "license": "MIT",
  "dependencies": [{"name": "x", "version": "1.0"}],
  "scripts": {"test": "pytest"},
}""",
    "json_bad_enum": """{"name": "demo", "version": "1.0.0", "language": "python", "license": "GPL-3.0",
 "dependencies": [{"name": "x", "version": "1.0"}], "scripts": {"test": "pytest"}}""",
}

# Simulated latency (ms) per demo model. Made-up, for illustration only.
DEMO_PROFILES: dict[str, dict] = {
    "grok": {"latency_ms": 820, "flawed": {}},
    "openai": {"latency_ms": 1100, "flawed": {"structured_json_generation": "json_trailing_comma"}},
    "gpt": {"latency_ms": 1100, "flawed": {"structured_json_generation": "json_trailing_comma"}},
    "claude": {"latency_ms": 1350, "flawed": {"code_explanation": "explain_partial"}},
    "anthropic": {"latency_ms": 1350, "flawed": {"code_explanation": "explain_partial"}},
    "ollama": {
        "latency_ms": 2400,
        "flawed": {"bug_identification": "bug_unfixed", "sql_query_generation": "sql_counts_cancelled"},
    },
}
DEFAULT_PROFILE = {"latency_ms": 1500, "flawed": {"code_refactoring": "refactor_broken", "structured_json_generation": "json_bad_enum"}}


class DemoProvider(Provider):
    name = "demo"
    requires_key = False

    def __init__(self, model: str, label_provider: str = "demo"):
        super().__init__(model)
        self.label_provider = label_provider
        key = model.lower()
        if key.startswith("demo-"):
            key = key[5:]
        self.profile_name = key if key in DEMO_PROFILES else "default"
        self.profile = DEMO_PROFILES.get(key, DEFAULT_PROFILE)

    @property
    def label(self) -> str:
        return f"demo:{self.model}"

    def complete(self, prompt: str, task_id: str | None = None) -> Completion:
        flawed_key = self.profile["flawed"].get(task_id or "")
        if flawed_key:
            text = FLAWED[flawed_key]
        else:
            text = GOOD.get(task_id or "", "Simulated demo response.")
        return Completion(
            text=text,
            input_tokens=estimate_tokens(prompt),
            output_tokens=estimate_tokens(text),
            latency_ms=float(self.profile["latency_ms"]),
            model=self.model,
            provider="demo",
            simulated=True,
            tokens_estimated=True,
        )
