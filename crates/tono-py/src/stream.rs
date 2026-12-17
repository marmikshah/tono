//! The owned-stream live API: a real-time [`Engine`] that owns a cpal output
//! stream and a render thread, driven live from Python.
//!
//! Threading (the seam that keeps the audio thread GIL-free):
//!
//! * The **audio thread** owns the cpal stream; its callback holds a [`Renderer`](tono_core::runtime::Renderer)
//!   and drains the wait-free sample ring — no lock, no Python, no allocation.
//! * A **pump thread** (pure Rust) locks the shared [`Pump`](tono_core::runtime::Pump) and renders blocks
//!   into the ring, keeping the audio thread fed.
//! * **Python control** (`note_on`, `set_param`, `set_intensity`, `trigger`)
//!   locks the *same* `Pump` only briefly to mutate a source via
//!   `Mixer::get_mut`. It shares that lock with the pump thread — never with the
//!   audio thread.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

use tono_core::adaptive::{AdaptiveMusic as CoreAdaptive, LoopBuffer, Stinger};
use tono_core::drumkit::DrumKit as CoreDrumKit;
use tono_core::dsl::SoundDoc;
use tono_core::instrument::{Instrument as CoreInstrument, Note};
use tono_core::patch::Patch as CorePatch;
use tono_core::presets;
use tono_core::runtime::{Engine as CoreEngine, Mixer, PatchId, SourceId, Spawn, spsc};

use crate::output::{OutputThreads, lock, queue_size};
type Shared = crate::output::Shared<Mixer>;

/// Coerce a Python note argument — an `int` (MIDI 0..=127) or a name string
/// (`"C4"`, `"F#3"`, `"midi:60"`) — into a [`Note`].
fn to_note(note: &Bound<'_, PyAny>) -> PyResult<Note> {
    if let Ok(midi) = note.extract::<i64>() {
        if (0..=127).contains(&midi) {
            return Ok(Note::from(midi as u8));
        }
        return Err(PyValueError::new_err("MIDI note out of range 0..=127"));
    }
    if let Ok(name) = note.extract::<String>() {
        return Note::parse(&name)
            .ok_or_else(|| PyValueError::new_err(format!("unrecognized note name: {name:?}")));
    }
    Err(PyValueError::new_err(
        "note must be an int (MIDI) or a string like \"C4\"",
    ))
}

/// Parse a `SoundDoc` from JSON and stamp it with the engine's sample rate, so a
/// looped stem or stinger plays at the right pitch regardless of the rate baked
/// into its JSON.
pub(crate) fn parse_doc(json: &str, sample_rate: u32) -> PyResult<SoundDoc> {
    let mut doc: SoundDoc =
        serde_json::from_str(json).map_err(|e| PyValueError::new_err(e.to_string()))?;
    doc.sample_rate = sample_rate;
    doc.validate()
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    // validate() is filesystem-free (the core is pure); the loader owns the
    // existence check so a missing SoundFont still fails loud at load time.
    for sf2 in doc.sf2_paths() {
        if !std::path::Path::new(sf2).exists() {
            return Err(PyValueError::new_err(format!(
                "seq.sf2: no such file '{sf2}'"
            )));
        }
    }
    Ok(doc)
}

/// The native output device's default sample rate.
fn device_sample_rate() -> PyResult<u32> {
    tono_core::speaker::device_sample_rate().map_err(|e| PyRuntimeError::new_err(e.to_string()))
}

/// A live audio engine that owns an output stream. Load instruments, a drum kit,
/// SFX patches, and an adaptive-music bed, then drive them from the game loop.
#[pyclass(module = "tono")]
struct Engine {
    shared: Shared,
    /// The shared SFX sub-engine inside the mix — patch triggers play here.
    sfx: SourceId,
    sample_rate: u32,
    ring_frames: usize,
    _output: OutputThreads,
}

