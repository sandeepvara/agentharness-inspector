"""Deterministic evaluators for benchmark responses.

Model-generated Python is executed in a separate subprocess with a timeout and
basic resource limits. This isolates crashes and infinite loops, but it is not a
security sandbox: only benchmark models you trust, or run in a container.
"""

from __future__ import annotations

import json
import re
import sqlite3
import subprocess
import sys
from dataclasses import dataclass, field
from typing import Any

EXEC_TIMEOUT_S = 10

_FENCE = re.compile(r"```([\w+-]*)\s*\n(.*?)(?:```|\Z)", re.DOTALL)


@dataclass
class EvalResult:
    passed: bool
    score: float  # 0.0 - 1.0
    details: list[str] = field(default_factory=list)

    def to_dict(self) -> dict[str, Any]:
        return {"passed": self.passed, "score": round(self.score, 3), "details": self.details}


def extract_code(text: str, langs: tuple[str, ...] = ()) -> str:
    """Return the first fenced code block (preferring the given languages), else the raw text."""
    blocks = _FENCE.findall(text or "")
    if not blocks:
        return (text or "").strip()
    for lang, body in blocks:
        if lang.lower() in langs:
            return body.strip()
    return blocks[0][1].strip()


_RUNNER = r'''
import json, sys
payload = json.loads(sys.stdin.read())
try:
    import resource
    resource.setrlimit(resource.RLIMIT_CPU, (5, 5))
    resource.setrlimit(resource.RLIMIT_AS, (512 * 1024 * 1024, 512 * 1024 * 1024))
except Exception:
    pass
ns = {}
results = []
try:
    exec(compile(payload["code"], "<model_code>", "exec"), ns)
except Exception as exc:
    print(json.dumps({"error": "code failed to load: %s: %s" % (type(exc).__name__, exc)}))
    sys.exit(0)
fn = ns.get(payload["function"])
if not callable(fn):
    print(json.dumps({"error": "function %r not defined" % payload["function"]}))
    sys.exit(0)
for args, expected in payload["cases"]:
    try:
        import copy
        got = fn(*copy.deepcopy(args))
        ok = got == expected and type(got) is type(expected) or got == expected
        results.append({"ok": bool(ok), "got": repr(got)[:200]})
    except Exception as exc:
        results.append({"ok": False, "got": "%s: %s" % (type(exc).__name__, exc)})
print(json.dumps({"results": results}))
'''


def run_python_cases(code: str, function: str, cases: list[tuple[list, Any]]) -> tuple[list[bool], str | None]:
    payload = json.dumps({"code": code, "function": function, "cases": cases})
    try:
        proc = subprocess.run(
            [sys.executable, "-I", "-c", _RUNNER],
            input=payload,
            capture_output=True,
            text=True,
            timeout=EXEC_TIMEOUT_S,
        )
    except subprocess.TimeoutExpired:
        return [False] * len(cases), f"execution timed out after {EXEC_TIMEOUT_S}s"
    try:
        out = json.loads(proc.stdout.strip().splitlines()[-1])
    except (json.JSONDecodeError, IndexError):
        return [False] * len(cases), "execution produced no result: " + proc.stderr.strip()[-300:]
    if "error" in out:
        return [False] * len(cases), out["error"]
    return [r["ok"] for r in out["results"]], None


def eval_python_function(response: str, function: str, cases: list[tuple[list, Any]]) -> EvalResult:
    code = extract_code(response, ("python", "py"))
    oks, err = run_python_cases(code, function, cases)
    if err:
        return EvalResult(False, 0.0, [err])
    passed_n = sum(oks)
    details = [f"{passed_n}/{len(cases)} test cases passed"]
    for i, ok in enumerate(oks):
        if not ok:
            details.append(f"case {i + 1} failed: input {cases[i][0]!r}, expected {cases[i][1]!r}")
    return EvalResult(passed_n == len(cases), passed_n / len(cases), details)


def eval_keywords(response: str, groups: list[list[str]], min_groups: int | None = None) -> EvalResult:
    """Pass when enough keyword groups are mentioned (any keyword in a group counts)."""
    text = (response or "").lower()
    hits = [any(k.lower() in text for k in group) for group in groups]
    n = sum(hits)
    need = min_groups if min_groups is not None else len(groups)
    details = [f"mentioned {n}/{len(groups)} expected concepts (need {need})"]
    for group, hit in zip(groups, hits):
        if not hit:
            details.append("missing: " + " / ".join(group))
    return EvalResult(n >= need, n / len(groups) if groups else 0.0, details)


