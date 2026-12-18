"""The five reproducible v0.1 benchmark tasks."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Callable

from agentharness.benchmarks import evaluators as ev
from agentharness.benchmarks.evaluators import EvalResult


@dataclass
class Task:
    id: str
    title: str
    prompt: str
    evaluate: Callable[[str], EvalResult]
    evaluation: str  # short description of how it is graded


# ---------------------------------------------------------------- 1. bug fix
BUG_CASES = [
    ([[1, 2, 3, 4]], 2.5),
    ([[5, 1, 3]], 3),
    ([[7]], 7),
    ([[10, 2]], 6.0),
    ([[4, 1, 3, 2, 9, 8]], 3.5),
    ([[-3, -1]], -2.0),
]

BUG_PROMPT = """The Python function below should return the median of a non-empty list of numbers, but it has a bug.

~~~python
def median(values):
    ordered = sorted(values)
    middle = len(ordered) // 2
    return ordered[middle]
~~~

Identify the bug and reply with a corrected version of the function.
Keep the function name median. Return only one Python code block.""".replace("~~~", "\x60\x60\x60")

# ---------------------------------------------------------------- 2. explanation
EXPLAIN_PROMPT = """Explain what this Python function does, including its edge cases (for example an empty list or a k larger than the list):

~~~python
def top_k(items, k):
    counts = {}
    for item in items:
        counts[item] = counts.get(item, 0) + 1
    ranked = sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))
    return [item for item, _ in ranked[:k]]
~~~

Answer in plain text.""".replace("~~~", "\x60\x60\x60")

EXPLAIN_GROUPS = [
    ["frequen", "count", "occurrence", "most common"],
    ["descending", "highest", "most frequent", "decreasing"],
    ["alphabet", "lexicograph", "tie", "name order", "ascending"],
    ["empty"],
    ["k is larger", "k larger", "larger than", "more than", "fewer than k", "all unique", "all items", "exceeds"],
]

# ---------------------------------------------------------------- 3. SQL
SQL_SCHEMA = """
CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, country TEXT NOT NULL);
CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL, amount REAL NOT NULL, status TEXT NOT NULL);
"""
SQL_SEED = """
INSERT INTO customers VALUES (1,'Asha','India'),(2,'Ben','USA'),(3,'Chen','India'),(4,'Divya','India'),(5,'Esha','India'),(6,'Farid','UK');
INSERT INTO orders VALUES
 (1,1,120.0,'paid'),(2,1,80.5,'paid'),(3,2,500.0,'paid'),(4,3,60.0,'paid'),
 (5,4,300.0,'paid'),(6,4,50.0,'cancelled'),(7,5,90.0,'paid'),(8,5,30.0,'paid'),
 (9,3,70.0,'paid'),(10,6,999.0,'paid'),(11,1,10.0,'cancelled');
"""
SQL_REFERENCE = """
SELECT c.name, SUM(o.amount) AS total
FROM customers c JOIN orders o ON o.customer_id = c.id
WHERE c.country = 'India' AND o.status = 'paid'
GROUP BY c.id, c.name
HAVING SUM(o.amount) > 100
ORDER BY total DESC, c.name ASC
"""
SQL_PROMPT = """Given this SQLite schema:

~~~sql
CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, country TEXT NOT NULL);
CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL, amount REAL NOT NULL, status TEXT NOT NULL);
~~~

Write ONE SQLite SELECT query that returns the name and total paid amount of every customer in country 'India'
whose total of orders with status 'paid' is greater than 100.
Return two columns: name and total (the summed amount).
Sort by total descending, and by name ascending to break ties.
Cancelled or other non-paid orders must be ignored.
Return only one SQL code block.""".replace("~~~", "\x60\x60\x60")

# ---------------------------------------------------------------- 4. refactor
REFACTOR_CASES = [
    ([{"a": 3, "b": 5}, "a"], 3),
    ([{"a": 3}, "z"], 0),
    ([{}, "a"], 0),
    ([{"x": 1, "y": 2, "z": 3}, "y"], 2),
    ([{"n": -4}, "n"], -4),
    ([{"k": 0}, "k"], 0),
]
REFACTOR_PROMPT = """Refactor this Python function so it is shorter and easier to read, while keeping exactly the same behaviour
for every input (including missing keys):

