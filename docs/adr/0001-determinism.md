# ADR 0001: Determinism and current formats

Status: accepted; updated for the current-format cleanup.

## Context

Sounds are committed documents, rendered through Rust, the CLI, native playback,
or Python. A refactor must preserve their samples and the agreement between an
offline bounce and streaming playback. Historical DSP implementations added
separate behavior paths without serving the current product.

## Decision

Keep SoundDoc/Song schema 2 and DSP engine 5 as the defaults. Accept an
explicit engine 6 pin for the new oscillator and drive kernels. Both use
the same graph evaluator and scheduling rules. Compiling a Song preserves
the engine in the resolved document and its hash. Unsupported pins fail
validation. Golden samples cover both revisions.

The current renderer uses deterministic f64 transcendental kernels in
`crates/tono-core/src/det.rs`. RNG streams remain seeded by node position and
named tracks. One bounded block evaluator serves both the bounce and streaming;
whole-buffer constructs use a rendered Player fallback.

Live instrument LFOs keep their own 64-frame clock across callback boundaries.
Identical controls scheduled at the same sample frames must reproduce the
same audio regardless of how the host partitions those frames.

Golden PCM hashes and block-size sweeps prove the current output. Investigate a
changed hash before accepting it: organisation alone must not change sound.
An intentional sound or format change requires an explicit revision decision
and updated fixtures. Retaining every historical implementation is not policy.

Removing a node type is not a revision: a document that never used it renders
the same bytes under the same `engine` pin, and one that did fails to parse
with the unknown type named. 1.11.0 removed `wavetable`, `bitcrush`,
`downsample`, `ringmod`, `flanger`, `phaser`, `duck`, `convolve` and
`granular` on that basis; schema 2 and engine 5 stay.

## Consequences

Each ready pull request runs the core and CLI tests, including the golden corpus,
on Linux, macOS and Windows with the pinned toolchain. The Linux gate also
checks optimized PCM and Program hashes with default features disabled.
It runs with current stable Rust on the weekly schedule.

Useful proofs: `tests/golden.rs`, streaming byte-identity tests,
`tests/equivalence.rs`, and `tests/soak.rs` in `crates/tono-core`.
