# Determinism and streaming

A render depends on the graph, DSP revision, seed and sample rate. The current engine uses
fixed f64 transcendental kernels, so the same supported document produces
byte-identical samples across platforms.

## Current formats

SoundDocs and Songs default to schema `version: 2` and DSP `engine: 5`.
You can also select `engine: 6`. Unsupported pins fail validation.
Compiled Programs use format 3 and verify both their content hash and resolved
document on load. Recompile the source song when a bundle is unsupported.

Noise, dust and pluck bursts use deterministic per-node random streams.
Named tracks have independent streams; editing another track does not move
their random draws. Save the source JSON and seed with exported audio.

## Choosing a DSP revision

Keep engine 5 to reproduce existing sounds. To try engine 6, change one
field on a SoundDoc or Song. In Rust, set
`doc.engine = tono_core::dsl::HIGH_QUALITY_ENGINE`.

```json
{
  "name": "high-pulse",
  "engine": 6,
  "duration": 0.25,
  "sample_rate": 48000,
  "root": {
    "type": "chain",
    "stages": [
      { "type": "square", "freq": 2700, "duty": 0.35 },
      { "type": "drive", "amount": 3, "shape": "tanh" }
    ]
  }
}
```

- At 48 kHz, saw and pulse oscillators blend from PolyBLEP to a finite
  harmonic series between 1 and 1.5 kHz. The thresholds scale with sample
  rate. Each partial fades out as it approaches Nyquist. This also applies
  to unison and sequenced voices that use those oscillators.
- Drive uses twice the project rate with half-band filtering. This reduces
  aliasing and adds about six frames of delay per stage compared with engine
  5. Account for that delay when mixing parallel dry and driven signals.
  Set `"aa": false` to use the same unfiltered curve in either revision.
- The extra math costs CPU. Measure the densest passage at the callback
  size and sample rate you plan to ship. The engine pin travels with a
  compiled Program. Standalone effect chains use engine 5.

## Memory use

The graph evaluator processes up to 256 frames at a time. A longer sound
uses the same graph scratch space. Built-in sequences keep a voice per
audible note. Memory depends on the score and instrument state, including
the delay line for a plucked string. Extending a chord or a rest adds no
sample storage. Only notes overlapping the current block run. Random draws
and floating-point additions follow score order, even for unsorted chords.

`StreamSource` runs a separate peak scan over the duration before playback.
Its setup time still grows with the length of the piece. SoundFont playback
keeps a continuous buffer so the instrument can ring through rests.
Offline output, exported stems and whole-buffer effects also need space
for their samples.

## Native streaming

`StreamGraph::blockers` explains which parts need a whole-buffer render.
`Player` supplies that render when native streaming is unavailable.

| Streams natively | Uses the buffer-backed Player |
|---|---|
| Source nodes and their modulators, including noise, dust and sequences | SoundFont sampler sequences |
| Every processor, including modulated filter/EQ cutoffs and gain amounts | Nested mixers |
| A tracks root with sidechains, buses and automation | Whole-buffer normalization, loop playback, Haas/Wide stereo treatment |

`StreamGraph` returns the raw signal. For playback that matches the
finished bounce, use `runtime::StreamSource`. At construction it measures
the peak over the document's duration, accounting for both stereo channels.
It applies the same constant gain as the bounce and silences non-finite
samples. The match holds for that duration at any callback size. A
free-running oscillator can exceed the measured peak after the end.

For live compilation, `CompileTarget::Runtime` rejects streaming blockers.

## Live playback

For identical notes and control changes at the same frames, a live
`Instrument` produces the same samples across callback sizes. Vibrato,
filter wobble and tremolo advance every 64 frames, including during rests.
The control clock continues across calls to `fill`.

A `Performance` executes all commands for a frame in submission order before
rendering it. A call covering frames 0 through 255 leaves every command for
frame 256 pending. Queue commands ahead of the render clock and
[monitor the audio ring](/guides/live#monitor-the-audio-ring) to distinguish
a late callback from a change in the rendered audio.