~~~python
def get_score(scores, name):
    result = None
    found = False
    for key in scores:
        if key == name:
            found = True
            result = scores[key]
    if found == True:
        return result
    else:
        if found == False:
            return 0
~~~

Keep the function name get_score. Return only one Python code block.""".replace("~~~", "\x60\x60\x60")

# ---------------------------------------------------------------- 5. JSON
JSON_SCHEMA = {
    "type": "object",
    "required": ["name", "version", "language", "license", "dependencies", "scripts"],
    "additionalProperties": False,
    "properties": {
        "name": {"type": "string", "minLength": 1},
        "version": {"type": "string", "minLength": 1},
        "language": {"type": "string", "enum": ["python", "javascript", "go", "rust"]},
        "license": {"type": "string", "enum": ["MIT", "Apache-2.0", "BSD-3-Clause"]},
        "dependencies": {
            "type": "array",
            "items": {
                "type": "object",
                "required": ["name", "version"],
                "additionalProperties": False,
                "properties": {"name": {"type": "string", "minLength": 1}, "version": {"type": "string", "minLength": 1}},
            },
        },
        "scripts": {
            "type": "object",
            "required": ["test"],
            "properties": {"test": {"type": "string", "minLength": 1}},
        },
    },
}
JSON_PROMPT = """Return ONLY a valid JSON object (no explanation, no markdown) describing a software package with exactly these keys:
- "name": string
- "version": string, semantic version like "1.0.0"
- "language": one of "python", "javascript", "go", "rust"
- "license": one of "MIT", "Apache-2.0", "BSD-3-Clause"
- "dependencies": array of objects, each with "name" (string) and "version" (string); include at least one
- "scripts": object with at least a "test" key whose value is a non-empty string
Do not add any other top-level keys."""


def _version_like(d):
    parts = str(d.get("version", "")).split(".")
    return len(parts) == 3 and all(p.isdigit() for p in parts)


def _has_dependency(d):
    return len(d.get("dependencies", [])) >= 1


TASKS: list[Task] = [
    Task(
        id="bug_identification",
        title="Bug identification and fix",
        prompt=BUG_PROMPT,
        evaluate=lambda r: ev.eval_python_function(r, "median", BUG_CASES),
        evaluation="Runs the corrected median() against 6 cases (odd/even lengths, negatives) in a subprocess.",
    ),
    Task(
        id="code_explanation",
        title="Code explanation",
        prompt=EXPLAIN_PROMPT,
        evaluate=lambda r: ev.eval_keywords(r, EXPLAIN_GROUPS, min_groups=4),
        evaluation="Checks the explanation mentions at least 4 of 5 expected concepts (frequency, ordering, tie-break, empty input, large k).",
    ),
    Task(
        id="sql_query_generation",
        title="SQL query generation",
        prompt=SQL_PROMPT,
        evaluate=lambda r: ev.eval_sql(r, SQL_SCHEMA, SQL_SEED, SQL_REFERENCE, ordered=True),
        evaluation="Executes the query on an in-memory SQLite database and compares rows and order with a reference query.",
    ),
    Task(
        id="code_refactoring",
        title="Code refactoring",
        prompt=REFACTOR_PROMPT,
        evaluate=lambda r: ev.eval_python_function(r, "get_score", REFACTOR_CASES),
        evaluation="Runs the refactored get_score() against 6 behaviour-preserving cases in a subprocess.",
    ),
    Task(
        id="structured_json_generation",
        title="Structured JSON generation",
        prompt=JSON_PROMPT,
        evaluate=lambda r: ev.eval_json_schema(
            r,
            JSON_SCHEMA,
            [(_version_like, "version is not like '1.0.0'"), (_has_dependency, "dependencies must contain at least one item")],
        ),
        evaluation="Parses the output as strict JSON and validates required keys, types, enums and extra keys.",
    ),
]

TASK_IDS = [t.id for t in TASKS]


def get_tasks(selection: str = "all") -> list[Task]:
    if not selection or selection.strip().lower() == "all":
        return list(TASKS)
    wanted = [s.strip() for s in selection.split(",") if s.strip()]
    by_id = {t.id: t for t in TASKS}
    unknown = [w for w in wanted if w not in by_id]
    if unknown:
        raise ValueError("Unknown task id(s): " + ", ".join(unknown) + ". Available: " + ", ".join(TASK_IDS))
    return [by_id[w] for w in wanted]
