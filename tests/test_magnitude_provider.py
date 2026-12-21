"""Unit tests for Magnitude local OpenAI-compatible provider integration."""

import asyncio
import json

import httpx

from ashborn.config import Config, load_config
from ashborn.providers import get_provider
from ashborn.safety import egress


def test_magnitude_defaults_and_stays_local(monkeypatch):
    from ashborn.cli import _key_vendor

    monkeypatch.delenv("ASHBORN_MAGNITUDE_BASE_URL", raising=False)
    monkeypatch.delenv("MAGNITUDE_API_KEY", raising=False)
    assert _key_vendor("magnitude:auto") is None
    assert _key_vendor("magnitude:my-local-model") is None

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


def test_openai_compatible_falls_back_to_text_only_when_images_rejected(monkeypatch):
    from ashborn.providers import openai_compatible as oc
    from ashborn.providers.base import Frame, Message, ProviderError

    calls = []

    async def _fake_sse(url, headers, payload, timing, base_url="", model_spec=""):
        calls.append(payload)
        if isinstance(payload["messages"][-1]["content"], list):
            raise ProviderError("HTTP 400 from 127.0.0.1: image_url content not supported by model")
        yield {"choices": [{"delta": {"content": 'say "ok"'}, "finish_reason": "stop"}]}

    monkeypatch.setattr(oc, "sse_json", _fake_sse)
    cfg = Config(provider="magnitude:text-only")
    p = get_provider("magnitude:text-only", cfg)

    async def _run():
        chunks = []
        async for ch in p.stream(
            [Message("user", "hello")],
            images=[Frame(jpeg=b"abc", width=10, height=10, t=0.0, seq=1)],
        ):
            chunks.append(ch)
        return "".join(chunks)

    assert asyncio.run(_run()) == 'say "ok"'
    assert p._text_only is True
    assert len(calls) == 2
    assert isinstance(calls[0]["messages"][-1]["content"], list)
    assert isinstance(calls[1]["messages"][-1]["content"], str)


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
