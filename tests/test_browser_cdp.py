"""Unit tests for the zero-dependency loopback Chrome/Brave/Edge CDP bridge."""

import asyncio

from ashborn.browser_cdp import CdpBridge, _DOM_QUERY_JS, configured_ports, is_allowed_page_url, is_loopback_ws, scale_dom_elements
from ashborn.live.resolve import Resolver
from ashborn.types import Frame


def test_cdp_port_config_and_loopback_guard(monkeypatch):
    monkeypatch.delenv("ASHBORN_CDP", raising=False)
    monkeypatch.delenv("ASHBORN_CDP_PORT", raising=False)
    # Strictly opt-in by default.
    assert configured_ports() == ()

    monkeypatch.setenv("ASHBORN_CDP", "1")
    assert configured_ports() == (9222, 9223)

    monkeypatch.setenv("ASHBORN_CDP", "0")
    assert configured_ports() == ()

    monkeypatch.delenv("ASHBORN_CDP", raising=False)
    monkeypatch.setenv("ASHBORN_CDP_PORT", "9333")
    assert configured_ports() == (9333,)

    assert is_loopback_ws("ws://127.0.0.1:9222/devtools/page/abc")
    assert is_loopback_ws("ws://localhost:9222/devtools/page/abc")
    assert not is_loopback_ws("ws://example.com:9222/devtools/page/abc")
    assert not is_loopback_ws("wss://127.0.0.1:9222/devtools/page/abc")

    assert is_allowed_page_url("https://www.youtube.com")
    assert is_allowed_page_url("http://127.0.0.1:3000/")
    for blocked in ("chrome://settings", "edge://flags", "brave://wallet", "file:///C:/a.txt", "about:blank"):
        assert not is_allowed_page_url(blocked)

    assert "el.value" not in _DOM_QUERY_JS
    assert "one-time-code" in _DOM_QUERY_JS


def test_scale_dom_elements_maps_normalized_coords_to_frame():
    raw = [{"role": "AXSearchField", "title": "Search", "placeholder": "Search YouTube", "id": "search", "x": 0.25, "y": 0.1, "w": 0.5, "h": 0.05}]
    scaled = scale_dom_elements(raw, 1280, 720)
    assert len(scaled) == 1
    el = scaled[0]
    assert el["role"] == "AXSearchField"
    assert (el["x"], el["y"], el["w"], el["h"]) == (320, 72, 640, 36)
    assert el["source"] == "cdp"


def test_resolver_uses_cdp_before_vision_grounder():
    class _FakeCdp:
        def __init__(self):
            self.calls = 0

        async def dom_elements(self, w, h):
            self.calls += 1
            return [{"role": "AXSearchField", "title": "Search", "placeholder": "", "id": "q", "x": 100, "y": 50, "w": 200, "h": 40}]

    class _NeverGrounder:
        spec = "gemini:gemini-3.5-flash-lite"
        name = spec

        async def locate(self, target, frame):
            raise AssertionError("grounder should not be called when CDP matches")

    cdp = _FakeCdp()
    frame = Frame(jpeg=b"x", width=1280, height=720, t=0.0, seq=1)
    r = Resolver(ax_query=None, grounder=_NeverGrounder(), frame=lambda: frame, cdp=cdp)
    found = asyncio.run(r.find("search field"))
    assert found is not None
    assert found.via == "cdp"
    assert (found.x, found.y) == (200, 70)
    assert r.stats["cdp"] == 1
    assert cdp.calls == 1


def test_cdp_bridge_disabled_has_no_overhead():
    bridge = CdpBridge(ports=())
    assert not bridge.available()
    assert asyncio.run(bridge.active_tab()) is None
    assert asyncio.run(bridge.dom_elements(1280, 720)) == []
