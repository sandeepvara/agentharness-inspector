import pytest

from agentharness.providers import anthropic as anth
from agentharness.providers import base, ollama as oll
from agentharness.providers.anthropic import AnthropicProvider
from agentharness.providers.base import MissingAPIKeyError, ProviderError, get_provider, parse_model_spec
from agentharness.providers.demo import DemoProvider
from agentharness.providers.ollama import OllamaProvider
from agentharness.providers.openai_compat import OpenAICompatProvider


def test_parse_model_spec():
    assert parse_model_spec("grok:grok-4") == ("grok", "grok-4")
    assert parse_model_spec("xai:grok-4") == ("grok", "grok-4")
    assert parse_model_spec("claude:claude-sonnet-4-5") == ("anthropic", "claude-sonnet-4-5")
    assert parse_model_spec("ollama:llama3:latest") == ("ollama", "llama3:latest")
    for bad in ["gpt4", "acme:model", "grok:"]:
        with pytest.raises(ProviderError):
            parse_model_spec(bad)


def test_get_provider_types(monkeypatch):
    monkeypatch.delenv("OLLAMA_HOST", raising=False)
    assert isinstance(get_provider("grok:grok-4"), OpenAICompatProvider)
    assert isinstance(get_provider("anthropic:claude-sonnet-4-5"), AnthropicProvider)
    assert isinstance(get_provider("ollama:llama3"), OllamaProvider)
    assert isinstance(get_provider("demo:grok"), DemoProvider)
    assert isinstance(get_provider("openai:gpt-4o", demo=True), DemoProvider)


def test_grok_request_format():
    url, payload, headers = OpenAICompatProvider("grok-4", "grok").build_request("hi", "k")
    assert url == "https://api.x.ai/v1/chat/completions"
    assert payload["model"] == "grok-4"
    assert payload["messages"] == [{"role": "user", "content": "hi"}]
    assert headers["Authorization"] == "Bearer k"


def test_openai_request_format():
    url, payload, headers = OpenAICompatProvider("gpt-4o-mini", "openai").build_request("hi", "k")
    assert url == "https://api.openai.com/v1/chat/completions"
    assert headers["Authorization"] == "Bearer k"


def test_anthropic_request_format():
    url, payload, headers = AnthropicProvider("claude-sonnet-4-5").build_request("hi", "k")
    assert url == "https://api.anthropic.com/v1/messages"
    assert payload["max_tokens"] > 0
    assert payload["messages"][0]["content"] == "hi"
    assert headers["x-api-key"] == "k"
    assert headers["anthropic-version"] == "2023-06-01"


def test_ollama_request_format(monkeypatch):
    monkeypatch.setenv("OLLAMA_HOST", "myhost:1234")
    url, payload, headers = OllamaProvider("llama3").build_request("hi")
    assert url == "http://myhost:1234/api/chat"
    assert payload["stream"] is False
    assert payload["model"] == "llama3"


@pytest.mark.parametrize(
    "spec,env",
    [("grok:grok-4", "XAI_API_KEY"), ("openai:gpt-4o-mini", "OPENAI_API_KEY"), ("anthropic:claude-sonnet-4-5", "ANTHROPIC_API_KEY")],
)
def test_missing_key_errors(monkeypatch, spec, env):
    monkeypatch.delenv(env, raising=False)
    with pytest.raises(MissingAPIKeyError, match=env):
        get_provider(spec).complete("hi")


def fake_http(response):
    calls = []

    def _fake(url, payload, headers, timeout=120.0):
        calls.append((url, payload, headers))
        return response, 123.4

    _fake.calls = calls
    return _fake


def test_openai_complete_parses_usage(monkeypatch):
    monkeypatch.setenv("OPENAI_API_KEY", "secret")
    fake = fake_http({"choices": [{"message": {"content": "hello"}}], "usage": {"prompt_tokens": 7, "completion_tokens": 3}})
    monkeypatch.setattr("agentharness.providers.openai_compat.http_post_json", fake)
    c = get_provider("openai:gpt-4o-mini").complete("hi")
    assert (c.text, c.input_tokens, c.output_tokens, c.latency_ms) == ("hello", 7, 3, 123.4)
    assert fake.calls[0][2]["Authorization"] == "Bearer secret"
    assert not c.tokens_estimated


def test_anthropic_complete_parses_usage(monkeypatch):
    monkeypatch.setenv("ANTHROPIC_API_KEY", "secret")
    fake = fake_http({"content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}],
                      "usage": {"input_tokens": 11, "output_tokens": 4}})
    monkeypatch.setattr(anth, "http_post_json", fake)
    c = get_provider("anthropic:claude-sonnet-4-5").complete("hi")
    assert (c.text, c.input_tokens, c.output_tokens) == ("ab", 11, 4)


def test_ollama_complete_parses_usage(monkeypatch):
    fake = fake_http({"message": {"content": "ok"}, "prompt_eval_count": 9, "eval_count": 2})
    monkeypatch.setattr(oll, "http_post_json", fake)
    c = get_provider("ollama:llama3").complete("hi")
    assert (c.text, c.input_tokens, c.output_tokens) == ("ok", 9, 2)


def test_missing_usage_is_estimated(monkeypatch):
    monkeypatch.setenv("XAI_API_KEY", "secret")
    fake = fake_http({"choices": [{"message": {"content": "hello world"}}]})
    monkeypatch.setattr("agentharness.providers.openai_compat.http_post_json", fake)
    c = get_provider("grok:grok-4").complete("hi there")
    assert c.tokens_estimated and c.input_tokens > 0


def test_unexpected_shape(monkeypatch):
    monkeypatch.setenv("XAI_API_KEY", "secret")
    monkeypatch.setattr("agentharness.providers.openai_compat.http_post_json", fake_http({"oops": 1}))
    with pytest.raises(ProviderError, match="shape"):
        get_provider("grok:grok-4").complete("hi")


def test_demo_is_deterministic_and_labeled():
    a = DemoProvider("grok").complete("p", "bug_identification")
    b = DemoProvider("grok").complete("p", "bug_identification")
    assert a == b
    assert a.simulated and a.provider == "demo"
    assert DemoProvider("ollama").complete("p", "bug_identification").text != a.text
