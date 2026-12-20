"""Zero-dependency loopback Chrome DevTools Protocol (CDP) bridge for Chrome, Brave, and Edge.

Opt-in only (`ASHBORN_CDP=1` or explicit `ASHBORN_CDP_PORT=<port>`). Uses
already-installed `httpx` and `websockets` to inspect visible interactive DOM
elements when a Chromium browser is running with `--remote-debugging-port` on
localhost.

Security guarantees:
- Strictly opt-in (disabled by default; never probes ports unasked).
- Strictly loopback-only (`127.0.0.1` / `localhost` / `::1`, no redirects).
- Never enabled in Private mode (enforced in `server/session.py`).
- Never reads `input.value`, `type=password`, or `autocomplete` secrets (`cc-*`, `one-time-code`, `password`).
- Skips internal/sensitive schemes (`chrome://`, `edge://`, `brave://`, `file://`, `about:`, extensions).
"""

from __future__ import annotations

import asyncio
import json
import os
import time
from dataclasses import dataclass
from typing import Any
from urllib.parse import urlparse

import httpx
import websockets

DEFAULT_PORTS = (9222, 9223)
NEGATIVE_CACHE_S = 15.0
PROBE_TIMEOUT_S = 0.08
WS_TIMEOUT_S = 1.5
_ALLOWED_PAGE_SCHEMES = ("http://", "https://")

_DOM_QUERY_JS = r"""
(() => {
  const vw = window.innerWidth || document.documentElement.clientWidth || 1;
  const vh = window.innerHeight || document.documentElement.clientHeight || 1;
  const sel = 'a[href],button,input,textarea,select,[role="button"],[role="link"],[role="textbox"],[role="searchbox"],[role="tab"],[role="menuitem"],[role="checkbox"],[role="radio"],[contenteditable="true"]';
  const out = [];
  const els = document.querySelectorAll(sel);
  for (let i = 0; i < els.length && out.length < 180; i++) {
    const el = els[i];
    const r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) continue;
    if (r.bottom < 0 || r.right < 0 || r.top > vh || r.left > vw) continue;
    const style = window.getComputedStyle(el);
    if (style.visibility === 'hidden' || style.display === 'none' || parseFloat(style.opacity || '1') === 0) continue;
    const tag = (el.tagName || '').toLowerCase();
    const type = (el.getAttribute('type') || '').toLowerCase();
    const ac = (el.getAttribute('autocomplete') || '').toLowerCase();
    if (type === 'password' || type === 'hidden') continue;
    if (ac.includes('password') || ac.includes('one-time-code') || ac.includes('cc-')) continue;
    const aria = (el.getAttribute('role') || '').toLowerCase();
    let role = 'button';
    if (aria === 'searchbox' || type === 'search') role = 'AXSearchField';
    else if (tag === 'input' || tag === 'textarea' || el.isContentEditable || aria === 'textbox') role = 'field';
    else if (tag === 'select') role = 'combobox';
    else if (tag === 'a' || aria === 'link') role = 'link';
    else if (aria === 'tab') role = 'tab';
    else if (aria === 'checkbox' || type === 'checkbox') role = 'checkbox';
    else if (aria === 'radio' || type === 'radio') role = 'radio';
    else if (aria === 'menuitem') role = 'menuitem';
    // Never read form input values: they may contain secrets, OTPs, or personal data.
    const rawText = (tag === 'input' || tag === 'textarea' || el.isContentEditable) ? '' : (el.innerText || '');
    const title = (el.getAttribute('aria-label') || rawText || el.getAttribute('title') || '').trim().replace(/\s+/g, ' ').slice(0, 100);
    const placeholder = (el.getAttribute('placeholder') || '').trim().slice(0, 80);
    const id = (el.id || el.getAttribute('name') || '').trim().slice(0, 60);
    if (!title && !placeholder && !id) continue;
    out.push({
      role,
      title,
      placeholder,
      id,
      x: Math.round((r.left / vw) * 1000) / 1000,
      y: Math.round((r.top / vh) * 1000) / 1000,
      w: Math.round((r.width / vw) * 1000) / 1000,
      h: Math.round((r.height / vh) * 1000) / 1000,
    });
  }
  return { elements: out };
})()
""".strip()


@dataclass
class CdpTab:
    tab_id: str
    url: str
    title: str
    ws_url: str


def configured_ports() -> tuple[int, ...]:
    """Return loopback CDP ports to probe. Strictly opt-in (`ASHBORN_CDP=1` or `ASHBORN_CDP_PORT`)."""
    raw_flag = os.environ.get("ASHBORN_CDP", "").strip().lower()
    if raw_flag in {"0", "false", "no", "off"}:
        return ()
    raw_port = os.environ.get("ASHBORN_CDP_PORT", "").strip()
    if raw_port:
        try:
            p = int(raw_port)
            if 1 <= p <= 65535:
                return (p,)
        except ValueError:
            return ()
        return ()
    if raw_flag in {"1", "true", "yes", "on"}:
        return DEFAULT_PORTS
    return ()


