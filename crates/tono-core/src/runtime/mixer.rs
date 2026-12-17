//! The routing [`Mixer`]: input/FX buses with insert chains, faders, and
//! post-fader sends over any set of [`AudioSource`]s.

use super::SCRATCH_FRAMES;
use super::handle::{ScopedId, new_owner};
use super::source::AudioSource;
use crate::dsl::Node;
use crate::streaming::EffectChain;

/// Handle to a source in the [`Mixer`] that added it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SourceId(ScopedId<u64>);

/// Blanket-implemented for every source, so a [`Mixer`] can hand back a typed
/// `&mut` to a source it owns without forcing `Any` onto the public
/// [`AudioSource`] trait (every plain `fill`-only adapter stays unencumbered).
trait AnySource: AudioSource + std::any::Any {}
impl<T: AudioSource + 'static> AnySource for T {}

struct MixedSource {
    id: SourceId,
    source: Box<dyn AnySource + Send>,
    gain: f32,
    /// The bus this source feeds ([`BusId::MASTER`] by default).
    bus: usize,
}

/// Handle to a bus in a [`Mixer`] — an input group or an FX/return bus. The
/// master bus is always [`BusId::MASTER`]. Other handles belong to the mixer
/// that created them and are stable for its lifetime.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct BusId(ScopedId<usize>);

impl BusId {
    /// The always-present master bus. Every source, dry bus output, and FX
    /// return sums here, and the master insert chain is the final stage.
    pub const MASTER: BusId = BusId(ScopedId::new(0, 0));
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BusKind {
    Master,
    Input,
    /// Index of the return accumulator allocated when this bus was added.
    Fx(usize),
}

/// Why a [`Mixer`] bus operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MixerError {
    /// An effect node is outside the real-time-streamable subset.
    NotStreamable,
    /// The bus handle names no live bus (foreign or stale).
    UnknownBus,
}

impl std::fmt::Display for MixerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MixerError::NotStreamable => {
                write!(f, "effect chain contains a non-streamable node")
            }
            MixerError::UnknownBus => {
                write!(f, "unknown bus (foreign or stale BusId)")
            }
        }
    }
}

impl std::error::Error for MixerError {}

/// One bus: a summing point with an optional insert chain, a fader, post-fader
/// sends to FX buses, and a dry level into master.
struct Bus {
    name: String,
    kind: BusKind,
    gain: f32,
    /// A stereo insert chain (identical coefficients, independent L/R state,
    /// the document mixer's reverb spread).
    inserts: Option<(EffectChain, EffectChain)>,
    /// Post-fader sends as `(return accumulator index, level)`.
    sends: Vec<(usize, f32)>,
}

/// A routing stereo mixer of audio sources — instruments, the SFX [`Engine`](super::Engine),
/// [`StreamSource`](super::StreamSource)s. Each source feeds a **bus**; buses carry live insert
/// chains (reverb / EQ / compressor / …) and post-fader **sends** into shared
/// FX/return buses, all summing through a **master** insert chain. It is itself
/// an [`AudioSource`], so it feeds one output callback (or nests).
///
/// With no buses or effects created, every source sits on the master bus at unity
/// and the output is a plain additive sum — byte-identical to a bare mixer. Live
/// effects need a sample rate: build with [`Mixer::new`].
/// ```
/// use tono_core::prelude::*;
/// use tono_core::dsl::Node;
///
/// let mut mixer = Mixer::new(48_000);
/// let sfx = mixer.bus("sfx");
///
/// let mut engine = Engine::new(48_000);
/// let drone = engine.load(&SoundDoc::new("drone", Node::Sine { freq: 110.0.into() }));
/// engine.play_looping(drone);
/// mixer.add_to(sfx, engine);             // the engine feeds the sfx bus
/// mixer.set_bus_gain(sfx, 0.8);          // a live fader
///
/// let mut out = vec![0.0f32; 512];
/// mixer.fill(&mut out);                  // one callback serves the whole desk
/// assert!(out.iter().any(|s| s.abs() > 0.0));
/// ```
pub struct Mixer {
    owner: usize,
    sources: Vec<MixedSource>,
    /// `buses[0]` is always the master bus.
    buses: Vec<Bus>,
    next_id: u64,
    sample_rate: u32,
    // Fixed scratch shared across all sources and input buses.
    scratch: Vec<f32>,
    master_l: Vec<f32>,
    master_r: Vec<f32>,
    bus_l: Vec<f32>,
    bus_r: Vec<f32>,
    /// One planar accumulator per FX return.
    fx_in: Vec<(Vec<f32>, Vec<f32>)>,
}

