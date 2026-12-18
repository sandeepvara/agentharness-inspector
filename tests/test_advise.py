import json

import pytest

from agentharness.advisor import CLEAN_MESSAGE, build_advice, render
from agentharness.cli import main
from agentharness.trace import load_trace, parse_trace
from conftest import llm, make_trace, tool

FOUR = ("observed_problem", "evidence", "suggested_change", "expected_benefit")


def run(capsys, *argv):
    code = main(list(argv))
    out = capsys.readouterr()
    return code, out.out, out.err


def test_bloat_recommendations_have_evidence(examples_dir):
    a = build_advice(load_trace(examples_dir / "sample_context_bloat.json"))
    ids = [r["id"] for r in a["recommendations"]]
    assert ids.count("large_tool_output") == 2
    for want in ("context_replay", "repeated_file_edits", "retry_loop", "low_cache_hit_rate"):
        assert want in ids
    for r in a["recommendations"]:
        for k in FOUR:
            assert r[k]
    text = json.dumps(a)
    assert "+19,300" in text and "173,700" in text and "src/server/worker.py" in text
    assert "steps 13, 19, 25" in text and "steps 11, 15, 23" in text


def test_coding_run_duplicates(examples_dir):
    a = build_advice(load_trace(examples_dir / "sample_coding_run.json"))
    dup = [r for r in a["recommendations"] if r["id"] == "duplicate_tool_calls"]
    assert dup and any("Step 9" in e and "step 7" in e for e in dup[0]["evidence"])


def test_failing_tools_retry_loop(examples_dir):
    a = build_advice(load_trace(examples_dir / "sample_failing_tools.json"))
    loops = [r for r in a["recommendations"] if r["id"] == "retry_loop"]
    assert loops and loops[0]["data"]["tool_name"] == "read_file"
    assert "steps 1, 3" in loops[0]["evidence"][0]


def test_clean_trace_has_no_recommendations(capsys, examples_dir):
    a = build_advice(load_trace(examples_dir / "sample_efficient_run.json"))
    assert a["clean"] and a["recommendations"] == []
    for target in ("agents-md", "claude-md", "cursorrules"):
        code, out, _ = run(capsys, "advise", str(examples_dir / "sample_efficient_run.json"), "--target", target)
        assert code == 0 and CLEAN_MESSAGE in out
        assert "Observed problem" not in out and "Evidence" not in out


def test_empty_trace_clean():
    a = build_advice(parse_trace(make_trace([])))
    assert a["clean"]


@pytest.mark.parametrize("target,marker", [("agents-md", "AGENTS.md"), ("claude-md", "CLAUDE.md"), ("cursorrules", ".cursorrules")])
def test_targets_render_four_parts(capsys, examples_dir, target, marker):
    code, out, _ = run(capsys, "advise", str(examples_dir / "sample_context_bloat.json"), "--target", target)
    assert code == 0
    assert marker in out.splitlines()[0]
    n = out.count("Observed problem:")
    assert n == 6
    assert out.lower().count("evidence:") == n
    assert out.count("Expected benefit:") == n
    if target != "cursorrules":
        assert out.count("Supporting evidence:") == n
        assert out.count("Suggested behavioral change:") == n
    else:
        # the rule bullet itself is the suggested change
        assert sum(1 for line in out.splitlines() if line.startswith("- ")) == n


def test_default_target_is_agents_md(capsys, examples_dir):
    _, out, _ = run(capsys, "advise", str(examples_dir / "sample_context_bloat.json"))
    assert "AGENTS.md" in out.splitlines()[0]


def test_json_output(capsys, examples_dir):
    for flag in (["--json"], ["--target", "json"]):
        code, out, _ = run(capsys, "advise", str(examples_dir / "sample_context_bloat.json"), *flag)
        d = json.loads(out)
        assert code == 0 and d["recommendation_count"] == 6 and d["target"] == "json"
        for r in d["recommendations"]:
            assert all(r[k] for k in FOUR)


def test_output_writes_new_file(capsys, tmp_path, examples_dir):
    o = tmp_path / "suggested.md"
    code, out, err = run(capsys, "advise", str(examples_dir / "sample_context_bloat.json"), "-o", str(o))
    assert code == 0 and out == "" and "Wrote" in err
    assert "Observed problem" in o.read_text()


@pytest.mark.parametrize("name", ["AGENTS.md", "CLAUDE.md", ".cursorrules"])
def test_never_overwrites_existing_files(capsys, tmp_path, examples_dir, name):
    f = tmp_path / name
    f.write_text("original content\n")
    code, _, err = run(capsys, "advise", str(examples_dir / "sample_context_bloat.json"), "-o", str(f))
    assert code == 2
    assert "refusing to overwrite" in err
    assert f.read_text() == "original content\n"


def test_output_missing_directory(capsys, tmp_path, examples_dir):
    code, _, err = run(capsys, "advise", str(examples_dir / "sample_context_bloat.json"), "-o", str(tmp_path / "no" / "x.md"))
    assert code == 2 and "does not exist" in err


def test_advise_errors(capsys, tmp_path):
    assert run(capsys, "advise", str(tmp_path / "missing.json"))[0] == 2
    with pytest.raises(SystemExit) as e:
        main(["advise", "x.json", "--target", "readme"])
    assert e.value.code == 2


def test_every_recommendation_cites_trace_facts(examples_dir):
    import re

    for f in examples_dir.glob("*.json"):
        a = build_advice(load_trace(f))
        for r in a["recommendations"]:
            ev = " ".join(r["evidence"])
            assert re.search(r"\d", ev), "evidence must contain measured numbers"
            assert "step" in ev.lower() or "LLM calls" in ev


def test_constructed_duplicate_and_thrash():
    steps = [llm(1000), tool("read_file", {"path": "a.py"}), llm(1200),
             tool("read_file", {"path": "a.py"}), llm(1300),
             tool("edit_file", {"path": "a.py"}), llm(1400),
             tool("edit_file", {"path": "a.py"}), llm(1500),
             tool("edit_file", {"path": "a.py"}), llm(1600)]
    a = build_advice(parse_trace(make_trace(steps)))
    ids = {r["id"] for r in a["recommendations"]}
    assert "duplicate_tool_calls" in ids and "repeated_file_edits" in ids
    for target in ("agents-md", "claude-md", "cursorrules", ):
        assert "a.py" in render(a, target)


def test_retry_after_success_is_not_streak():
    steps = [llm(1000), tool("shell", {"c": 1}, "error"), llm(1100), tool("shell", {"c": 2}), llm(1200),
             tool("shell", {"c": 3}, "error"), llm(1300)]
    a = build_advice(parse_trace(make_trace(steps)))
    assert not [r for r in a["recommendations"] if r["id"] == "retry_loop"]
