//! The DSP evaluator: stateful, block-by-block rendering of a graph. The
//! offline bounce and realtime streaming run the same `Src`/`Proc` kernels
//! in bounded blocks. Every value is a function of the absolute sample
//! index plus state that advances in order, so the bytes never depend on how
//! the timeline was cut. Each stochastic leaf owns its RNG. Tracks carry named
//! RNG streams, automation, offsets, sidechains and stereo bus/master chains.
//!
//! Whole-buffer stages — normalization, loop extraction, Haas/Wide stereo
//! treatment, the SoundFont sampler — only run in the bounce;
//! [`StreamGraph::blockers`] names each one that keeps a document from
//! streaming, and the runtime then plays the buffer-backed
//! [`crate::player::Player`] instead.

mod drive;
mod proc;
mod source;
mod tracks;
pub(crate) mod value;

#[cfg(test)]
pub(crate) mod tests;

use std::fmt;

use crate::dsl::{Node, Playback, SeqWave, SoundDoc, Stereo};
use crate::dsp::node_path;
use proc::{Proc, try_proc};
use source::{Src, try_src};
use tracks::{Capture, StreamTracks};
pub(crate) use tracks::{mix_offline, mix_stems};

/// Upper bound for process calls, including bounces. Mixer scratch scales
/// with the number of channels and graph nodes, independent of duration.
pub(crate) const CHUNK: usize = 256;
const UNITY_PITCH: [f32; CHUNK] = [1.0; CHUNK];

/// Envelopes and sequence timing always see the full document length.
#[derive(Clone, Copy)]
pub(crate) struct Ctx {
    pub(crate) sr: u32,
    pub(crate) n: usize,
    pub(crate) offline: bool,
    pub(crate) engine: u32,
}

/// An unvalidated document can carry any sample rate, and every delay line,
/// reverb and chorus buffer scales with it — a 30 s delay at `u32::MAX` Hz
/// would ask for 515 GB. The evaluator builds such a document at the
/// validation ceiling instead; validated documents never exceed it.
const MAX_BUILD_RATE: u32 = *crate::dsl::bounds::SAMPLE_RATE_HZ.end();

impl Ctx {
    /// Allow bounce-only nodes, including the SoundFont sampler.
    pub(crate) fn offline(sr: u32, n: usize, engine: u32) -> Self {
        Ctx {
            sr: sr.min(MAX_BUILD_RATE),
            n,
            engine,
            offline: true,
        }
    }

    /// Streaming in [`CHUNK`]-sized blocks; bounce-only nodes are refused.
    pub(crate) fn stream(sr: u32, n: usize, engine: u32) -> Self {
        Ctx {
            sr: sr.min(MAX_BUILD_RATE),
            n,
            engine,
            offline: false,
        }
    }

    pub(crate) fn srf(&self) -> f32 {
        self.sr as f32
    }
}

/// Evaluate `node` for `n` samples at `sr` — the raw graph,
/// with no output stage. `path` is the structural seed of the root (the
/// document seed, or a track's stream seed).
pub(crate) fn render_graph_offline(
    node: &Node,
    sr: u32,
    n: usize,
    path: u64,
    engine: u32,
) -> Vec<f32> {
    let ctx = Ctx::offline(sr, n, engine);
    let mut out = vec![0.0f32; n];
    // The bounce context builds every node; `None` would mean a variant the
    // walk does not know, which the exhaustive match in try_src rules out.
    if let Some(mut src) = try_src(node, &ctx, path) {
        for (i, block) in out.chunks_mut(CHUNK).enumerate() {
            src.process(block, i * CHUNK, &UNITY_PITCH[..block.len()]);
        }
    }
    out
}

/// Why a document can't stream — one entry per blocking feature, so an author
/// gets the reason and the fix instead of a silent fallback.
/// The `Display` text is the actionable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamBlocker {
    /// A `normalize` output stage is a whole-buffer op.
    Normalize,
    /// `loop` playback renders as its crossfaded loop body — a whole-buffer
    /// transform.
    LoopPlayback,
    /// A Haas/Wide stereo treatment is applied at write time, not in the graph.
    StereoTreatment,
    /// A nested `tracks` mixer is unsupported.
    NestedMixer,
    /// A `tracks` mixer's part — a track's graph, a bus's insert
    /// chain, or the master chain — can't stream. Wraps the node-level cause
    /// with where it lives, so the author knows which channel to fix.
    TracksPart {
        /// Where the cause lives: `track '<layer id>'`, `bus '<bus id>'`, or
        /// `the master chain`.
        part: String,
        /// The node-level blocker the part trips.
        cause: Box<StreamBlocker>,
    },
    /// The SoundFont sampler seq is an external stateful voice.
    Sampler,
}

