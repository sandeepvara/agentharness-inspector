"""Grok (xAI) and OpenAI adapters. Both use the OpenAI-style chat completions API."""

from __future__ import annotations

import os
from typing import Any

from agentharness.providers.base import (
    Completion,
    Provider,
    ProviderError,
    estimate_tokens,
    http_post_json,
    require_key,
)

ENDPOINTS = {
    "grok": ("https://api.x.ai/v1/chat/completions", "XAI_API_KEY"),
    "openai": ("https://api.openai.com/v1/chat/completions", "OPENAI_API_KEY"),
}


class OpenAICompatProvider(Provider):
    requires_key = True

    def __init__(self, model: str, provider: str = "openai", base_url: str | None = None):
        super().__init__(model)
        if provider not in ENDPOINTS:
            raise ProviderError(f"Unsupported OpenAI-compatible provider '{provider}'")
        self.name = provider
        default_url, self.key_env = ENDPOINTS[provider]
        self.url = base_url or default_url

    def build_request(self, prompt: str, api_key: str = "<key>") -> tuple[str, dict[str, Any], dict[str, str]]:
        payload = {
            "model": self.model,
            "messages": [{"role": "user", "content": prompt}],
            "temperature": 0,
        }
        headers = {"Authorization": f"Bearer {api_key}"}
        return self.url, payload, headers

    def complete(self, prompt: str, task_id: str | None = None) -> Completion:
        key = require_key(self.key_env or "", self.name)
        url, payload, headers = self.build_request(prompt, key)
        data, latency = http_post_json(url, payload, headers)
        try:
            text = data["choices"][0]["message"].get("content") or ""
        except (KeyError, IndexError, TypeError) as exc:
            raise ProviderError(f"Unexpected {self.name} response shape") from exc
        usage = data.get("usage") or {}
        estimated = "prompt_tokens" not in usage
        return Completion(
            text=text,
            input_tokens=int(usage.get("prompt_tokens", estimate_tokens(prompt))),
            output_tokens=int(usage.get("completion_tokens", estimate_tokens(text))),
            latency_ms=latency,
            model=self.model,
            provider=self.name,
            tokens_estimated=estimated,
        )


def env_base_override() -> str | None:  # pragma: no cover
    return os.environ.get("OPENAI_BASE_URL")
