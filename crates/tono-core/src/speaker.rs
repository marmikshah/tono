//! Native audio output: a `cpal` [`Speaker`] feeding any [`AudioSource`] to
//! the default output device. Needs the `cpal` feature (off by default).
//!
//! This is the one speaker adapter the native faces share — the `tono play`
//! subcommand, the Python bindings and the runnable examples all stream
//! through it. Device setup, the f32 output gate, callback panic containment
//! and channel adaptation live here; the callback uses a nonblocking source
//! lock and outputs silence while [`control`](Speaker::control) holds it.
//!
//! Build a sound or an instrument in a few lines of Rust and hear it:
//!
//! ```no_run
//! use tono_core::speaker::{play_doc, Speaker, device_sample_rate};
//! use tono_core::instrument::{Instrument, InstrumentDesign, Note};
//! # fn demo(doc: &tono_core::dsl::SoundDoc, patch: tono_core::patch::Patch) -> anyhow::Result<()> {
//! play_doc(doc, 0.6)?;                                   // hear a sound
//! let sr = device_sample_rate()?;
//! let inst = Instrument::new(InstrumentDesign::new(patch), sr)?;
//! let speaker = Speaker::open(inst)?;                    // keep it playing
//! speaker.control(|i| { i.note_on(Note::C4, 0.9); });    // drive it live
//! # Ok(()) }
//! ```
//!
//! Sources render at the device's sample rate — build your `Engine`/`Instrument`
//! with [`device_sample_rate`]. This uses a `Mutex` around the source (fine for a
//! playground/prototype); a shipping game wants the wait-free
//! [`Engine::split`](crate::runtime::Engine::split) seam instead.
//!
//! The examples in `crates/tono-core/examples` are one each for the main flows
//! (run them with `cargo run -p tono-core --features cpal --example NAME`):
//! `playground` (build sounds and instruments in code), `live_band` (a drum
//! kit and a piano in one `Mixer`, notes sent from your code), `lofi` (compose
//! a full song with the catalog and hear it, or write its SoundDoc), `buses`
//! (live DSP on mixer buses) and `adaptive` (intensity stems plus a stinger).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::dsl::SoundDoc;
use crate::player::Player;
use crate::runtime::{AudioSource, SCRATCH_FRAMES, whole_frames, write_interleaved};

/// The common stereo path writes directly into the device buffer. Adapt
/// other layouts in bounded spans with scratch allocated before playback.
fn fill_device(
    source: &mut impl AudioSource,
    data: &mut [f32],
    channels: usize,
    scratch: &mut [f32],
) {
    if channels == 2 {
        source.fill(whole_frames(data));
        return;
    }
    for block in data.chunks_mut(SCRATCH_FRAMES * channels) {
        let n = block.len() / channels;
        let stereo = &mut scratch[..2 * n];
        source.fill(stereo);
        write_interleaved(block, channels, stereo);
    }
}

/// The default output device's sample rate. Build your `Engine` / `Instrument`
/// with this so it renders at the rate the speaker consumes.
pub fn device_sample_rate() -> anyhow::Result<u32> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("no default output device"))?;
    Ok(device.default_output_config()?.sample_rate())
}

/// A live audio output: a stream feeding an [`AudioSource`] until dropped. Drive
/// the source live with [`control`](Self::control).
pub struct Speaker<S: AudioSource + Send> {
    source: Arc<Mutex<S>>,
    _stream: cpal::Stream,
    sample_rate: u32,
}