impl fmt::Display for StreamBlocker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamBlocker::Normalize => write!(
                f,
                "the normalize output stage is a whole-buffer op — bake the level into the graph (a gain node) instead"
            ),
            StreamBlocker::LoopPlayback => write!(
                f,
                "loop playback renders as its crossfaded loop body — stream the one-shot and loop at the host (Player), or bounce the loop offline"
            ),
            StreamBlocker::StereoTreatment => write!(
                f,
                "a Haas/Wide stereo treatment is applied at write time, not in the graph — stream mono and widen at the host"
            ),
            StreamBlocker::NestedMixer => write!(
                f,
                "nested tracks mixers are unsupported; use tracks only at the document root"
            ),
            StreamBlocker::TracksPart { part, cause } => write!(f, "{part}: {cause}"),
            StreamBlocker::Sampler => write!(
                f,
                "the SoundFont sampler seq is an external stateful voice — bounce the part offline, or voice it with the built-in waves"
            ),
        }
    }
}

/// The node-level streaming blockers of one graph, pushed through `push` —
/// the per-node rules shared by the plain-document walk and the mixer's
/// per-part walk (which wraps each cause with its track/bus context).
fn node_blockers(node: &Node, push: &mut impl FnMut(StreamBlocker)) {
    match node {
        // A nested mixer (validation rejects it) can't stream either.
        Node::Tracks { .. } => push(StreamBlocker::NestedMixer),
        Node::Seq {
            wave: SeqWave::Sampler,
            ..
        } => push(StreamBlocker::Sampler),
        _ => {}
    }
}

/// A stateful, block-by-block renderer for a supported graph. A clone advances
/// independently from the same sample position and shares immutable sequencer audio.
#[derive(Clone)]
pub struct StreamGraph {
    root: Root,
    pos: usize,
    /// Live note-pitch scale (1.0 = as authored). Smoothed per-sample toward
    /// `pitch_target` so a note change / portamento never zippers or clicks.
    pitch: f32,
    /// Where `pitch` is gliding to.
    pitch_target: f32,
    /// Per-sample one-pole glide coefficient in `(0, 1]`; `1.0` snaps instantly.
    glide: f32,
    /// Instant pitch-wheel multiplier, applied on top of `pitch`. Kept separate
    /// so bending never cancels an in-progress glide (and vice versa). The
    /// oscillators see `pitch * bend`.
    bend: f32,
    /// The per-sample `pitch * bend` of the block in flight.
    pitch_buf: Vec<f32>,
    /// A mixer's stereo block, for the mono (mid) fill.
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

/// The streamed root: a plain mono graph, or a `tracks` mixer.
#[derive(Clone)]
enum Root {
    Mono(Src),
    Tracks(Box<StreamTracks>),
}

impl StreamGraph {
    /// Why `doc` can't stream — one entry per blocking feature (doc-level
    /// first, then nodes in walk order), empty when [`try_from_doc`](Self::try_from_doc)
    /// would succeed. The actionable companion to the silent `Option`: the
    /// Engine/StreamSource fallback path stays allocation-free, and authors
    /// get the reason and the fix. A `tracks` root streams natively
    /// when every part does, so its blockers name the failing part (track,
    /// bus, or master chain) with the node-level cause.
    pub fn blockers(doc: &SoundDoc) -> Vec<StreamBlocker> {
        let mut out = Vec::new();
        if doc.normalize.is_some() {
            out.push(StreamBlocker::Normalize);
        }
        if matches!(doc.playback, Playback::Loop { .. }) {
            out.push(StreamBlocker::LoopPlayback);
        }
        if !matches!(doc.stereo, Stereo::Mono) {
            out.push(StreamBlocker::StereoTreatment);
        }

        match &doc.root {
            Node::Tracks {
                tracks,
                master,
                buses,
            } => {
                // The mixer streams natively when every part does —
                // report the failing part with its context instead of the
                // blanket NestedMixer.
                for (ti, t) in tracks.iter().enumerate() {
                    let part = format!("track '{}'", t.layer_id(ti));
                    t.node.walk(&mut |node| {
                        node_blockers(node, &mut |cause| {
                            out.push(StreamBlocker::TracksPart {
                                part: part.clone(),
                                cause: Box::new(cause),
                            });
                        });
                    });
                }
                for m in master {
                    m.walk(&mut |node| {
                        node_blockers(node, &mut |cause| {
                            out.push(StreamBlocker::TracksPart {
                                part: "the master chain".to_string(),
                                cause: Box::new(cause),
                            });
                        });
                    });
                }
                for b in buses {
                    let part = format!("bus '{}'", b.id);
                    for fx in &b.effects {
                        fx.walk(&mut |node| {
                            node_blockers(node, &mut |cause| {
                                out.push(StreamBlocker::TracksPart {
                                    part: part.clone(),
                                    cause: Box::new(cause),
                                });
                            });
                        });
                    }
                }
            }
            _ => doc
                .root
                .walk(&mut |node| node_blockers(node, &mut |b| out.push(b))),
        }
        out.dedup();
        out
    }