#[pymethods]
impl Engine {
    /// Open an engine on the default output device. `sample_rate` defaults to the
    /// device's native rate.
    #[new]
    #[pyo3(signature = (sample_rate=None, *, ring_frames=None))]
    fn new(sample_rate: Option<u32>, ring_frames: Option<i64>) -> PyResult<Self> {
        let ring_frames = queue_size(ring_frames)?;
        let sample_rate = match sample_rate {
            // The same range SoundDoc::validate enforces — a 0 Hz engine only
            // produces NaN/silence later.
            Some(sr) if !(8_000..=192_000).contains(&sr) => {
                return Err(PyValueError::new_err(format!(
                    "sample_rate must be in [8000, 192000] Hz, got {sr}"
                )));
            }
            Some(sr) => sr,
            None => device_sample_rate()?,
        };

        let mut mixer = Mixer::new(sample_rate);
        let sfx = mixer.add(CoreEngine::new(sample_rate));
        let (pump, renderer) = spsc(mixer, ring_frames);
        let shared: Shared = Arc::new(Mutex::new(pump));
        let output = OutputThreads::start(shared.clone(), renderer, sample_rate, ring_frames)?;
        Ok(Engine {
            shared,
            sfx,
            sample_rate,
            ring_frames,
            _output: output,
        })
    }

    /// The engine's sample rate (Hz).
    #[getter]
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Capacity of the live stereo queue. Defaults to 4096 frames.
    #[getter]
    fn ring_frames(&self) -> usize {
        self.ring_frames
    }

    /// Frames ready for the output device. Excludes device-side latency.
    #[getter]
    fn buffered_frames(&self) -> usize {
        lock(&self.shared).buffered_frames()
    }

    /// Total frames replaced with silence because the queue was empty.
    #[getter]
    fn underrun_frames(&self) -> usize {
        lock(&self.shared).underrun_frames()
    }

    /// Add a factory-preset instrument to the mix (e.g. `"warm_lead"`,
    /// `"sub_bass"`, `"fm_tine"`). See [`presets`] for the full list.
    fn instrument(&self, name: &str) -> PyResult<Instrument> {
        let design = presets::preset(name)
            .ok_or_else(|| PyValueError::new_err(format!("unknown instrument preset: {name}")))?;
        let inst = CoreInstrument::new(design, self.sample_rate)
            .map_err(|e| PyValueError::new_err(format!("{e:?}")))?;
        let id = lock(&self.shared).add(inst);
        Ok(Instrument {
            shared: self.shared.clone(),
            id,
        })
    }

    /// Add a General MIDI drum kit to the mix.
    fn drumkit(&self) -> DrumKit {
        let kit = CoreDrumKit::general_midi(self.sample_rate);
        let id = lock(&self.shared).add(kit);
        DrumKit {
            shared: self.shared.clone(),
            id,
        }
    }

    /// Add an adaptive-music bed to the mix.
    fn adaptive(&self) -> AdaptiveMusic {
        let music = CoreAdaptive::new(self.sample_rate);
        let id = lock(&self.shared).add(music);
        AdaptiveMusic {
            shared: self.shared.clone(),
            id,
            sample_rate: self.sample_rate,
        }
    }

    /// Load a zero-asset SFX patch (JSON). The returned handle triggers one-shot
    /// instances on the shared SFX engine, with per-trigger named parameters.
    fn load_patch(&self, json: &str) -> PyResult<PatchVoice> {
        let patch: CorePatch =
            serde_json::from_str(json).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let mut guard = lock(&self.shared);
        let engine = guard
            .get_mut::<CoreEngine>(self.sfx)
            .ok_or_else(|| PyRuntimeError::new_err("SFX engine missing from the mix"))?;
        let id = engine.load_patch(&patch);
        Ok(PatchVoice {
            shared: self.shared.clone(),
            sfx: self.sfx,
            patch: id,
        })
    }
}

/// A playable instrument voice in the mix.
#[pyclass(module = "tono")]
struct Instrument {
    shared: Shared,
    id: SourceId,
}

#[pymethods]
impl Instrument {
    /// Strike a note (MIDI int or name). `velocity` is 0..1.
    #[pyo3(signature = (note, velocity=1.0))]
    fn note_on(&self, note: &Bound<'_, PyAny>, velocity: f32) -> PyResult<()> {
        let note = to_note(note)?;
        if let Some(inst) = lock(&self.shared).get_mut::<CoreInstrument>(self.id) {
            inst.note_on(note, velocity);
        }
        Ok(())
    }

    /// Release a held note.
    fn note_off(&self, note: &Bound<'_, PyAny>) -> PyResult<()> {
        let note = to_note(note)?;
        if let Some(inst) = lock(&self.shared).get_mut::<CoreInstrument>(self.id) {
            inst.note_off(note);
        }
        Ok(())
    }

