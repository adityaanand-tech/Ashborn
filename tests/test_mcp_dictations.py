import asyncio
import json

from ashborn.mcp import build


def _call_dictations(monkeypatch, tmp_path, **kwargs):
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path))
    m = build()
    tool = m._tool_manager._tools["ashborn_dictations"]
    return asyncio.run(tool.fn(**kwargs))


def test_ashborn_dictations_returns_empty_when_missing(monkeypatch, tmp_path):
    assert _call_dictations(monkeypatch, tmp_path, limit=10, query="") == []


def test_ashborn_dictations_reads_newest_first_and_filters(monkeypatch, tmp_path):
    data_dir = tmp_path / "Ashborn"
    data_dir.mkdir(parents=True)
    lines = [
        json.dumps({"ts": 100, "app": "code", "text": "fix async await"}),
        "not json",
        json.dumps({"ts": 200, "app": "brave", "text": "search Zee News"}),
        json.dumps({"ts": 300, "app": "notepad", "text": "hello world"}),
    ]
    (data_dir / "dictations.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")

    all_rows = _call_dictations(monkeypatch, tmp_path, limit=10, query="")
    assert [r["text"] for r in all_rows] == ["hello world", "search Zee News", "fix async await"]

    filtered = _call_dictations(monkeypatch, tmp_path, limit=10, query="zee")
    assert [r["app"] for r in filtered] == ["brave"]

    by_app = _call_dictations(monkeypatch, tmp_path, limit=1, query="code")
    assert len(by_app) == 1 and by_app[0]["text"] == "fix async await"


def test_cli_dictations_list_and_search(monkeypatch, tmp_path, capsys):
    from ashborn.cli import main

    data_dir = tmp_path / "Ashborn"
    data_dir.mkdir(parents=True)
    (data_dir / "dictations.jsonl").write_text(
        json.dumps({"ts": 100, "app": "code", "text": "fix async await"}) + "\n"
        + json.dumps({"ts": 200, "app": "brave", "text": "search Zee News"}) + "\n",
        encoding="utf-8",
    )
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path))

    assert main(["dictations", "list"]) == 0
    out = capsys.readouterr().out
    assert "[brave] search Zee News" in out
    assert "[code] fix async await" in out

    assert main(["dictations", "search", "zee"]) == 0
    out = capsys.readouterr().out.strip()
    assert out == "[brave] search Zee News"


def test_ashborn_notes_tool_registered():
    m = build()
    assert "ashborn_notes" in m._tool_manager._tools