impl Mixer {
    /// An empty mixer whose bus effects run at `sample_rate`.
    pub fn new(sample_rate: u32) -> Self {
        let master = Bus {
            name: "master".into(),
            kind: BusKind::Master,
            gain: 1.0,
            inserts: None,
            sends: Vec::new(),
        };
        Mixer {
            owner: new_owner(),
            sources: Vec::new(),
            buses: vec![master],
            next_id: 1,
            sample_rate,
            scratch: vec![0.0; SCRATCH_FRAMES * 2],
            master_l: vec![0.0; SCRATCH_FRAMES],
            master_r: vec![0.0; SCRATCH_FRAMES],
            bus_l: vec![0.0; SCRATCH_FRAMES],
            bus_r: vec![0.0; SCRATCH_FRAMES],
            fx_in: Vec::new(),
        }
    }

    /// Add a source to the master bus at unity gain; returns its handle.
    pub fn add(&mut self, source: impl AudioSource + Send + 'static) -> SourceId {
        self.add_to(BusId::MASTER, source)
    }

    /// Add a source to a specific bus at unity gain; returns its handle. An
    /// unknown bus falls back to master.
    pub fn add_to(&mut self, bus: BusId, source: impl AudioSource + Send + 'static) -> SourceId {
        let bus = self.bus_index(bus).unwrap_or(0);
        let id = SourceId(ScopedId::new(self.owner, self.next_id));
        self.next_id += 1;
        self.sources.push(MixedSource {
            id,
            source: Box::new(source),
            gain: 1.0,
            bus,
        });
        id
    }

    /// Create an input bus (sources → inserts → master, with optional sends).
    pub fn bus(&mut self, name: impl Into<String>) -> BusId {
        self.push_bus(name.into(), BusKind::Input, None)
    }

    /// Create an FX return for sends and sources routed directly to the bus.
    /// Returns [`MixerError`] if the effects cannot stream.
    pub fn fx_bus(
        &mut self,
        name: impl Into<String>,
        effects: Vec<Node>,
    ) -> Result<BusId, MixerError> {
        let inserts = self.build_chain(&effects)?;
        let slot = self.fx_in.len();
        self.fx_in
            .push((vec![0.0; SCRATCH_FRAMES], vec![0.0; SCRATCH_FRAMES]));
        Ok(self.push_bus(name.into(), BusKind::Fx(slot), inserts))
    }

    fn push_bus(
        &mut self,
        name: String,
        kind: BusKind,
        inserts: Option<(EffectChain, EffectChain)>,
    ) -> BusId {
        // Buses are only ever pushed, so the slot stays valid for this mixer.
        let id = self.buses.len();
        self.buses.push(Bus {
            name,
            kind,
            gain: 1.0,
            inserts,
            sends: Vec::new(),
        });
        BusId(ScopedId::new(self.owner, id))
    }

    // Buses live for the mixer's lifetime, so an owned slot stays valid.
    fn bus_index(&self, bus: BusId) -> Option<usize> {
        if bus == BusId::MASTER {
            Some(0)
        } else {
            bus.0.slot_in(self.owner)
        }
    }

    /// Look up a bus by name.
    pub fn bus_named(&self, name: &str) -> Option<BusId> {
        self.buses.iter().position(|b| b.name == name).map(|i| {
            if i == 0 {
                BusId::MASTER
            } else {
                BusId(ScopedId::new(self.owner, i))
            }
        })
    }

    /// Set (or clear, with an empty list) a bus's insert chain. Works on any bus,
    /// including master. Returns [`MixerError::UnknownBus`] for a foreign/stale
    /// handle (it used to build the chain and silently discard it).
    pub fn set_bus_effects(&mut self, bus: BusId, effects: Vec<Node>) -> Result<(), MixerError> {
        let index = self.bus_index(bus).ok_or(MixerError::UnknownBus)?;
        self.buses[index].inserts = self.build_chain(&effects)?;
        Ok(())
    }

    /// Set the master insert chain (a convenience for `set_bus_effects(MASTER, …)`).
    pub fn master_effects(&mut self, effects: Vec<Node>) -> Result<(), MixerError> {
        self.set_bus_effects(BusId::MASTER, effects)
    }

    /// Set a post-fader send from an input bus into an FX bus. A no-op unless
    /// `from` is an input bus and `to_fx` is an FX bus.
    pub fn set_send(&mut self, from: BusId, to_fx: BusId, level: f32) {
        let (Some(from), Some(to_fx)) = (self.bus_index(from), self.bus_index(to_fx)) else {
            return;
        };
        let BusKind::Fx(slot) = self.buses[to_fx].kind else {
            return;
        };
        if self.buses[from].kind != BusKind::Input {
            return;
        }
        let level = level.max(0.0);
        let bus = &mut self.buses[from];
        if let Some(s) = bus.sends.iter_mut().find(|s| s.0 == slot) {
            s.1 = level;
        } else {
            bus.sends.push((slot, level));
        }
    }

