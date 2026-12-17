<p align="center">
  <a href="https://marmikshah.github.io/tono/">
    <img src=".github/assets/tono.svg" width="100%" alt="tono. Deterministic game audio">
  </a>
</p>

<p align="center">
  <strong><a href="https://marmikshah.github.io/tono/create">Open&nbsp;Studio</a></strong>
  ·
  <a href="https://marmikshah.github.io/tono/sounds">Sounds</a>
  ·
  <a href="https://marmikshah.github.io/tono/bgm">Music</a>
  ·
  <a href="https://marmikshah.github.io/tono/get-started/">Docs</a>
</p>

<p align="center">
  <a href="https://github.com/marmikshah/tono/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/marmikshah/tono/ci.yml?branch=master&amp;label=CI"></a>
  <a href="https://crates.io/crates/tono-core"><img alt="tono-core on crates.io" src="https://img.shields.io/crates/v/tono-core?label=tono-core&amp;color=a394ff"></a>
  <a href="https://pypi.org/project/tono-py/"><img alt="tono-py on PyPI" src="https://img.shields.io/pypi/v/tono-py?label=tono-py&amp;color=a394ff"></a>
  <a href="https://docs.rs/tono-core"><img alt="Rust API documentation" src="https://img.shields.io/docsrs/tono-core"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-98dbc5"></a>
</p>

**tono is a deterministic audio engine written in Rust.**
Make game sound effects, instruments, and adaptive music with Rust, Python, or
the command line. Generate a family of footsteps from a seed, or cue a drum
track to enter on the next bar.

A sound lives in a small JSON recipe called a **SoundDoc**. Commit it alongside your
code. With the same engine revision, seed, and sample rate, the recipe produces
byte-identical samples across supported targets.

## Try it in your browser