impl<S: AudioSource + Send + 'static> Speaker<S> {
    /// Open the default output device and start streaming `source` (rendered at
    /// the device sample rate — build the source with [`device_sample_rate`]).
    pub fn open(source: S) -> anyhow::Result<Speaker<S>> {
        Speaker::open_at(source, None)
    }

    /// [`open`](Self::open) with an explicit stream sample rate (`None` = the
    /// device default). Pin the rate when the source was built at a fixed one
    /// (e.g. a pre-rendered ring) and must not be resampled by position.
    pub fn open_at(source: S, sample_rate: Option<u32>) -> anyhow::Result<Speaker<S>> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow::anyhow!("no default output device"))?;
        let config = device.default_output_config()?;
        let channels = usize::from(config.channels()).max(1);
        let sample_format = config.sample_format();
        let mut stream_config: cpal::StreamConfig = config.into();
        if let Some(sr) = sample_rate {
            stream_config.sample_rate = sr;
        }
        let sample_rate = stream_config.sample_rate;

        let source = Arc::new(Mutex::new(source));
        let cb = source.clone();
        let mut scratch = if channels == 2 {
            Vec::new()
        } else {
            vec![0.0; SCRATCH_FRAMES * 2]
        };
        let on_err = move |e| eprintln!("tono speaker: output stream error: {e}");

        // Only f32 output is supported (the default on modern CoreAudio / WASAPI /
        // ALSA); other formats error with a clear message.
        let stream = match sample_format {
            cpal::SampleFormat::F32 => device.build_output_stream(
                &stream_config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    // Two audio-thread rules, both load-bearing on the C callback:
                    //   1. Never block — `try_lock`, not `lock`; if `control` holds
                    //      the source, output one silent block rather than stall.
                    //   2. Never unwind into cpal's C frame (UB) — contain any
                    //      panic in the render path and fall back to silence.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let locked = match cb.try_lock() {
                            Ok(s) => Some(s),
                            // A prior panic poisoned it; the source is plain audio
                            // state, so recover and keep playing.
                            Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
                            Err(std::sync::TryLockError::WouldBlock) => None,
                        };
                        if let Some(mut s) = locked {
                            fill_device(&mut *s, data, channels, &mut scratch);
                        } else {
                            data.fill(0.0);
                        }
                    }));
                    if result.is_err() {
                        data.fill(0.0);
                    }
                },
                on_err,
                None,
            )?,
            other => {
                anyhow::bail!("unsupported output sample format {other:?} (the speaker needs f32)")
            }
        };
        stream.play()?;
        Ok(Speaker {
            source,
            _stream: stream,
            sample_rate,
        })
    }

    /// The device sample rate the source renders at.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// The shared source handle — the same mutex the audio callback
    /// `try_lock`s. For consumers that park the (`!Send`) `Speaker` on a
    /// dedicated thread and control the source from other threads.
    pub fn shared(&self) -> Arc<Mutex<S>> {
        self.source.clone()
    }

    /// Drive the playing source (e.g. `instrument.note_on(...)`). Holds the
    /// source lock while `f` runs; the audio thread `try_lock`s, so a long `f`
    /// costs at most a silent block rather than a stall — fine for a
    /// playground/prototype.
    pub fn control<R>(&self, f: impl FnOnce(&mut S) -> R) -> R {
        // Recover from a poisoned lock (a panic on another thread) — the
        // source is plain audio state and controlling it must not cascade
        // the panic into the caller.
        f(&mut self.source.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

/// Play `source` through the speakers for `secs` seconds (blocking).
pub fn play<S: AudioSource + Send + 'static>(source: S, secs: f32) -> anyhow::Result<()> {
    let speaker = Speaker::open(source)?;
    std::thread::sleep(Duration::from_secs_f32(secs.max(0.0)));
    drop(speaker);
    Ok(())
}

/// Play the finished stereo bounce on repeat for `secs` seconds. A finite
/// envelope or sequence starts over on each pass. Use [`play_doc_once`]
/// to audition a single pass, or [`crate::runtime::StreamSource`] for a
/// free-running graph.
pub fn play_doc(doc: &SoundDoc, secs: f32) -> anyhow::Result<()> {
    doc.validate().map_err(|e| anyhow::anyhow!(e))?;
    let sr = device_sample_rate()?;
    let source = crate::adaptive::LoopBuffer::from_doc_at(doc, sr);
    let speaker = Speaker::open_at(source, Some(sr))?;
    std::thread::sleep(Duration::from_secs_f32(secs.max(0.0)));
    drop(speaker);
    Ok(())
}

/// A buffered, non-looping [`Player`] as an [`AudioSource`], counting the
/// frames it has served so a caller can tell when the sound is over without
/// taking the source lock.
struct Once {
    player: Player,
    served: Arc<AtomicUsize>,
}

impl AudioSource for Once {
    fn fill(&mut self, out: &mut [f32]) -> usize {
        let n = self.player.fill(out);
        self.served.fetch_add(n, Ordering::Relaxed);
        n
    }
}

/// Play a [`SoundDoc`] once through the speakers — the buffered offline bounce,
/// byte-identical — and return when it has played out or after `secs`
/// seconds, whichever comes first (blocking). This is what `tono play` does.
pub fn play_doc_once(doc: &SoundDoc, secs: f32) -> anyhow::Result<()> {
    // The audition is the bounce, byte-identical: render at the device's rate.
    let mut doc = doc.clone();
    doc.sample_rate = device_sample_rate()?;
    let mut player = Player::new(doc);
    let total_frames = player.frames();
    player.looping = false;
    player.play();
    let served = Arc::new(AtomicUsize::new(0));
    let speaker = Speaker::open(Once {
        player,
        served: served.clone(),
    })?;

    // Return when the document has played out (or the time budget expires),
    // so the caller ends instead of idling on silence.
    let budget = Duration::from_secs_f32(secs.max(0.0));
    let start = std::time::Instant::now();
    while served.load(Ordering::Relaxed) < total_frames && start.elapsed() < budget {
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(speaker);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adaptive::LoopBuffer;

    #[test]
    fn device_layouts_keep_frame_alignment_across_scratch_boundaries() {
        for channels in [1, 2, 6] {
            let mut source = LoopBuffer::from_stereo(vec![0.5, 1.0, -1.0], vec![0.0, -0.5, 0.75]);
            let frames = SCRATCH_FRAMES * 2 + 7;
            let mut data = vec![f32::NAN; frames * channels + channels - 1];
            let mut scratch = vec![0.0; if channels == 2 { 0 } else { 2 * SCRATCH_FRAMES }];
            fill_device(&mut source, &mut data, channels, &mut scratch);
            for (i, frame) in data.chunks_exact(channels).enumerate() {
                let (l, r) = [(0.5, 0.0), (1.0, -0.5), (-1.0, 0.75)][i % 3];
                if channels == 1 {
                    assert_eq!(frame[0], (l + r) * 0.5);
                } else {
                    assert_eq!(&frame[..2], &[l, r]);
                    assert!(frame[2..].iter().all(|&x| x == 0.0));
                }
            }
            assert!(data[frames * channels..].iter().all(|&x| x == 0.0));
        }
    }
}