    /// Build a streamer for `doc`, or `None` if the graph is outside the
    /// streamable subset — the caller then falls back to the buffer-backed
    /// [`crate::player::Player`]. [`blockers`](Self::blockers) says why.
    pub fn try_from_doc(doc: &SoundDoc) -> Option<Self> {
        if !Self::blockers(doc).is_empty() {
            return None;
        }
        let ctx = Ctx::stream(doc.sample_rate, doc.frame_count(), doc.engine);

        let root = match &doc.root {
            Node::Tracks {
                tracks,
                buses,
                master,
            } => Root::Tracks(Box::new(StreamTracks::build(
                tracks, buses, master, doc.seed, &ctx,
            )?)),
            node => Root::Mono(try_src(node, &ctx, doc.seed)?),
        };
        Some(StreamGraph {
            root,
            pos: 0,

            pitch: 1.0,
            pitch_target: 1.0,
            glide: 1.0,
            bend: 1.0,
            pitch_buf: vec![1.0; CHUNK],
            scratch_l: vec![0.0; CHUNK],
            scratch_r: vec![0.0; CHUNK],
        })
    }

    /// Advance the glide for the next `len` samples, writing the effective
    /// per-sample pitch into `pitch_buf[..len]`.
    fn glide_block(&mut self, len: usize) {
        for p in self.pitch_buf[..len].iter_mut() {
            self.pitch += (self.pitch_target - self.pitch) * self.glide;
            *p = self.pitch * self.bend;
        }
    }

    /// Fill `out` with the next block of mono samples, advancing graph state.
    /// At the default pitch (1.0, no glide) this is bit-identical to the offline
    /// render — the pitch multiplier only bites once a caller bends or glides.
    /// A `tracks` document fills its mid (`0.5 × (L + R)`, what
    /// [`crate::render::render_product`] hands mono consumers).
    pub fn fill(&mut self, out: &mut [f32]) {
        for chunk in out.chunks_mut(CHUNK) {
            let len = chunk.len();
            self.glide_block(len);
            let pitch = &self.pitch_buf[..len];
            match &mut self.root {
                Root::Mono(src) => src.process(chunk, self.pos, pitch),
                Root::Tracks(mix) => {
                    let (l, r) = (&mut self.scratch_l[..len], &mut self.scratch_r[..len]);
                    mix.process(l, r, self.pos, pitch, Capture::Live);
                    for ((o, a), b) in chunk.iter_mut().zip(l.iter()).zip(r.iter()) {
                        *o = 0.5 * (a + b);
                    }
                }
            }
            self.pos += len;
        }
    }

    /// Fill `left` / `right` with the next block of the stereo bus. A plain
    /// document is mono — both channels carry the same signal (exactly what
    /// [`crate::runtime::StreamSource`] duplicates today); a `tracks`
    /// document produces its real stereo image, bit-identical to the offline
    /// mixer's bus. The slice lengths must match.
    pub fn fill_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        assert_eq!(left.len(), right.len(), "stereo blocks must match");
        for (l, r) in left.chunks_mut(CHUNK).zip(right.chunks_mut(CHUNK)) {
            let len = l.len();
            self.glide_block(len);
            let pitch = &self.pitch_buf[..len];
            match &mut self.root {
                Root::Mono(src) => {
                    src.process(l, self.pos, pitch);
                    r.copy_from_slice(l);
                }
                Root::Tracks(mix) => mix.process(l, r, self.pos, pitch, Capture::Live),
            }
            self.pos += len;
        }
    }

    /// True when the streamed document renders a real stereo image (a
    /// `tracks` mixer) — `fill_stereo` then produces distinct
    /// channels, and the bounce's peak limit is measured over both.
    pub fn is_stereo(&self) -> bool {
        matches!(self.root, Root::Tracks(_))
    }

