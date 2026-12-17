# Determinism and streaming

A render depends on the graph, seed and sample rate. The current engine uses
fixed f64 transcendental kernels, so the same supported document produces
byte-identical samples across platforms.

## Current formats

SoundDocs and Songs use schema `version: 2` and DSP `engine: 5`. Omitted pins
select these defaults. Explicit unsupported revisions fail validation.
Compiled Programs use format 3 and verify both their content hash and resolved
document on load. Recompile the source song when a bundle is unsupported.

Noise, dust and pluck bursts use deterministic per-node random streams.
Named tracks have independent streams; editing another track does not move
their random draws. Save the source JSON and seed with exported audio.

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
