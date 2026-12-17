import type { RenderedAudio } from "./wav";

export interface Levels {
  rms: number;
  peak: number;
  envelope: number[];
  spectrum: number[];
}

export const db = (value: number) => 20 * Math.log10(Math.max(1e-6, value));

// Only attenuate, even when a recipe is already near full scale.
// A silent side has no meaningful reference level.
export function matchedGain(own: number, other: number) {
  return own > 0 && other > 0 ? Math.min(1, other / own) : 1;
}

export function measure(audio: RenderedAudio): Levels {
  let energy = 0,
    peak = 0;
  const envelope = Array<number>(160).fill(0);
  const count = audio.left.length;
  for (const channel of [audio.left, audio.right]) {
    for (let i = 0; i < count; i++) {
      const sample = channel[i];
      const bin = Math.floor((i * envelope.length) / count);
      energy += sample * sample;
      peak = Math.max(peak, Math.abs(sample));
      envelope[bin] = Math.max(envelope[bin], Math.abs(sample));
    }
  }
  return { rms: Math.sqrt(energy / (2 * count)), peak, envelope, spectrum: spectrum(audio) };
}

const size = 2048;
const window = Float64Array.from({ length: size }, (_, i) => 0.5 - 0.5 * Math.cos((2 * Math.PI * i) / size));
export const binHz = (i: number, sampleRate: number) => (i * sampleRate) / size;

// Average power over at most 16 Hann windows in each channel. Combining
// magnitudes keeps out-of-phase material visible. Never used for synthesis.
function spectrum(audio: RenderedAudio) {
  const bins = Array<number>(size / 2).fill(0);
  const real = new Float64Array(size),
    imag = new Float64Array(size);
  const count = Math.min(16, Math.ceil(audio.left.length / size));
  for (const channel of [audio.left, audio.right]) {
    for (let block = 0; block < count; block++) {
      const start =
        count === 1
          ? Math.floor((channel.length - size) / 2)
          : Math.round((block * (channel.length - size)) / (count - 1));
      for (let j = 0; j < size; j++) real[j] = (channel[start + j] ?? 0) * window[j];
      imag.fill(0);
      fft(real, imag);
      for (let i = 0; i < bins.length; i++) bins[i] += real[i] ** 2 + imag[i] ** 2;
    }
  }
  return bins.map((power) => (Math.sqrt(power / (2 * count)) * 4) / size);
}

// In-place radix-2 FFT. Permute into bit-reversed order before butterflies.
function fft(real: Float64Array, imag: Float64Array) {
  for (let i = 1, j = 0; i < size; i++) {
    let bit = size / 2;
    while (j & bit) {
      j ^= bit;
      bit >>= 1;
    }
    j ^= bit;
    if (i < j) [real[i], real[j]] = [real[j], real[i]];
  }
  for (let span = 2; span <= size; span *= 2) {
    for (let k = 0; k < span / 2; k++) {
      const angle = (-2 * Math.PI * k) / span;
      const c = Math.cos(angle),
        s = Math.sin(angle);
      for (let a = k; a < size; a += span) {
        const b = a + span / 2;
        const r = c * real[b] - s * imag[b],
          i = c * imag[b] + s * real[b];
        real[b] = real[a] - r;
        imag[b] = imag[a] - i;
        real[a] += r;
        imag[a] += i;
      }
    }
  }
}
