"""Shared provider types and a small stdlib HTTP helper."""

from __future__ import annotations

import json
import os
import time
import urllib.error
import urllib.request
from dataclasses import dataclass
from typing import Any


class ProviderError(RuntimeError):
    """A provider call failed (network, HTTP error, bad response)."""


class MissingAPIKeyError(ProviderError):
    """The provider needs an API key that is not set."""


@dataclass
class Completion:
    text: str
    input_tokens: int
    output_tokens: int
    latency_ms: float
    model: str
    provider: str
    simulated: bool = False
    tokens_estimated: bool = False


class Provider:
    name = "base"
    requires_key = False
    key_env: str | None = None

    def __init__(self, model: str):
        self.model = model

    @property
    def label(self) -> str:
        return f"{self.name}:{self.model}"

    def complete(self, prompt: str, task_id: str | None = None) -> Completion:  # pragma: no cover
        raise NotImplementedError


def estimate_tokens(text: str) -> int:
    """Rough token estimate (~4 characters per token) used only when a provider
    does not report usage."""
    return max(1, round(len(text) / 4)) if text else 0


def http_post_json(
    url: str, payload: dict[str, Any], headers: dict[str, str], timeout: float = 120.0
) -> tuple[dict[str, Any], float]:
    """POST JSON and return (decoded response, latency_ms)."""
    body = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(url, data=body, method="POST")
    req.add_header("Content-Type", "application/json")
    for k, v in headers.items():
        req.add_header(k, v)
    start = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8")
    except urllib.error.HTTPError as exc:
        detail = ""
        try:
            detail = exc.read().decode("utf-8", "replace")[:500]
        except Exception:  # noqa: BLE001
            pass
        raise ProviderError(f"HTTP {exc.code} from {url}: {detail or exc.reason}") from exc
    except urllib.error.URLError as exc:
        raise ProviderError(f"Could not reach {url}: {exc.reason}") from exc
    except TimeoutError as exc:
        raise ProviderError(f"Timed out calling {url}") from exc
    latency_ms = (time.perf_counter() - start) * 1000
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise ProviderError(f"Non-JSON response from {url}") from exc
    return data, latency_ms


def require_key(env_name: str, provider: str) -> str:
    key = os.environ.get(env_name, "").strip()
    if not key:
        raise MissingAPIKeyError(
            f"{provider} needs an API key, but {env_name} is not set. "
            f"Set it (export {env_name}=...) or run offline with --demo, "
            f"e.g. --model demo:{provider}."
        )
    return key


KNOWN_PROVIDERS = ("grok", "openai", "anthropic", "ollama", "demo")


def parse_model_spec(spec: str) -> tuple[str, str]:
    """Split 'provider:model' into (provider, model)."""
    spec = spec.strip()
    if ":" not in spec:
        raise ProviderError(
            f"Model '{spec}' must be written as provider:model, e.g. grok:grok-4, "
            f"openai:gpt-4o-mini, anthropic:claude-sonnet-4-5, ollama:llama3, demo:grok."
        )
    provider, model = spec.split(":", 1)
    provider = provider.strip().lower()
    model = model.strip()
    if provider == "xai":
        provider = "grok"
    if provider == "claude":
        provider = "anthropic"
    if provider not in KNOWN_PROVIDERS:
        raise ProviderError(
            f"Unknown provider '{provider}'. Supported: {', '.join(KNOWN_PROVIDERS)}."
        )
    if not model:
        raise ProviderError(f"Missing model name in '{spec}'.")
    return provider, model


def get_provider(spec: str, demo: bool = False) -> Provider:
    from agentharness.providers.anthropic import AnthropicProvider
    from agentharness.providers.demo import DemoProvider
    from agentharness.providers.ollama import OllamaProvider
    from agentharness.providers.openai_compat import OpenAICompatProvider

    provider, model = parse_model_spec(spec)
    if demo or provider == "demo":
        return DemoProvider(model, label_provider=provider)
    if provider in ("grok", "openai"):
        return OpenAICompatProvider(model, provider)
    if provider == "anthropic":
        return AnthropicProvider(model)
    if provider == "ollama":
        return OllamaProvider(model)
    raise ProviderError(f"Unknown provider '{provider}'")  # pragma: no cover
