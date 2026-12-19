"""Windows doctor probes the input format used by --voice without opening the mic."""

import sys
import threading
import time
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from ashborn import cli
from ashborn.cli import _perm_checks_windows


def microphone():
    return next(row for row in _perm_checks_windows() if row[0] == "Microphone")


@pytest.mark.parametrize("error", [None, RuntimeError("no default device"), ValueError("unsupported sample rate")])
def test_windows_doctor_checks_the_voice_format_without_recording(monkeypatch, error):
    check = Mock(side_effect=error)
    stream = Mock(side_effect=AssertionError("doctor opened a recording stream"))
    monkeypatch.setitem(sys.modules, "sounddevice", SimpleNamespace(check_input_settings=check, RawInputStream=stream))

    _, status, hint = microphone()
    check.assert_called_once_with(samplerate=16000, channels=1, dtype="int16")
    stream.assert_not_called()
    if error is None:
        assert status == "ok"
    else:
        assert status == "unavailable"
        assert "default input" in hint and "--voice" in hint
        assert str(error) not in hint


def test_missing_voice_extra_has_install_instructions(monkeypatch):
    monkeypatch.setitem(sys.modules, "sounddevice", None)
    _, status, hint = microphone()
    assert status == "not checked"
    assert "ashborn[voice]" in hint


class _BrokenImport:
    """A sounddevice whose import fails the way a missing or broken PortAudio does."""

    def __init__(self, error):
        self.error = error

    def find_spec(self, name, path=None, target=None):
        if name == "sounddevice":
            raise self.error
        return None


@pytest.mark.parametrize("error", [OSError("PortAudio library not found"), AttributeError("broken build")])
def test_portaudio_load_failure_is_reported_not_raised(monkeypatch, error):
    monkeypatch.delitem(sys.modules, "sounddevice", raising=False)
    monkeypatch.setattr(sys, "meta_path", [_BrokenImport(error), *sys.meta_path])
    _, status, hint = microphone()
    assert status == "unavailable"
    assert "PortAudio" in hint and "--voice" in hint


def test_a_hanging_format_query_times_out_and_doctor_carries_on(monkeypatch):
    release = threading.Event()
    entered = threading.Event()

    def hang(**_):
        entered.set()
        release.wait(10)  # a stuck driver; released at the end so no thread outlives the test

    monkeypatch.setitem(sys.modules, "sounddevice", SimpleNamespace(check_input_settings=hang))
    monkeypatch.setattr(cli, "_MIC_QUERY_TIMEOUT_S", 0.05)
    try:
        t0 = time.monotonic()
        rows = _perm_checks_windows()
        elapsed = time.monotonic() - t0
    finally:
        release.set()

    assert entered.is_set()
    assert elapsed < 2
    assert [name for name, _, _ in rows] == ["Screen capture", "Input injection", "Microphone"]
    _, status, hint = rows[-1]
    assert status == "unverified"
    assert "--voice" in hint and "16 kHz mono PCM16" in hint and "0.05 s" in hint


def test_a_query_that_answers_in_time_is_not_cut_short(monkeypatch):
    monkeypatch.setitem(sys.modules, "sounddevice", SimpleNamespace(check_input_settings=lambda **_: time.sleep(0.05)))
    monkeypatch.setattr(cli, "_MIC_QUERY_TIMEOUT_S", 5.0)
    assert microphone()[1] == "ok"


def test_cli_transcribe_wav_prints_transcript(tmp_path, capsys):
    from ashborn.audio.sources import write_wav

    wav = tmp_path / "cmd.wav"
    # 1 second of silence at 16 kHz PCM16 -> FakeSTT emits full multi-word text.
    write_wav(wav, b"\x00\x00" * 16000, 16000)
    code = cli.main(["transcribe", str(wav), "--stt", "fake:open notepad"])
    assert code == 0
    assert capsys.readouterr().out.strip() == "open notepad"