    /// Set the pitch scale instantly (1.0 = as built, 2.0 = an octave up).
    /// Cancels any in-progress glide.
    pub fn set_pitch(&mut self, scale: f32) {
        self.pitch = scale.max(0.0);
        self.pitch_target = self.pitch;
        self.glide = 1.0;
    }

    /// Glide the pitch scale toward `scale` with a per-sample one-pole `coeff` in
    /// `(0, 1]` (`1.0` = instant). The target moves immediately; the audible pitch
    /// eases toward it, so a note change or pitch-wheel move never clicks.
    pub fn glide_pitch(&mut self, scale: f32, coeff: f32) {
        self.pitch_target = scale.max(0.0);
        // clamp() passes NaN through, and a NaN glide would latch pitch to NaN
        // forever — fold it to an instant snap instead.
        self.glide = if coeff.is_nan() {
            1.0
        } else {
            coeff.clamp(f32::MIN_POSITIVE, 1.0)
        };
    }

    /// The note-pitch scale currently sounding (mid-glide, this trails the
    /// target). Excludes the bend multiplier.
    pub fn pitch(&self) -> f32 {
        self.pitch
    }

    /// Set the instant pitch-wheel multiplier (1.0 = centered), applied on top of
    /// the note pitch. Independent of glide, so a bend mid-portamento leaves the
    /// glide running.
    pub fn set_bend(&mut self, mul: f32) {
        self.bend = mul.max(0.0);
    }

    /// Sweep every filter's cutoff live — a brightness control. `scale`
    /// multiplies each biquad's cutoff (1.0 = as built); coefficients are
    /// recomputed in place, preserving state, so the sweep never clicks.
    /// Bit-identical to the built graph at `scale == 1.0`.
    pub fn set_cutoff(&mut self, scale: f32) {
        let scale = scale.max(0.01);
        match &mut self.root {
            Root::Mono(src) => src.set_cutoff(scale),
            Root::Tracks(mix) => mix.set_cutoff(scale),
        }
    }
}

/// A stateful chain of effect processors applied to a signal block by block,
/// carrying delay lines / filter state across blocks. Used for a shared bus
/// (e.g. an instrument's master reverb/delay, so a tail is one shared
/// instance rather than one per voice).
#[derive(Clone)]
pub struct EffectChain {
    procs: Vec<Proc>,
    pos: usize,
}

impl EffectChain {
    /// Build an effect chain at `sr`; returns None for a non-streamable node.
    pub fn try_new(nodes: &[Node], sr: u32) -> Option<Self> {
        Self::build(nodes, sr, 0, crate::dsl::ENGINE_VERSION)
    }

    /// A left/right pair of the chain: identical coefficients, independent
    /// state, and a reverb gets the 0/23 decorrelated-tails spread the
    /// document mixer gives its buses — so a bus sounds the same live and
    /// bounced.
    pub fn stereo(nodes: &[Node], sr: u32) -> Option<(Self, Self)> {
        Self::stereo_for_engine(nodes, sr, crate::dsl::ENGINE_VERSION)
    }

    fn stereo_for_engine(nodes: &[Node], sr: u32, engine: u32) -> Option<(Self, Self)> {
        Some((
            Self::build(nodes, sr, 0, engine)?,
            Self::build(nodes, sr, 23, engine)?,
        ))
    }

    fn build(nodes: &[Node], sr: u32, spread: usize, engine: u32) -> Option<Self> {
        let ctx = Ctx::stream(sr, sr as usize, engine);
        let procs = nodes
            .iter()
            .enumerate()
            .map(|(i, node)| match node {
                Node::Reverb { room, mix } => Some(proc::reverb_proc(*room, *mix, sr, spread)),
                _ => try_proc(node, &ctx, node_path(0, i)),
            })
            .collect::<Option<_>>()?;
        Some(EffectChain { procs, pos: 0 })
    }

    /// Sweep every filter's cutoff live (see [`StreamGraph::set_cutoff`]).
    pub(crate) fn set_cutoff(&mut self, scale: f32) {
        for p in self.procs.iter_mut() {
            p.set_cutoff(scale);
        }
    }

    /// Process a mono block in place.
    pub fn process(&mut self, block: &mut [f32]) {
        for chunk in block.chunks_mut(CHUNK) {
            for p in self.procs.iter_mut() {
                p.process(chunk, self.pos);
            }
            self.pos += chunk.len();
        }
    }
}
