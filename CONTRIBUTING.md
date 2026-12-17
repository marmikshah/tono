# Contributing to tono

Bug reports, fixes and docs improvements are welcome, including patches for
macOS and Windows. CI runs the core and CLI tests and compiles speaker
playback on Linux, macOS and Windows. The installed-wheel checks run on Linux
x86_64. For larger
changes, open an issue first so the design can be agreed before you invest time.

## Setup

Rust uses the pinned toolchain in `rust-toolchain.toml`. The default workspace
members (core and CLI) need no native packages:

```sh
cargo test --locked
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
```

The full gate, including the core `cpal` speaker feature and the Python
extension, is in the [README](README.md) and runs in CI on every pull request.
Linux needs the ALSA development package (`libasound2-dev`).

Criterion benchmarks live in `crates/tono-core/benches/render.rs`
(`cargo bench --locked -p tono-core --bench render`, or append `-- --test`
for a quick execution check). Compare timings on the same hardware and
feature set. `runtime/ring_roundtrip_512` measures a pump and drain on one
thread. Device latency and scheduler delays require separate measurements.

Core pull requests run the base and candidate on one CI runner. See the
**benchmark** job summary for changes in mean time. It flags differences
of at least 5% when Criterion confidence intervals are disjoint. This is a
report only. The artifact includes both sets of measurements. Run the same
comparison locally from two checkouts with separate output directories.

```sh
# In the base checkout, then in the candidate checkout
CRITERION_HOME=/tmp/tono-base cargo bench --locked -p tono-core --bench render
CRITERION_HOME=/tmp/tono-candidate cargo bench --locked -p tono-core --bench render
python3 scripts/benchmark_report.py /tmp/tono-base /tmp/tono-candidate
```

The piano chord benchmarks separate graph preparation from the cost of a
64, 128 or 512 frame callback. For a manual run, select the benchmark input
in the CI workflow. It compares the chosen branch against the default branch
or its previous commit when both point to the same revision.

## Checking audio changes

```sh
cargo test --locked -p tono-core --test audio_quality -- --nocapture
cargo test --locked -p tono-core --test rt_alloc -- --nocapture
cargo test --locked --release -p tono-core --no-default-features --test golden --test equivalence
cargo test --locked -p tono-core --test soak -- --ignored
```

The spectral test measures unwanted power relative to the fundamental in
decibels (dBc) for three oscillator shapes at 44.1, 48 and 96 kHz. More
negative values mean less unwanted energy. For a new DSP revision, compare
these readings and listen to level-matched renders. The golden tests check
sample identity separately.

The allocation test counts requested heap bytes on the rendering thread.
For the bounce fixtures it subtracts the returned audio buffers to isolate
temporary allocations. A separate sparse sequence check measures the cost of
adding 118 seconds of rests between two notes. The soak tests compare long playback runs and the
threaded audio ring against deterministic references.

## Ground rules

- **Determinism is the product.** Do not change rendered samples for an
  existing `engine` revision. Behavior changes need a new engine revision; see
  [ADR 0001](docs/adr/0001-determinism.md) and the golden tests.
- **Realtime code does not allocate.** See ADR 0005 and
  `crates/tono-core/tests/rt_alloc.rs`.
- Add tests with the change: regression or property tests in
  `crates/tono-core/tests/`, Python checks in `crates/tono-py/tests/`.
- Update `CHANGELOG.md` under "Unreleased" and any affected docs. Docs code
  examples must run against the checkout.
- **Public API changes are explicit.** `crates/tono-core/public-api.txt` is a
  snapshot of the `tono-core` API and CI fails when the crate no longer
  matches it. If you add, remove or change a public item, regenerate the
  snapshot in the same PR so the diff is part of the review, and add a
  changelog line for the change (under "Breaking" when it removes or renames
  something). It needs the nightly date and `cargo-public-api` version pinned
  in `.github/workflows/ci.yml`:

  ```sh
  rustup toolchain install nightly-2026-06-26 --profile minimal
  cargo install --locked cargo-public-api@0.52.0
  RUSTUP_TOOLCHAIN=nightly-2026-06-26 cargo public-api -p tono-core --all-features -ss --color never > crates/tono-core/public-api.txt
  ```
- Keep commits focused, and describe what changed and why in the PR.
- Disclose substantial AI assistance in the PR description; you remain
  responsible for understanding and testing the change.

## Releases

Maintainers only. Every version below 2.0 may break the API; the changelog
is where that is disclosed, so the release is only as good as its notes.

1. Turn the "Unreleased" changelog entries into a `## X.Y.Z — date` section.
   Every public API removal or rename, CLI change and document-format change
   goes under "Breaking" with a migration note. Older entries are history and
   stay as they are.
2. Set `workspace.package.version` and `workspace.dependencies.tono-core`
   in `Cargo.toml` to the same value (member crates inherit it), then run
   `python scripts/release.py check-version vX.Y.Z`.
3. Confirm `crates/tono-core/public-api.txt` is the API being released and
   that the `semver` CI job's report matches the "Breaking" section. Run the
   full gate from the README plus `cargo test --locked -p tono-core --test
   soak -- --ignored` and `cargo deny check advisories licenses`.
4. Merge, wait for master CI to pass on the merge commit, then run
   **Actions → Release → Run workflow** on `master`. Nobody tags by hand.
   `release.yml` refuses a dispatch that is not the live `master`, whose
   version is already tagged, whose changelog heading is missing or undated,
   or whose master CI run has not passed. It then builds the CLI binaries
   (Linux x86_64, macOS Apple silicon and Intel, Windows x86_64, with SHA-256
   sidecars) and the tested `tono-py` wheel and sdist (`wheels.yml`),
   publishes `tono-core` and then `tono` to crates.io (`production`
   environment), publishes the wheel and sdist to PyPI (`pypi` environment,
   trusted publishing), and last creates the `vX.Y.Z` tag and the GitHub
   Release from that changelog section with the binaries attached. Every
   publish skips what is already published, so "Re-run failed jobs" resumes
   a release that stopped partway.
5. A published crate version cannot be unpublished, only yanked. Speaker
   playback and real SoundFont output need a host with a device; record any
   check that could not be run in the release review.

By contributing you agree that your work is licensed under the [MIT License](LICENSE).

## Browser audio checks

Run `npm run docs:build` and `npm run docs:test` after changing synthesis.
The recipe exporter records a checksum of each native stereo channel in
`generated/sfx/pcm.json`. The browser test renders every catalog entry twice,
checks both channels against the native render and reports the recipe and
channel if they diverge. The smaller reference set compares individual bits.

The catalog tests also flag sustained full-scale samples and isolated spikes.
Music loops must join below −40 dB. For noisy ambience a larger change can be
ordinary. Compare it with the RMS sample-to-sample change over 25 ms on
each side, with a hard limit of −25 dB. Listen to the join on repeat before
changing a recipe or adjusting the thresholds.
