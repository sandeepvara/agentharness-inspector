import json

import pytest

from agentharness.cli import main


def test_inspect_text(examples_dir, capsys):
    assert main(["inspect", str(examples_dir / "sample_coding_run.json")]) == 0
    out = capsys.readouterr().out
    assert "SYNTHETIC" in out
    assert "exact_duplicate: 2" in out
    assert "Recommendations" in out


def test_inspect_json(examples_dir, capsys):
    assert main(["inspect", str(examples_dir / "sample_failing_tools.json"), "--format", "json"]) == 0
    data = json.loads(capsys.readouterr().out)
    assert data["tool_failures"]["count"] == 3
    assert data["synthetic"] is True


def test_inspect_markdown_to_file(examples_dir, tmp_path, capsys):
    out = tmp_path / "r.md"
    assert main(["inspect", str(examples_dir / "sample_efficient_run.json"), "--format", "markdown", "-o", str(out)]) == 0
    assert out.read_text().startswith("# AgentHarness Inspector")


def test_inspect_bad_file(capsys):
    assert main(["inspect", "missing.json"]) == 2
    assert "not found" in capsys.readouterr().err


def test_inspect_custom_pricing(examples_dir, tmp_path, capsys):
    p = tmp_path / "p.json"
    p.write_text('{"grok-code-fast-1": {"input": 0, "output": 0}}')
    assert main(["inspect", str(examples_dir / "sample_coding_run.json"), "--pricing", str(p), "--format", "json"]) == 0
    assert json.loads(capsys.readouterr().out)["cost"]["estimated_usd"] == 0


def test_benchmark_demo(capsys):
    assert main(["benchmark", "--model", "demo:grok", "--demo"]) == 0
    out = capsys.readouterr().out
    assert "DEMO MODE" in out and "simulated" in out
    assert "5/5" in out


def test_benchmark_demo_json_output(tmp_path):
    out = tmp_path / "report.json"
    assert main(["benchmark", "--model", "grok:grok-4", "--demo", "--format", "json", "--output", str(out)]) == 0
    data = json.loads(out.read_text())
    assert data["demo"] is True
    assert data["runs"][0]["summary"]["tasks"] == 5


def test_benchmark_task_subset(capsys):
    assert main(["benchmark", "--model", "demo:grok", "--tasks", "sql_query_generation"]) == 0
    assert "1/1" in capsys.readouterr().out


def test_benchmark_unknown_task(capsys):
    assert main(["benchmark", "--model", "demo:grok", "--tasks", "nope"]) == 2


def test_compare_demo_table(capsys):
    assert main(["compare", "--models", "demo:grok,demo:openai,demo:claude,demo:ollama", "--demo"]) == 0
    out = capsys.readouterr().out
    for m in ["demo:grok", "demo:openai", "demo:claude", "demo:ollama"]:
        assert m in out
    assert "DEMO MODE" in out


def test_compare_markdown_and_json(capsys):
    assert main(["compare", "--models", "demo:grok,demo:ollama", "--demo", "--format", "markdown"]) == 0
    assert "| Model |" in capsys.readouterr().out
    assert main(["compare", "--models", "demo:grok,demo:ollama", "--demo", "--format", "json"]) == 0
    data = json.loads(capsys.readouterr().out)
    assert len(data["runs"]) == 2
    assert data["runs"][1]["summary"]["passed"] == 3


@pytest.mark.parametrize("env", ["XAI_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY"])
def test_live_provider_missing_key(monkeypatch, capsys, env):
    monkeypatch.delenv(env, raising=False)
    provider = {"XAI_API_KEY": "grok:grok-4", "OPENAI_API_KEY": "openai:gpt-4o-mini", "ANTHROPIC_API_KEY": "anthropic:claude-sonnet-4-5"}[env]
    assert main(["compare", "--models", f"demo:grok,{provider}"]) == 2
    err = capsys.readouterr().err
    assert env in err and "--demo" in err


def test_bad_model_spec(capsys):
    assert main(["benchmark", "--model", "gpt4"]) == 2
    assert "provider:model" in capsys.readouterr().err


def test_provider_error_reported(monkeypatch, capsys):
    from agentharness.providers.base import ProviderError
    from agentharness.providers.ollama import OllamaProvider

    def boom(self, prompt, task_id=None):
        raise ProviderError("Could not reach http://localhost:11434/api/chat: refused")

    monkeypatch.setattr(OllamaProvider, "complete", boom)
    assert main(["benchmark", "--model", "ollama:llama3"]) == 1
    assert "Could not reach" in capsys.readouterr().err


def test_tasks_command(capsys):
    assert main(["tasks"]) == 0
    assert "bug_identification" in capsys.readouterr().out


def test_version(capsys):
    with pytest.raises(SystemExit) as e:
        main(["--version"])
    assert e.value.code == 0