def _normalize_rows(rows: list[tuple]) -> list[tuple]:
    def norm(v: Any) -> Any:
        if isinstance(v, float):
            return round(v, 6)
        return v

    return [tuple(norm(v) for v in row) for row in rows]


def eval_sql(
    response: str,
    schema_sql: str,
    seed_sql: str,
    reference_sql: str,
    ordered: bool = True,
    forbid: tuple[str, ...] = (),
) -> EvalResult:
    query = extract_code(response, ("sql",))
    query = query.strip().rstrip(";").strip()
    if not query:
        return EvalResult(False, 0.0, ["empty query"])
    if ";" in query:
        return EvalResult(False, 0.0, ["only a single SELECT statement is allowed"])
    if not re.match(r"(?is)^\s*(select|with)\b", query):
        return EvalResult(False, 0.0, ["query must be a SELECT (or WITH ... SELECT)"])
    for word in forbid:
        if re.search(r"(?i)\b" + re.escape(word) + r"\b", query):
            return EvalResult(False, 0.0, [f"query must not use {word}"])
    conn = sqlite3.connect(":memory:")
    try:
        conn.executescript(schema_sql)
        conn.executescript(seed_sql)
        expected = _normalize_rows(conn.execute(reference_sql).fetchall())
        try:
            got = _normalize_rows(conn.execute(query).fetchall())
        except sqlite3.Error as exc:
            return EvalResult(False, 0.0, [f"SQL error: {exc}"])
    finally:
        conn.close()
    if not ordered:
        got, expected = sorted(got, key=repr), sorted(expected, key=repr)
    if got == expected:
        return EvalResult(True, 1.0, [f"result matches reference ({len(expected)} rows)"])
    same_set = sorted(got, key=repr) == sorted(expected, key=repr)
    if same_set:
        return EvalResult(False, 0.5, ["rows are correct but the order is wrong"])
    return EvalResult(False, 0.0, [f"result differs: got {len(got)} rows, expected {len(expected)}"])


_TYPE_MAP = {
    "string": str,
    "integer": int,
    "number": (int, float),
    "boolean": bool,
    "array": list,
    "object": dict,
}


def _check_schema(value: Any, schema: dict, path: str, errors: list[str]) -> None:
    t = schema.get("type")
    if t:
        py = _TYPE_MAP[t]
        if t in ("integer", "number") and isinstance(value, bool):
            errors.append(f"{path}: expected {t}, got boolean")
            return
        if not isinstance(value, py):
            errors.append(f"{path}: expected {t}, got {type(value).__name__}")
            return
    if "enum" in schema and value not in schema["enum"]:
        errors.append(f"{path}: {value!r} not in {schema['enum']}")
    if t == "object":
        for key in schema.get("required", []):
            if key not in value:
                errors.append(f"{path}: missing required key '{key}'")
        props = schema.get("properties", {})
        if schema.get("additionalProperties") is False:
            for key in value:
                if key not in props:
                    errors.append(f"{path}: unexpected key '{key}'")
        for key, sub in props.items():
            if key in value:
                _check_schema(value[key], sub, f"{path}.{key}", errors)
    if t == "array":
        if "minItems" in schema and len(value) < schema["minItems"]:
            errors.append(f"{path}: needs at least {schema['minItems']} items")
        if "items" in schema:
            for i, item in enumerate(value):
                _check_schema(item, schema["items"], f"{path}[{i}]", errors)
    if "minLength" in schema and isinstance(value, str) and len(value.strip()) < schema["minLength"]:
        errors.append(f"{path}: string too short")


def eval_json_schema(response: str, schema: dict, extra_checks: list | None = None) -> EvalResult:
    raw = extract_code(response, ("json",))
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        # try to find a JSON object inside surrounding prose
        m = re.search(r"\{.*\}", response or "", re.DOTALL)
        try:
            data = json.loads(m.group(0)) if m else None
        except json.JSONDecodeError:
            data = None
        if data is None:
            return EvalResult(False, 0.0, [f"output is not valid JSON: {exc.msg}"])
    errors: list[str] = []
    _check_schema(data, schema, "$", errors)
    if not errors and extra_checks:
        for check, message in extra_checks:
            try:
                if not check(data):
                    errors.append(message)
            except Exception:  # noqa: BLE001
                errors.append(message)
    if errors:
        return EvalResult(False, max(0.0, 1 - 0.25 * len(errors)) * 0.9, errors[:6])
    return EvalResult(True, 1.0, ["valid JSON matching the schema"])
