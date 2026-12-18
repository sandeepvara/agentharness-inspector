import pytest

from agentharness.benchmarks import evaluators as ev
from agentharness.benchmarks.tasks import TASKS, get_tasks
from agentharness.providers.demo import FLAWED, GOOD

F = "```"
BY_ID = {t.id: t for t in TASKS}


def test_five_tasks():
    assert [t.id for t in TASKS] == [
        "bug_identification", "code_explanation", "sql_query_generation",
        "code_refactoring", "structured_json_generation",
    ]


def test_task_selection():
    assert len(get_tasks("all")) == 5
    assert [t.id for t in get_tasks("code_refactoring,bug_identification")] == ["code_refactoring", "bug_identification"]
    with pytest.raises(ValueError, match="Unknown task"):
        get_tasks("nope")


def test_prompts_contain_code_fences():
    assert F + "python" in BY_ID["bug_identification"].prompt


def test_good_demo_answers_pass_all():
    for t in TASKS:
        res = t.evaluate(GOOD[t.id])
        assert res.passed, (t.id, res.details)


# ---------------- bug identification
def test_bug_unfixed_fails():
    res = BY_ID["bug_identification"].evaluate(FLAWED["bug_unfixed"])
    assert not res.passed
    assert res.score < 1


def test_bug_syntax_error_and_missing_function():
    assert not BY_ID["bug_identification"].evaluate("def median(:").passed
    res = BY_ID["bug_identification"].evaluate("def other(): pass")
    assert not res.passed and "not defined" in res.details[0]


def test_infinite_loop_times_out(monkeypatch):
    monkeypatch.setattr(ev, "EXEC_TIMEOUT_S", 2)
    res = BY_ID["bug_identification"].evaluate("def median(v):\n    while True: pass")
    assert not res.passed and "timed out" in res.details[0]


def test_code_without_fence_is_accepted():
    code = "def median(values):\n    s = sorted(values)\n    n = len(s)\n    return s[n//2] if n % 2 else (s[n//2-1] + s[n//2]) / 2"
    assert BY_ID["bug_identification"].evaluate(code).passed


# ---------------- explanation
def test_explanation_partial_fails():
    res = BY_ID["code_explanation"].evaluate(FLAWED["explain_partial"])
    assert not res.passed
    assert any("missing" in d for d in res.details)


def test_explanation_four_of_five_passes():
    text = "It counts occurrences and returns the most frequent items in descending order, breaking ties alphabetically. An empty list gives []."
    assert BY_ID["code_explanation"].evaluate(text).passed


# ---------------- SQL
def test_sql_wrong_filter_fails():
    res = BY_ID["sql_query_generation"].evaluate(FLAWED["sql_counts_cancelled"])
    assert not res.passed


def test_sql_syntax_error():
    res = BY_ID["sql_query_generation"].evaluate("SELEC name FROM")
    assert not res.passed


def test_sql_rejects_writes_and_multiple_statements():
    assert not BY_ID["sql_query_generation"].evaluate("DROP TABLE orders").passed
    assert not BY_ID["sql_query_generation"].evaluate("SELECT 1; DELETE FROM orders").passed


def test_sql_wrong_order_partial_score():
    q = """SELECT c.name, SUM(o.amount) AS total FROM customers c JOIN orders o ON o.customer_id = c.id
    WHERE c.country = 'India' AND o.status = 'paid' GROUP BY c.id, c.name HAVING SUM(o.amount) > 100 ORDER BY total ASC"""
    res = BY_ID["sql_query_generation"].evaluate(q)
    assert not res.passed and res.score == 0.5


def test_sql_plain_text_without_fence():
    q = ("SELECT c.name AS name, SUM(o.amount) AS total FROM customers c JOIN orders o ON o.customer_id = c.id "
         "WHERE c.country = 'India' AND o.status = 'paid' GROUP BY c.id ORDER BY total DESC, name ASC")
    assert BY_ID["sql_query_generation"].evaluate(q).passed


# ---------------- refactoring
def test_refactor_broken_fails():
    res = BY_ID["code_refactoring"].evaluate(FLAWED["refactor_broken"])
    assert not res.passed


def test_refactor_original_behaviour_passes():
    code = F + "python\ndef get_score(scores, name):\n    if name in scores:\n        return scores[name]\n    return 0\n" + F
    assert BY_ID["code_refactoring"].evaluate(code).passed


# ---------------- JSON
def test_json_trailing_comma_fails():
    res = BY_ID["structured_json_generation"].evaluate(FLAWED["json_trailing_comma"])
    assert not res.passed and "not valid JSON" in res.details[0]


def test_json_bad_enum_fails():
    res = BY_ID["structured_json_generation"].evaluate(FLAWED["json_bad_enum"])
    assert not res.passed and any("GPL" in d for d in res.details)


def test_json_in_fence_and_prose():
    body = GOOD["structured_json_generation"]
    assert BY_ID["structured_json_generation"].evaluate(F + "json\n" + body + "\n" + F).passed
    assert BY_ID["structured_json_generation"].evaluate("Here you go:\n" + body).passed


@pytest.mark.parametrize(
    "body,needle",
    [
        ('{"name": "a", "version": "1.0.0", "language": "python", "license": "MIT", "dependencies": [], "scripts": {"test": "x"}}', "at least one"),
        ('{"name": "a", "version": "one", "language": "python", "license": "MIT", "dependencies": [{"name":"x","version":"1"}], "scripts": {"test": "x"}}', "version"),
        ('{"name": "a", "version": "1.0.0", "language": "python", "license": "MIT", "dependencies": [{"name":"x","version":"1"}]}', "scripts"),
        ('{"name": "a", "version": "1.0.0", "language": "python", "license": "MIT", "dependencies": [{"name":"x","version":"1"}], "scripts": {"test": "x"}, "extra": 1}', "unexpected"),
        ('[1, 2]', "object"),
    ],
)
def test_json_schema_violations(body, needle):
    res = BY_ID["structured_json_generation"].evaluate(body)
    assert not res.passed
    assert any(needle in d for d in res.details), res.details
