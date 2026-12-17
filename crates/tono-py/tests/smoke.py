"""End-to-end smoke test for the tono Python bindings.

Covers the deterministic pull API (no audio device needed, so it runs in CI) and
asserts the live-stream classes are exported. The owned-stream Engine is exercised
only when an output device is available.

Run from the repo root after `maturin develop -m crates/tono-py/Cargo.toml`:
    python3 crates/tono-py/tests/smoke.py
"""

import sys
from pathlib import Path

import numpy as np

import tono

FIXTURES = Path(__file__).resolve().parents[2] / "tono-core" / "tests" / "fixtures"


def test_render_is_deterministic() -> None:
    doc = (FIXTURES / "blip.json").read_text()
    a = tono.render(doc)
    b = tono.render(doc)
    assert a.dtype == np.float32
    assert len(a) > 0
    assert np.array_equal(a, b), "render must be byte-identical across calls"


def test_patch_params_vary_the_render() -> None:
    patch = tono.Patch((FIXTURES / "parametric-impact.patch.json").read_text())
    assert set(patch.defaults()) == {"hardness", "size"}
    soft = patch.render(hardness=0.2, size=0.3)
    hard = patch.render(hardness=0.9, size=0.3)
    assert np.array_equal(soft, patch.render(hardness=0.2, size=0.3)), "deterministic"
    assert not np.array_equal(soft, hard), "named params must change the render"


def test_live_classes_exported() -> None:
    for name in ("Engine", "Instrument", "DrumKit", "AdaptiveMusic", "PatchVoice"):
        assert hasattr(tono, name), f"missing {name}"


def test_live_engine_if_device_available() -> None:
    try:
        engine = tono.Engine()
    except RuntimeError as exc:  # no usable default output on headless CI
        print(f"live engine skipped: {exc}")
        return
    # CoreAudio can play a 48 kHz stream on a 44.1 kHz device. Other backends
    # can require the device rate. A fixed-rate failure on a usable device
    # should fail this test.
    requested_rate = 48000 if sys.platform == "darwin" else engine.sample_rate
    del engine
    engine = tono.Engine(requested_rate, ring_frames=1024)
    assert engine.ring_frames == 1024
    assert 0 <= engine.buffered_frames <= engine.ring_frames
    assert engine.underrun_frames >= 0
    assert engine.sample_rate == requested_rate
    engine.load_patch((FIXTURES / "parametric-impact.patch.json").read_text()).trigger(
        hardness=0.2, size=0.3
    )
    engine.drumkit().note_on(36, 1.0)
    engine.instrument("warm_lead").note_on("C4", 0.9)
    del engine
    print("live engine OK")


if __name__ == "__main__":
    test_render_is_deterministic()
    test_patch_params_vary_the_render()
    test_live_classes_exported()
    test_live_engine_if_device_available()
    print("all smoke checks passed")
