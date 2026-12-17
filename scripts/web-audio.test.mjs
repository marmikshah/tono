import assert from 'node:assert/strict';
import test from 'node:test';
import { encodeWav } from '../docs/.vitepress/theme/audio/wav.ts';
import { matchedGain, measure, binHz } from "../docs/.vitepress/theme/audio/measure.ts";

test('WAV contains actual stereo PCM, the source rate, and bounded signed samples', () => {
  const result = encodeWav({
    left: new Float32Array([0, 1, -1, 2, -2, 0.5]),
    right: new Float32Array([0.25, -0.25, 0.75, 0, 1, -0.5]),
    sampleRate: 44100, looping: false,
  });
  const view = new DataView(result);
  const text = (start, length) => new TextDecoder().decode(new Uint8Array(result, start, length));
  assert.equal(text(0, 4), 'RIFF');
  assert.equal(text(8, 4), 'WAVE');
  assert.equal(text(12, 4), 'fmt ');
  assert.equal(text(36, 4), 'data');
  assert.equal(view.getUint32(4, true), result.byteLength - 8);
  assert.equal(view.getUint16(20, true), 1);
  assert.equal(view.getUint16(22, true), 2);
  assert.equal(view.getUint32(24, true), 44100);
  assert.equal(view.getUint32(28, true), 176400);
  assert.equal(view.getUint16(32, true), 4);
  assert.equal(view.getUint16(34, true), 16);
  assert.equal(view.getUint32(40, true), 24);
  assert.deepEqual(Array.from({ length: 12 }, (_, i) => view.getInt16(44 + 2 * i, true)),
    [0, 8192, 32767, -8192, -32768, 24575, 32767, 0, -32768, 32767, 16384, -16384]);
});

test('loop downloads retain whole-buffer sampler loop metadata', () => {
  const result = encodeWav({ left: new Float32Array(8), right: new Float32Array(8), sampleRate: 48000, looping: true });
  const at = 44 + 8 * 4;
  const view = new DataView(result);
  assert.equal(new TextDecoder().decode(new Uint8Array(result, at, 4)), 'smpl');
  assert.equal(view.getUint32(at + 4, true), 60);
  assert.equal(view.getUint32(at + 16, true), 20833);
  assert.equal(view.getUint32(at + 36, true), 1);
  assert.equal(view.getUint32(at + 52, true), 0);
  assert.equal(view.getUint32(at + 56, true), 7);
  assert.equal(view.getUint32(4, true), result.byteLength - 8);
});

test('invalid PCM cannot produce a silently corrupt download', () => {
  const base = { left: new Float32Array([0]), right: new Float32Array([0]), sampleRate: 48000, looping: false };
  assert.throws(() => encodeWav({ ...base, right: new Float32Array(2) }));
  assert.throws(() => encodeWav({ ...base, sampleRate: 0 }));
  assert.throws(() => encodeWav({ ...base, left: new Float32Array([NaN]) }));
  assert.throws(() => encodeWav({ ...base, left: new Float32Array([Infinity]) }));
});

test("A/B comparison preserves opposite phases and locates a known spectral peak", () => {
  const sampleRate = 48_000
  const left = Float32Array.from({ length: 8192 }, (_, i) => Math.sin(2 * Math.PI * 1500 * i / sampleRate))
  const right = left.map(x => -x)
  const levels = measure({ left, right, sampleRate })
  const bin = levels.spectrum.indexOf(Math.max(...levels.spectrum))
  assert.equal(binHz(bin, sampleRate), 1500)
  assert(Math.abs(levels.spectrum[bin] - 1) < 1e-6)
  assert(Math.abs(levels.rms - Math.SQRT1_2) < 1e-6)
  assert.equal(levels.peak, 1)
  assert.equal(Math.max(...levels.envelope), 1)
})

test("RMS matching never amplifies, handles silence and supports short clips", () => {
  assert.equal(matchedGain(0.5, 0.25), 0.5)
  assert.equal(matchedGain(0.25, 0.5), 1)
  assert.equal(matchedGain(0, 0.5), 1)
  assert.equal(matchedGain(0.5, 0), 1)
  const left = Float32Array.of(0)
  const levels = measure({ left, right: left, sampleRate: 8000 })
  assert.equal(levels.rms, 0)
  assert(levels.spectrum.every(v => v === 0))
})
