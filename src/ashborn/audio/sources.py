"""Audio sources yielding mono PCM16 chunks: WAV files (real-time paced or
fast) and the live microphone (optional `voice` extra)."""

from __future__ import annotations

import array
import asyncio
import os
import wave
from pathlib import Path
from typing import AsyncIterator

CHUNK_MS = 30


def read_wav(path: str | Path) -> tuple[bytes, int]:
    """Return (mono PCM16LE bytes, sample_rate). Reject incomplete frames before transcription."""
    with wave.open(str(path), "rb") as w:
        if w.getsampwidth() != 2:
            raise ValueError("only 16-bit PCM WAV is supported")
        rate = w.getframerate()
        ch = w.getnchannels()
        frames = w.getnframes()
        data = w.readframes(frames)
        if len(data) != frames * ch * 2:
            raise ValueError("truncated PCM WAV: audio ends before the declared frame count")
        # getnframes() rounds down. A further read stays inside the WAV data chunk.
        if w.readframes(1):
            raise ValueError("truncated PCM WAV: incomplete final frame")
    if ch == 1:
        return data, rate
    samples = array.array("h")
    samples.frombytes(data)
    mono = array.array("h", (sum(samples[i : i + ch]) // ch for i in range(0, len(samples), ch)))
    return mono.tobytes(), rate


def write_wav(path: str | Path, pcm: bytes, rate: int) -> None:
    if rate <= 0:
        raise ValueError("WAV sample rate must be positive")
    if len(pcm) % 2:
        raise ValueError("PCM16 audio must contain whole samples")
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)


def resample(pcm: bytes, src: int, dst: int) -> bytes:
    """Linear resampling of mono PCM16, good enough for speech."""
    if src == dst:
        return pcm
    s = array.array("h")
    s.frombytes(pcm)
    n = int(len(s) * dst / src)
    if src > dst > 0 and src % dst == 0:
        # Every output lands on an input sample. Keep the same floor length.
        step = src // dst
        return s[: n * step : step].tobytes()
    out = array.array("h", [0]) * n
    if 2 * src == 3 * dst:
        # 24 kHz to 16 kHz: each triple yields its first sample and the midpoint
        # of the other two. A trailing pair contributes only its first sample.
        out[::2] = s[:-1:3]
        for i, a, b in zip(range(1, n, 2), s[1::3], s[2::3]):
            out[i] = int((a + b) / 2)  # truncate toward zero, including negative halves
        return out.tobytes()
    for i in range(n):
        pos = i * src / dst
        j = int(pos)
        frac = pos - j
        a = s[j] if j < len(s) else 0
        b = s[j + 1] if j + 1 < len(s) else a
        out[i] = int(a + (b - a) * frac)
    return out.tobytes()


async def wav_chunks(
    path: str | Path, realtime: bool = True, chunk_ms: int = CHUNK_MS
) -> AsyncIterator[tuple[bytes, int]]:
    # PowerShell can pass ~ through to --voice-file. Keep explicit ./~/ paths literal.
    source = Path(path).expanduser() if str(path).startswith(("~/", "~" + os.sep)) else path
    try:
        pcm, rate = read_wav(source)
    except OSError as exc:
        # Keep the user's spelling in errors so a profile name cannot break redirected output.
        if exc.filename == str(source):
            exc.filename = str(path)
        raise
    step = rate * chunk_ms // 1000 * 2
    for i in range(0, len(pcm), step):
        if realtime:
            await asyncio.sleep(chunk_ms / 1000)
        yield pcm[i : i + step], rate


async def _winmm_mic_chunks(rate: int = 16000, chunk_ms: int = CHUNK_MS) -> AsyncIterator[tuple[bytes, int]]:
    """Live microphone on Windows via built-in winmm.dll (no external audio package)."""
    import ctypes
    from ctypes import wintypes

    winmm = ctypes.WinDLL("winmm")

    class _WaveFormatEx(ctypes.Structure):
        _fields_ = [
            ("wFormatTag", wintypes.WORD),
            ("nChannels", wintypes.WORD),
            ("nSamplesPerSec", wintypes.DWORD),
            ("nAvgBytesPerSec", wintypes.DWORD),
            ("nBlockAlign", wintypes.WORD),
            ("wBitsPerSample", wintypes.WORD),
            ("cbSize", wintypes.WORD),
        ]

    class _WaveHdr(ctypes.Structure):
        _fields_ = [
            ("lpData", ctypes.c_char_p),
            ("dwBufferLength", wintypes.DWORD),
            ("dwBytesRecorded", wintypes.DWORD),
            ("dwUser", ctypes.c_size_t),
            ("dwFlags", wintypes.DWORD),
            ("dwLoops", wintypes.DWORD),
            ("lpNext", ctypes.c_void_p),
            ("reserved", ctypes.c_size_t),
        ]

    chunk_bytes = max(320, rate * chunk_ms // 1000 * 2)
    fmt = _WaveFormatEx(1, 1, rate, rate * 2, 2, 16, 0)
    h_in = wintypes.HANDLE()
    res = winmm.waveInOpen(ctypes.byref(h_in), 0xFFFFFFFF, ctypes.byref(fmt), 0, 0, 0)
    if res != 0:
        raise RuntimeError(f"no Windows recording device available (winmm error {res})")

    whdr_done = 0x00000001
    buf_count = 4
    raw_bufs = [(ctypes.c_char * chunk_bytes)() for _ in range(buf_count)]
    headers = []
    for raw in raw_bufs:
        hdr = _WaveHdr()
        hdr.lpData = ctypes.cast(raw, ctypes.c_char_p)
        hdr.dwBufferLength = chunk_bytes
        winmm.waveInPrepareHeader(h_in, ctypes.byref(hdr), ctypes.sizeof(hdr))
        winmm.waveInAddBuffer(h_in, ctypes.byref(hdr), ctypes.sizeof(hdr))
        headers.append(hdr)
    winmm.waveInStart(h_in)
    idx = 0
    try:
        while True:
            hdr = headers[idx]
            if not (hdr.dwFlags & whdr_done):
                await asyncio.sleep(0.01)
                continue
            n = min(int(hdr.dwBytesRecorded), chunk_bytes)
            data = ctypes.string_at(raw_bufs[idx], n)
            hdr.dwFlags &= ~whdr_done
            hdr.dwBytesRecorded = 0
            winmm.waveInAddBuffer(h_in, ctypes.byref(hdr), ctypes.sizeof(hdr))
            idx = (idx + 1) % buf_count
            if data:
                yield data, rate
    finally:
        winmm.waveInStop(h_in)
        winmm.waveInReset(h_in)
        for hdr in headers:
            winmm.waveInUnprepareHeader(h_in, ctypes.byref(hdr), ctypes.sizeof(hdr))
        winmm.waveInClose(h_in)


async def mic_chunks(rate: int = 16000, chunk_ms: int = CHUNK_MS) -> AsyncIterator[tuple[bytes, int]]:
    """Live microphone via sounddevice (`ashborn[voice]`) or built-in winmm.dll on Windows."""
    try:
        import sounddevice as sd
    except ImportError as exc:  # pragma: no cover - optional
        if os.name == "nt":
            async for chunk in _winmm_mic_chunks(rate=rate, chunk_ms=chunk_ms):
                yield chunk
            return
        raise RuntimeError("live mic needs the voice extra: pip install 'ashborn[voice]'") from exc
    loop = asyncio.get_running_loop()
    q: asyncio.Queue[bytes] = asyncio.Queue()

    def cb(indata, frames, t, status):  # pragma: no cover - needs hardware
        loop.call_soon_threadsafe(q.put_nowait, bytes(indata))

    blocksize = rate * chunk_ms // 1000
    with sd.RawInputStream(samplerate=rate, channels=1, dtype="int16", blocksize=blocksize, callback=cb):
        while True:
            yield await q.get(), rate
