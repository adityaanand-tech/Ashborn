"""Unit tests for Magnitude local OpenAI-compatible provider integration."""

import asyncio
import json

import httpx

from ashborn.config import Config, load_config
from ashborn.providers import get_provider
from ashborn.safety import egress


def test_magnitude_defaults_and_stays_local(monkeypatch):
    monkeypatch.delenv("ASHBORN_MAGNITUDE_BASE_URL", raising=False)
    cfg = Config(provider="magnitude:auto")
    assert cfg.base_url("magnitude") == "http://127.0.0.1:10100/inference/v1"
    assert egress.is_local("provider", "magnitude:auto", cfg) is True
    notes = egress.keep_local(cfg)
    assert cfg.decider == "local"
    assert notes

    p = get_provider("magnitude:auto", cfg)
    assert p.vendor == "magnitude"
    assert p.base_url == "http://127.0.0.1:10100/inference/v1"
    assert p._model_resolved is False

    monkeypatch.setenv("ASHBORN_MAGNITUDE_BASE_URL", "http://127.0.0.1:10200/inference/v1")
    cfg2 = load_config()
    assert cfg2.base_url("magnitude") == "http://127.0.0.1:10200/inference/v1"


def test_magnitude_auto_resolves_first_loaded_model(monkeypatch):
    cfg = Config(provider="magnitude:auto")
    p = get_provider("magnitude:auto", cfg)

    real_client = httpx.AsyncClient

    def _fake_client(*args, **kwargs):
        def _handler(request: httpx.Request) -> httpx.Response:
            assert str(request.url) == "http://127.0.0.1:10100/inference/v1/models"
            return httpx.Response(200, content=json.dumps({"data": [{"id": "qwen3-vl-local"}]}))

        kwargs["transport"] = httpx.MockTransport(_handler)
        return real_client(*args, **kwargs)

    monkeypatch.setattr(httpx, "AsyncClient", _fake_client)
    resolved = asyncio.run(p._resolve_model())
    assert resolved == "qwen3-vl-local"
    assert p.model == "qwen3-vl-local"
    assert p.name == "magnitude:qwen3-vl-local"
    assert p._model_resolved is True