    /// Set a bus fader (0 = silent). Applies to the bus's dry output and its sends.
    pub fn set_bus_gain(&mut self, bus: BusId, gain: f32) {
        if let Some(index) = self.bus_index(bus) {
            self.buses[index].gain = gain.max(0.0);
        }
    }

    /// Build a paired L/R insert chain from effect nodes (empty → `None`).
    fn build_chain(
        &self,
        effects: &[Node],
    ) -> Result<Option<(EffectChain, EffectChain)>, MixerError> {
        if effects.is_empty() {
            return Ok(None);
        }
        EffectChain::stereo(effects, self.sample_rate)
            .map(Some)
            .ok_or(MixerError::NotStreamable)
    }

    /// Set a source's gain (no-op for an unknown handle).
    pub fn set_gain(&mut self, id: SourceId, gain: f32) {
        if let Some(s) = self.sources.iter_mut().find(|s| s.id == id) {
            s.gain = gain.max(0.0);
        }
    }

    /// Mutable access to an added source, downcast to its concrete type — e.g. to
    /// call [`Instrument::note_on`](crate::instrument::Instrument::note_on).
    pub fn get_mut<T: AudioSource + 'static>(&mut self, id: SourceId) -> Option<&mut T> {
        let s = self.sources.iter_mut().find(|s| s.id == id)?;
        let any: &mut dyn std::any::Any = s.source.as_mut();
        any.downcast_mut::<T>()
    }

    /// Remove a source.
    pub fn remove(&mut self, id: SourceId) {
        self.sources.retain(|s| s.id != id);
    }

    /// Number of sources in the mix.
    pub fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// Whether `id` still refers to a source in the mix.
    pub fn contains(&self, id: SourceId) -> bool {
        self.sources.iter().any(|s| s.id == id)
    }

    /// Mix one scratch-sized span. Preserve declaration order within each
    /// summing point, including sends before wet-only sources on a return.
    fn mix_block(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        let scr = &mut self.scratch[..out.len()];
        let mut add_sources = |index: usize, left: &mut [f32], right: &mut [f32]| {
            for s in self.sources.iter_mut().filter(|s| s.bus == index) {
                s.source.fill(scr);
                for f in 0..frames {
                    left[f] += scr[2 * f] * s.gain;
                    right[f] += scr[2 * f + 1] * s.gain;
                }
            }
        };
        let master_l = &mut self.master_l[..frames];
        let master_r = &mut self.master_r[..frames];
        master_l.fill(0.0);
        master_r.fill(0.0);
        add_sources(0, master_l, master_r);
        for (l, r) in &mut self.fx_in {
            l[..frames].fill(0.0);
            r[..frames].fill(0.0);
        }

        let bus_l = &mut self.bus_l[..frames];
        let bus_r = &mut self.bus_r[..frames];
        for (i, bus) in self.buses.iter_mut().enumerate() {
            if bus.kind != BusKind::Input {
                continue;
            }
            bus_l.fill(0.0);
            bus_r.fill(0.0);
            add_sources(i, bus_l, bus_r);
            bus.process(bus_l, bus_r);
            for f in 0..frames {
                master_l[f] += bus_l[f] * bus.gain;
                master_r[f] += bus_r[f] * bus.gain;
            }
            for &(slot, level) in &bus.sends {
                let gain = bus.gain * level;
                let (l, r) = &mut self.fx_in[slot];
                for f in 0..frames {
                    l[f] += bus_l[f] * gain;
                    r[f] += bus_r[f] * gain;
                }
            }
        }

        for (i, bus) in self.buses.iter_mut().enumerate() {
            let BusKind::Fx(slot) = bus.kind else {
                continue;
            };
            let (l, r) = &mut self.fx_in[slot];
            let (l, r) = (&mut l[..frames], &mut r[..frames]);
            add_sources(i, l, r);
            bus.process(l, r);
            for f in 0..frames {
                master_l[f] += l[f] * bus.gain;
                master_r[f] += r[f] * bus.gain;
            }
        }

        let master = &mut self.buses[0];
        master.process(master_l, master_r);
        for f in 0..frames {
            out[2 * f] = master_l[f] * master.gain;
            out[2 * f + 1] = master_r[f] * master.gain;
        }
    }
}

impl Bus {
    fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        if let Some((l, r)) = &mut self.inserts {
            l.process(left);
            r.process(right);
        }
    }
}

impl AudioSource for Mixer {
    fn fill(&mut self, out: &mut [f32]) -> usize {
        let out = super::whole_frames(out);
        for block in out.chunks_mut(SCRATCH_FRAMES * 2) {
            self.mix_block(block);
        }
        out.len() / 2
    }

    /// Rewind every source so a transport restart replays the mix from the top.
    /// Bus insert/send state (reverb tails, delay lines) is left ringing.
    fn reset(&mut self) {
        for s in self.sources.iter_mut() {
            s.source.reset();
        }
    }
}