    /// Set a named patch parameter live. Returns whether the parameter exists.
    fn set_param(&self, name: &str, value: f32) -> bool {
        lock(&self.shared)
            .get_mut::<CoreInstrument>(self.id)
            .map(|inst| inst.set_param(name, value))
            .unwrap_or(false)
    }

    /// Release every sounding voice.
    fn all_notes_off(&self) {
        if let Some(inst) = lock(&self.shared).get_mut::<CoreInstrument>(self.id) {
            inst.all_notes_off();
        }
    }
}

/// A General MIDI drum kit in the mix.
#[pyclass(module = "tono")]
struct DrumKit {
    shared: Shared,
    id: SourceId,
}

#[pymethods]
impl DrumKit {
    /// Strike the drum mapped to `note` (MIDI int or name). `velocity` is 0..1.
    #[pyo3(signature = (note, velocity=1.0))]
    fn note_on(&self, note: &Bound<'_, PyAny>, velocity: f32) -> PyResult<()> {
        let note = to_note(note)?;
        if let Some(kit) = lock(&self.shared).get_mut::<CoreDrumKit>(self.id) {
            kit.note_on(note, velocity);
        }
        Ok(())
    }
}

/// An adaptive-music bed: intensity-driven stems plus one-shot stingers.
#[pyclass(module = "tono")]
struct AdaptiveMusic {
    shared: Shared,
    id: SourceId,
    sample_rate: u32,
}

#[pymethods]
impl AdaptiveMusic {
    /// Add a looping stem (SoundDoc JSON) that fades in once intensity reaches
    /// `fade_in_at` (`0.0` = always on).
    #[pyo3(signature = (doc_json, fade_in_at=0.0))]
    fn add_layer(&self, doc_json: &str, fade_in_at: f32) -> PyResult<()> {
        let doc = parse_doc(doc_json, self.sample_rate)?;
        let layer = LoopBuffer::from_doc(&doc);
        if let Some(music) = lock(&self.shared).get_mut::<CoreAdaptive>(self.id) {
            music.add_layer(layer, fade_in_at);
        }
        Ok(())
    }

    /// Set the intensity, 0..1 — stems cross-fade toward their new levels.
    fn set_intensity(&self, x: f32) {
        if let Some(music) = lock(&self.shared).get_mut::<CoreAdaptive>(self.id) {
            music.set_intensity(x);
        }
    }

    /// Fire a one-shot stinger (SoundDoc JSON) over the bed.
    fn stinger(&self, py: Python<'_>, doc_json: &str) -> PyResult<()> {
        let doc = parse_doc(doc_json, self.sample_rate)?;
        let stinger = py.detach(|| Stinger::render(&doc, self.sample_rate));
        if let Some(music) = lock(&self.shared).get_mut::<CoreAdaptive>(self.id) {
            music.play_stinger(&stinger);
        }
        Ok(())
    }
}

/// A loaded SFX patch: trigger one-shot instances with per-trigger parameters.
#[pyclass(module = "tono")]
struct PatchVoice {
    shared: Shared,
    sfx: SourceId,
    patch: PatchId,
}

#[pymethods]
impl PatchVoice {
    /// Play a one-shot instance. Named keyword arguments set patch parameters for
    /// this trigger (unknown names are ignored); omitted parameters keep their
    /// defaults.
    #[pyo3(signature = (**params))]
    fn trigger(&self, py: Python<'_>, params: Option<BTreeMap<String, f32>>) -> PyResult<()> {
        let values = params.unwrap_or_default();
        let voice = lock(&self.shared)
            .get_mut::<CoreEngine>(self.sfx)
            .and_then(|engine| engine.prepare_with_params(self.patch, &values));
        let Some(mut voice) = voice else {
            return Ok(());
        };
        py.detach(|| voice.render());
        if let Some(engine) = lock(&self.shared).get_mut::<CoreEngine>(self.sfx) {
            engine.spawn_prepared(voice, Spawn::default());
        }
        Ok(())
    }
}

/// Register the live-stream classes on the module.
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Engine>()?;
    m.add_class::<Instrument>()?;
    m.add_class::<DrumKit>()?;
    m.add_class::<AdaptiveMusic>()?;
    m.add_class::<PatchVoice>()?;
    Ok(())
}
