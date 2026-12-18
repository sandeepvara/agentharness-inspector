"""Anthropic Messages API adapter."""

from __future__ import annotations

from typing import Any

from agentharness.providers.base import (
    Completion,
    Provider,
    ProviderError,
    estimate_tokens,
    http_post_json,
    require_key,
)


class AnthropicProvider(Provider):
    name = "anthropic"
    requires_key = True
    key_env = "ANTHROPIC_API_KEY"
    url = "https://api.anthropic.com/v1/messages"
    api_version = "2023-06-01"

    def __init__(self, model: str, max_tokens: int = 2048):
        super().__init__(model)
        self.max_tokens = max_tokens

    def build_request(self, prompt: str, api_key: str = "<key>") -> tuple[str, dict[str, Any], dict[str, str]]:
        payload = {
            "model": self.model,
            "max_tokens": self.max_tokens,
            "temperature": 0,
            "messages": [{"role": "user", "content": prompt}],
        }
        headers = {"x-api-key": api_key, "anthropic-version": self.api_version}
        return self.url, payload, headers

    def complete(self, prompt: str, task_id: str | None = None) -> Completion:
        key = require_key(self.key_env, self.name)
        url, payload, headers = self.build_request(prompt, key)
        data, latency = http_post_json(url, payload, headers)
        try:
            blocks = data["content"]
            text = "".join(b.get("text", "") for b in blocks if b.get("type") == "text")
        except (KeyError, TypeError) as exc:
            raise ProviderError("Unexpected anthropic response shape") from exc
        usage = data.get("usage") or {}
        estimated = "input_tokens" not in usage
        return Completion(
            text=text,
            input_tokens=int(usage.get("input_tokens", estimate_tokens(prompt))),
            output_tokens=int(usage.get("output_tokens", estimate_tokens(text))),
            latency_ms=latency,
            model=self.model,
            provider=self.name,
            tokens_estimated=estimated,
        )