def is_allowed_page_url(url: str) -> bool:
    """Only inspect normal http/https pages; never internal browser pages, extensions, or file://."""
    low = (url or "").strip().lower()
    return low.startswith(_ALLOWED_PAGE_SCHEMES)


def is_loopback_ws(ws_url: str) -> bool:
    """Strictly allow only loopback WebSocket endpoints (`ws://127.0.0.1` / `localhost` / `::1`)."""
    try:
        parsed = urlparse(ws_url)
    except ValueError:
        return False
    return parsed.scheme == "ws" and (parsed.hostname in {"127.0.0.1", "localhost", "::1"})


def scale_dom_elements(
    raw_elements: list[dict[str, Any]],
    frame_width: int,
    frame_height: int,
) -> list[dict[str, Any]]:
    """Map normalized `[0..1]` DOM bounding boxes into screenshot pixel coordinates."""
    if frame_width <= 0 or frame_height <= 0:
        return []
    scaled: list[dict[str, Any]] = []
    for el in raw_elements:
        try:
            x = int(round(float(el["x"]) * frame_width))
            y = int(round(float(el["y"]) * frame_height))
            w = max(1, int(round(float(el["w"]) * frame_width)))
            h = max(1, int(round(float(el["h"]) * frame_height)))
        except (KeyError, TypeError, ValueError):
            continue
        scaled.append(
            {
                "role": str(el.get("role") or "button"),
                "title": str(el.get("title") or ""),
                "placeholder": str(el.get("placeholder") or ""),
                "id": str(el.get("id") or ""),
                "x": x,
                "y": y,
                "w": w,
                "h": h,
                "source": "cdp",
            }
        )
    return scaled


class CdpBridge:
    """Lightweight opt-in loopback CDP client with negative caching for fast `Resolver` integration."""

    def __init__(self, ports: tuple[int, ...] | None = None):
        self._ports = configured_ports() if ports is None else ports
        self._last_miss_t = 0.0
        self._active_port: int | None = None

    def available(self) -> bool:
        if not self._ports:
            return False
        if self._last_miss_t and (time.monotonic() - self._last_miss_t) < NEGATIVE_CACHE_S:
            return False
        return True

    async def active_tab(self) -> CdpTab | None:
        if not self.available():
            return None
        ports = (
            (self._active_port, *[p for p in self._ports if p != self._active_port])
            if self._active_port
            else self._ports
        )
        async with httpx.AsyncClient(timeout=PROBE_TIMEOUT_S, follow_redirects=False) as client:
            for port in ports:
                try:
                    resp = await client.get(f"http://127.0.0.1:{port}/json/list")
                    if resp.status_code != 200:
                        continue
                    pages = resp.json()
                    if not isinstance(pages, list):
                        continue
                    for item in pages:
                        if not isinstance(item, dict) or item.get("type") != "page":
                            continue
                        url = str(item.get("url") or "")
                        if not is_allowed_page_url(url):
                            continue
                        ws_url = str(item.get("webSocketDebuggerUrl") or "")
                        if not is_loopback_ws(ws_url):
                            continue
                        self._active_port = port
                        self._last_miss_t = 0.0
                        return CdpTab(
                            tab_id=str(item.get("id") or ""),
                            url=url,
                            title=str(item.get("title") or ""),
                            ws_url=ws_url,
                        )
                except Exception:
                    continue
        self._active_port = None
        self._last_miss_t = time.monotonic()
        return None

    async def _eval(self, ws_url: str, expression: str) -> Any:
        if not is_loopback_ws(ws_url):
            return None
        payload = {
            "id": 1,
            "method": "Runtime.evaluate",
            "params": {"expression": expression, "returnByValue": True, "awaitPromise": False},
        }
        async with asyncio.timeout(WS_TIMEOUT_S):
            async with websockets.connect(ws_url, max_size=2 * 1024 * 1024) as ws:
                await ws.send(json.dumps(payload))
                while True:
                    raw = await ws.recv()
                    msg = json.loads(raw)
                    if msg.get("id") == 1:
                        return msg.get("result", {}).get("result", {}).get("value")

    async def dom_elements(self, frame_width: int, frame_height: int) -> list[dict[str, Any]]:
        """Query interactive visible DOM elements scaled into `(frame_width, frame_height)`."""
        tab = await self.active_tab()
        if tab is None:
            return []
        try:
            data = await self._eval(tab.ws_url, _DOM_QUERY_JS)
        except Exception:
            return []
        if not isinstance(data, dict):
            return []
        raw = data.get("elements")
        if not isinstance(raw, list):
            return []
        return scale_dom_elements(raw, frame_width, frame_height)
