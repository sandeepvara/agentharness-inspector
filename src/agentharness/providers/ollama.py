"""Local Ollama adapter (no API key needed)."""

from __future__ import annotations

import os
from typing import Any

from agentharness.providers.base import (
    Completion,
    Provider,
    ProviderError,
    estimate_tokens,
    http_post_json,
)


class OllamaProvider(Provider):
    name = "ollama"
    requires_key = False

    def __init__(self, model: str, host: str | None = None):
        super().__init__(model)
        host = host or os.environ.get("OLLAMA_HOST") or "http://localhost:11434"
        if not host.startswith(("http://", "https://")):
            host = "http://" + host
        self.host = host.rstrip("/")
        self.url = self.host + "/api/chat"

    def build_request(self, prompt: str) -> tuple[str, dict[str, Any], dict[str, str]]:
        payload = {
            "model": self.model,
            "messages": [{"role": "user", "content": prompt}],
            "stream": False,
            "options": {"temperature": 0},
        }
        return self.url, payload, {}

    def complete(self, prompt: str, task_id: str | None = None) -> Completion:
        url, payload, headers = self.build_request(prompt)
        data, latency = http_post_json(url, payload, headers)
        try:
            text = data["message"].get("content") or ""
        except (KeyError, AttributeError) as exc:
            raise ProviderError("Unexpected ollama response shape") from exc
        estimated = "prompt_eval_count" not in data
        return Completion(
            text=text,
            input_tokens=int(data.get("prompt_eval_count", estimate_tokens(prompt))),
            output_tokens=int(data.get("eval_count", estimate_tokens(text))),
            latency_ms=latency,
            model=self.model,
            provider=self.name,
            tokens_estimated=estimated,
        )