[Open Sound Studio](https://marmikshah.github.io/tono/create) and press **Play** on
**Small beat**. On a phone, tap **Open sequencer** first. Add **FM keys**, change a note, then download
the loop as a WAV. The editor runs the Rust engine locally through WebAssembly.

[![Sound Studio with kick, snare, hi-hat, bass, and FM keys arranged over four beats](.github/assets/studio.png)](https://marmikshah.github.io/tono/create)

Looking for a starting point? Try a [coin pickup](https://marmikshah.github.io/tono/sounds?q=coin),
a [soft wind loop](https://marmikshah.github.io/tono/sounds?q=soft%20wind), or
[Neon Sprint](https://marmikshah.github.io/tono/bgm?q=neon%20sprint).
The library includes **64 sound effects** with six variations each and **12 music
themes** with three arrangements each. Download the editable source or the audio,
or [hear complete pieces](https://marmikshah.github.io/tono/showcase).
[Compare two sounds](https://marmikshah.github.io/tono/compare) with matched
RMS levels and inspect their waveforms and spectra.

## Make your first sound

Generate four variations of a coin pickup with the [CLI](https://marmikshah.github.io/tono/reference/cli).
Use an empty output directory.

```sh
cargo install tono
tono generate coin --seed 42 --count 4 -o coins
```

Open `coins/index.html` to compare the four WAVs. Edit the first recipe and
run `tono render coins/coin_v0.json` to write an updated `coin.wav`.
Run `tono templates` for the other starters.

<details>
<summary><strong>Rust</strong> · Generate the same pickup in memory</summary>

```sh
cargo new pickup
cd pickup
cargo add tono-core
```

Replace `src/main.rs` with this example and run `cargo run`.

```rust
use tono_core::generate::{SfxSpec, SfxTemplate, generate_sfx};
use tono_core::render::render;

fn main() {
    let spec = SfxSpec::new(SfxTemplate::Coin, 42);
    let doc = generate_sfx(&spec).expect("valid coin recipe");
    let samples = render(&doc);
    println!("{} mono frames at {} Hz", samples.len(), doc.sample_rate);
    assert_eq!(samples, render(&doc));
}
```

[Render to WAV](https://marmikshah.github.io/tono/get-started/quickstart) ·
[Rust API](https://docs.rs/tono-core) · [Examples](crates/tono-core/examples)

</details>

<details>
<summary><strong>Python</strong> · Render the saved recipe to a NumPy array</summary>

With CPython 3.9+ in a virtual environment, install `tono-py`. The import name is `tono`.

```sh
python -m pip install tono-py
```

Run this from the directory containing `coins/`.

```python
from pathlib import Path
import tono

recipe = Path("coins/coin_v0.json").read_text(encoding="utf-8")
samples = tono.render(recipe)
print(samples.shape, samples.dtype)
```

Linux x86_64 has a prebuilt wheel. Building from source requires Rust and, on
Linux, ALSA development headers. See [installation](https://marmikshah.github.io/tono/get-started/),
the [Python guide](https://marmikshah.github.io/tono/guides/python), and
[example scores](crates/tono-content/examples/python).

</details>

## Build sound into a game

| Goal | Start here |
| --- | --- |
| Vary a footstep on each surface | [Generate seeded effects](https://marmikshah.github.io/tono/guides/generation) and [expose patch parameters](https://marmikshah.github.io/tono/guides/live#vary-an-effect-without-shipping-wavs) |
| Write a song with reusable sections | [Arrange tracks and patterns](https://marmikshah.github.io/tono/guides/songs), then export a mix or individual stems |
| Change music as the player moves | [Schedule transitions](https://marmikshah.github.io/tono/guides/live) and [crossfade layers](crates/tono-core/examples/adaptive.rs) |
| Rebuild audio in CI | [Check deterministic rendering](https://marmikshah.github.io/tono/reference/determinism) and [inspect the engine](https://marmikshah.github.io/tono/architecture.html) |

The core runs without an audio device. Stream stereo frames to your own callback
or enable the `cpal` feature for speakers. The CLI writes WAV by default. Its
optional `midi`, `encode`, and `play` features add MIDI, FLAC/Ogg, and playback.

## Versioning and stability

- **Compatibility** — Rust 1.88+, SoundDoc and Song schema 2, Program format 3.
  DSP engine 5 remains the default. Set `"engine": 6` to try
  [harmonic oscillators and oversampled drive](https://marmikshah.github.io/tono/reference/determinism#choosing-a-dsp-revision).
  Keep a compatible release to replay older projects.
- **API stability** — Before 2.0, minor releases may change public APIs, CLI
  commands, document fields, or the minimum Rust version. Check the
  [changelog](CHANGELOG.md) for migrations. Pin an exact version such as
  `tono-core = "=1.12.0"` when you need a fixed API.
- **Verification** — CI tests the core and CLI on Linux, macOS, and Windows,
  compiles speaker support on all three, and tests the installed Python wheel
  on Linux x86_64. A change to a pinned render is a bug.
- **Review** — The pre-2.0 code was generated with AI assistance under human
  direction and has not had a full line-by-line human review. Review it before
  production use.

## Contributing

Start with the [contributor guide](CONTRIBUTING.md) and [design decisions](docs/adr/README.md).
The workspace contains the [engine](crates/tono-core), [CLI](crates/tono-cli),
[Python bindings](crates/tono-py), [WebAssembly adapter](crates/tono-web),
[sound library](crates/tono-content), and [docs site](docs/README.md).

<details>
<summary>Build and test from a checkout</summary>

Rust uses the pinned toolchain. The default tests need no audio device.

```sh
cargo run --locked -- --help
cargo test --locked
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
```

For all features, install ALSA development headers on Linux (`libasound2-dev`).
The last command plays an example through the default device.

```sh
cargo test --locked --workspace --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo run --locked -p tono-core --features cpal --example live_band
```

For Python, activate a virtual environment first.

```sh
python -m pip install maturin numpy
maturin develop -m crates/tono-py/Cargo.toml
python crates/tono-py/tests/smoke.py
python crates/tono-py/tests/test_typed.py
```

For the docs site, use Node 22.12+ and Rust.

```sh
npm ci
rustup target add wasm32-unknown-unknown
npm run docs:check
npm run docs:build
npm run docs:test
npm run docs:dev
```

</details>

[MIT license](LICENSE) · [Report a security issue](SECURITY.md) ·
[Releases](https://github.com/marmikshah/tono/releases)
