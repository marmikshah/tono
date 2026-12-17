//! The `tracks` mixer, block by block. Per block, in stages that keep every
//! per-sample value a function of the absolute bus position plus state that
//! advances in order, so a bounce and a stream produce the same bytes
//! at any host block size:
//!
//! 1. Each track's graph is evaluated for its local samples `p - at` (a
//!    track contributes nothing before its `at`, and its graph is not
//!    stepped). Each track has an id-keyed RNG stream. A muted track draws
//!    nothing and its graph is never built.
//! 2. Each sidechain follower's duck envelope advances, driven by its
//!    source's positioned post-fader signal (raw × gain fader, pre-pan).
//! 3. Each track's post-fader contribution pans onto its destination (the
//!    master bus or its named bus) plus a scaled copy per send, in track
//!    declaration order. The bounce captures per-layer stats or stems here.
//! 4. Each bus's insert chain processes its block per channel (a reverb gets
//!    the 0/23 decorrelated-tails spread), then the return fader lands on the
//!    master bus, in bus declaration order.
//! 5. The master chain processes the block.
//!
//! The final `peak_limit` stays outside the graph (a whole-buffer gain): the
//! bounce applies it in the output stage and the runtime's `StreamSource`
//! probe measures and bakes it.

use super::source::{Src, try_src};
use super::{CHUNK, Ctx, EffectChain, UNITY_PITCH};
use crate::dsl::{AutoTarget, Bus, Node, SoundDoc, Track};
use crate::dsp::layer_stream_key;
use crate::render::{
    LaneCursor, LayerStats, Stem, TracksRender, pan_gains, track_native_stereo, track_stream_seed,
};

/// What a mixer channel plays.
#[derive(Clone)]
enum Voice {
    /// A muted track contributes exact silence.
    Muted,
    Mono(Src),
    /// A native-stereo (SoundFont sampler) track, pre-rendered for the bounce.
    Stereo(Vec<f32>, Vec<f32>),
}

/// One mixer channel's state.
#[derive(Clone)]
struct TrackStream {
    voice: Voice,
    /// The `at` start offset, in samples.
    off: usize,
    /// The static equal-power gains, precomputed once — the constant fast
    /// path when no lane drives the fader or the pan.
    constant: (f32, f32),
    gain: f32,
    pan: f32,
    /// Automation cursors over the bus timeline; `None` ⇒ the static value.
    gain_lane: Option<LaneCursor>,
    pan_lane: Option<LaneCursor>,
    /// Main-output destination: `None` = the master bus, `Some(bi)` = bus
    /// `bi`. A dangling `bus` id resolves to the master.
    dest: Option<usize>,
    /// Resolved post-fader sends `(bus index, amount)`; dangling sends are
    /// dropped at build.
    sends: Vec<(usize, f32)>,
}

/// A resolved sidechain link: one follower's duck envelope, driven by the
/// source track's positioned post-fader signal through an attack/release
/// follower.
#[derive(Clone)]
struct DuckLink {
    follower: usize,
    source: usize,
    source_gain: f32,
    gain_lane: Option<LaneCursor>,
    env: f32,
    at: f32,
    rt: f32,
    amount: f32,
}

/// A stereo insert chain (a bus's inserts or the master chain): every
/// processor runs as a per-channel pair, and a reverb gets the 0/23
/// decorrelated-tails spread.
#[derive(Clone)]
struct StereoChain(EffectChain, EffectChain);

impl StereoChain {
    fn build(nodes: &[Node], ctx: &Ctx) -> Option<Self> {
        let (l, r) = EffectChain::stereo_for_engine(nodes, ctx.sr, ctx.engine)?;
        Some(StereoChain(l, r))
    }

    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        self.0.process(l);
        self.1.process(r);
    }

    fn set_cutoff(&mut self, scale: f32) {
        self.0.set_cutoff(scale);
        self.1.set_cutoff(scale);
    }
}

/// One mix bus: its insert chain and the return fader.
#[derive(Clone)]
struct BusStream {
    chain: StereoChain,
    gain: f32,
}

/// Per-layer contribution accumulators (post fader/pan/offset/duck, pre
/// bus/master), measured over the whole timeline.
#[derive(Clone, Copy, Default)]
pub(super) struct LayerAcc {
    peak: f32,
    energy: f64,
}

/// Optional output borrowed for one block. The live mixer never owns
/// offline measurements, stem metadata or full-length output planes.
pub(super) enum Capture<'a> {
    Live,
    Levels(&'a mut [LayerAcc]),
    Stems {
        tracks: &'a mut [Stem],
        buses: &'a mut [Stem],
    },
}

/// The `tracks` mixer — see the module docs for the pipeline.
#[derive(Clone)]
pub(crate) struct StreamTracks {
    tracks: Vec<TrackStream>,
    links: Vec<DuckLink>,
    buses: Vec<BusStream>,
    master: StereoChain,
    /// Per-track raw block and duck multipliers for the block in flight.
    xs: Vec<Vec<f32>>,
    ducks: Vec<Vec<f32>>,
    /// Per-bus input block (this block's routed + sent sum), left and right.
    bus_l: Vec<Vec<f32>>,
    bus_r: Vec<Vec<f32>>,
    sr: u32,
}

impl StreamTracks {
    /// Resolve routing once. A stem export passes an empty master chain.
    pub(super) fn build(
        tracks: &[Track],
        buses: &[Bus],
        master: &[Node],
        seed: u64,
        ctx: &Ctx,
    ) -> Option<Self> {
        let sr = ctx.sr;
        let n = ctx.n;

        let bus_index = |id: &str| buses.iter().position(|b| b.id == id);
        let mut out_tracks = Vec::with_capacity(tracks.len());
        let mut links = Vec::new();
        for (ti, t) in tracks.iter().enumerate() {
            let layer_id = t.layer_id(ti);
            let base = track_stream_seed(seed, layer_stream_key(&layer_id));
            let off = ((t.at.max(0.0) * sr as f32).round() as usize).min(n);
            let voice = if t.mute {
                Voice::Muted
            } else if let Some((l, r)) = ctx
                .offline
                .then(|| track_native_stereo(&t.node, n, sr))
                .flatten()
            {
                Voice::Stereo(l, r)
            } else {
                Voice::Mono(try_src(&t.node, ctx, base)?)
            };
            // The sidechain resolves against the DECLARED id only — a
            // backfilled `layer_<i>` id is not a match. A missing source means
            // no ducking (validate rejects the document).
            if let Some(sc) = &t.sidechain
                && let Some((si, source)) = tracks
                    .iter()
                    .enumerate()
                    .find(|(_, s)| s.id.as_deref() == Some(sc.source.as_str()))
            {
                let (at, rt) = crate::dsp::follower_coeffs(sc.attack, sc.release, sr as f32);
                links.push(DuckLink {
                    follower: ti,
                    source: si,
                    source_gain: source.gain,
                    gain_lane: LaneCursor::build(&source.automation, AutoTarget::Gain, source.gain),
                    env: 0.0,
                    at,
                    rt,
                    amount: sc.amount,
                });
            }
            out_tracks.push(TrackStream {
                voice,
                off,
                constant: pan_gains(t.pan.clamp(-1.0, 1.0), t.gain),
                gain: t.gain,
                pan: t.pan,
                gain_lane: LaneCursor::build(&t.automation, AutoTarget::Gain, t.gain),
                pan_lane: LaneCursor::build(&t.automation, AutoTarget::Pan, t.pan),
                dest: t.bus.as_deref().and_then(bus_index),
                sends: t
                    .sends
                    .iter()
                    .filter_map(|s| bus_index(&s.bus).map(|bi| (bi, s.amount.clamp(0.0, 1.0))))
                    .collect(),
            });
        }
        let buses: Vec<BusStream> = buses
            .iter()
            .map(|b| {
                Some(BusStream {
                    chain: StereoChain::build(&b.effects, ctx)?,
                    gain: if b.gain.is_finite() { b.gain } else { 1.0 },
                })
            })
            .collect::<Option<_>>()?;
        let master = StereoChain::build(master, ctx)?;
        let n_tracks = out_tracks.len();
        let n_buses = buses.len();
        let block = || vec![0.0f32; CHUNK];
        Some(StreamTracks {
            tracks: out_tracks,
            links,
            buses,
            master,
            xs: (0..n_tracks).map(|_| block()).collect(),
            ducks: (0..n_tracks).map(|_| block()).collect(),
            bus_l: (0..n_buses).map(|_| block()).collect(),
            bus_r: (0..n_buses).map(|_| block()).collect(),
            sr,
        })
    }

    /// Mix the bus samples `t0..t0 + out_l.len()` into `out_l`/`out_r`,
    /// advancing every carried state. `pitch` is the live pitch scale per
    /// sample (1.0 = as authored; the bounce).
    pub(super) fn process(
        &mut self,
        out_l: &mut [f32],
        out_r: &mut [f32],
        t0: usize,
        pitch: &[f32],
        mut capture: Capture<'_>,
    ) {
        let len = out_l.len();
        debug_assert!(out_r.len() == len && pitch.len() == len);
        let sr = self.sr;

        // 1. Track graphs, for the positioned part of the block.
        for (i, t) in self.tracks.iter_mut().enumerate() {
            let xs = &mut self.xs[i][..len];
            match &mut t.voice {
                Voice::Mono(src) if t0 + len > t.off => {
                    let skip = t.off.saturating_sub(t0);
                    xs[..skip].fill(0.0);
                    src.process(&mut xs[skip..], t0 + skip - t.off, &pitch[skip..]);
                }
                _ => xs.fill(0.0),
            }
        }
        // 2. Duck envelopes. A muted source feeds exact zeros (the envelope
        //    stays open) and its lane is never scanned; a stereo source steers
        //    the follower with its mid.
        for d in self.ducks.iter_mut() {
            d[..len].fill(1.0);
        }
        for link in self.links.iter_mut() {
            let src = &self.tracks[link.source];
            for j in 0..len {
                let p = t0 + j;
                let raw = if p < src.off {
                    None
                } else {
                    match &src.voice {
                        Voice::Muted => None,
                        Voice::Mono(_) => Some(self.xs[link.source][j]),
                        Voice::Stereo(l, r) => {
                            let k = p - src.off;
                            Some(0.5 * (l[k] + r[k]))
                        }
                    }
                };
                let sig = match raw {
                    Some(x) => {
                        let g = link
                            .gain_lane
                            .as_mut()
                            .map_or(link.source_gain, |c| c.at(p, sr));
                        x * g
                    }
                    None => 0.0,
                };
                let rect = sig.abs().min(1.0);
                let coeff = if rect > link.env { link.at } else { link.rt };
                link.env = rect + coeff * (link.env - rect);
                self.ducks[link.follower][j] = 1.0 - link.amount * link.env;
            }
        }
        // 3. The mix pass, in track declaration order.
        out_l.fill(0.0);
        out_r.fill(0.0);
        for b in self.bus_l.iter_mut().chain(self.bus_r.iter_mut()) {
            b[..len].fill(0.0);
        }
        for (i, t) in self.tracks.iter_mut().enumerate() {
            if matches!(t.voice, Voice::Muted) {
                continue;
            }
            for j in 0..len {
                let p = t0 + j;
                if p < t.off {
                    continue;
                }
                let (gl, gr) = match (&mut t.gain_lane, &mut t.pan_lane) {
                    (None, None) => t.constant,
                    (g, pn) => {
                        let gain = g.as_mut().map_or(t.gain, |c| c.at(p, sr));
                        let pan = pn.as_mut().map_or(t.pan, |c| c.at(p, sr)).clamp(-1.0, 1.0);
                        pan_gains(pan, gain)
                    }
                };
                let d = self.ducks[i][j];
                let (la, ra) = match &t.voice {
                    Voice::Mono(_) => {
                        let x = self.xs[i][j];
                        (x * gl * d, x * gr * d)
                    }
                    // A sampler track keeps its recorded stereo image; pan
                    // biases it.
                    Voice::Stereo(l, r) => {
                        let k = p - t.off;
                        (
                            l[k] * gl * std::f32::consts::SQRT_2 * d,
                            r[k] * gr * std::f32::consts::SQRT_2 * d,
                        )
                    }
                    Voice::Muted => unreachable!("muted tracks are skipped above"),
                };
                match t.dest {
                    None => {
                        out_l[j] += la;
                        out_r[j] += ra;
                    }
                    Some(bi) => {
                        self.bus_l[bi][j] += la;
                        self.bus_r[bi][j] += ra;
                    }
                }
                for (bi, amount) in &t.sends {
                    self.bus_l[*bi][j] += la * amount;
                    self.bus_r[*bi][j] += ra * amount;
                }
                match &mut capture {
                    Capture::Live => {}
                    Capture::Levels(levels) => {
                        let acc = &mut levels[i];
                        acc.peak = acc.peak.max(la.abs()).max(ra.abs());
                        acc.energy += (la * la + ra * ra) as f64;
                    }
                    Capture::Stems { tracks, .. } => {
                        tracks[i].left[p] = la;
                        tracks[i].right[p] = ra;
                    }
                }
            }
        }
        // 4. Buses, in declaration order: the insert chain, then the return
        //    fader onto the master bus.
        for (bi, b) in self.buses.iter_mut().enumerate() {
            let bl = &mut self.bus_l[bi][..len];
            let br = &mut self.bus_r[bi][..len];
            b.chain.process(bl, br);
            if let Capture::Stems { buses, .. } = &mut capture {
                for j in 0..len {
                    buses[bi].left[t0 + j] = bl[j] * b.gain;
                    buses[bi].right[t0 + j] = br[j] * b.gain;
                }
            } else {
                for j in 0..len {
                    out_l[j] += bl[j] * b.gain;
                    out_r[j] += br[j] * b.gain;
                }
            }
        }
        // 5. The master chain.
        self.master.process(out_l, out_r);
    }

    /// Sweep every filter's cutoff live, track graphs and insert chains
    /// alike (see [`StreamGraph::set_cutoff`](super::StreamGraph::set_cutoff)).
    pub(crate) fn set_cutoff(&mut self, scale: f32) {
        for t in self.tracks.iter_mut() {
            if let Voice::Mono(src) = &mut t.voice {
                src.set_cutoff(scale);
            }
        }
        for b in self.buses.iter_mut() {
            b.chain.set_cutoff(scale);
        }
        self.master.set_cutoff(scale);
    }
}

/// RMS covers the entire timeline so offsets and rests count as silence.
fn layer_stats(tracks: &[Track], levels: &[LayerAcc], n: usize) -> Vec<LayerStats> {
    let total: f64 = levels.iter().map(|l| l.energy).sum();
    tracks
        .iter()
        .zip(levels)
        .enumerate()
        .map(|(i, (track, level))| {
            let rms = ((level.energy / (2 * n) as f64) as f32).sqrt();
            LayerStats {
                id: track.layer_id(i),
                peak_dbfs: crate::dsp::dbfs(level.peak),
                rms_dbfs: crate::dsp::dbfs(rms),
                energy_pct: if total > 0.0 {
                    ((level.energy / total) * 100.0) as f32
                } else {
                    0.0
                },
                mute: track.mute,
            }
        })
        .collect()
}

/// Bounce the stereo bus and layer stats before the output stage.
pub(crate) fn mix_offline(doc: &SoundDoc) -> Option<TracksRender> {
    let Node::Tracks {
        tracks,
        buses,
        master,
    } = &doc.root
    else {
        return None;
    };
    let ctx = Ctx::offline(doc.sample_rate, doc.frame_count(), doc.engine);
    let mut mix = StreamTracks::build(tracks, buses, master, doc.seed, &ctx)?;
    let mut levels = vec![LayerAcc::default(); tracks.len()];
    let (mut left, mut right) = (vec![0.0; ctx.n], vec![0.0; ctx.n]);
    for (i, (l, r)) in left
        .chunks_mut(CHUNK)
        .zip(right.chunks_mut(CHUNK))
        .enumerate()
    {
        mix.process(
            l,
            r,
            i * CHUNK,
            &UNITY_PITCH[..l.len()],
            Capture::Levels(&mut levels),
        );
    }
    Some(TracksRender {
        left,
        right,
        layers: layer_stats(tracks, &levels, ctx.n),
    })
}

/// Write directly to the returned stems, in track order then bus order.
pub(crate) fn mix_stems(doc: &SoundDoc) -> Option<Vec<Stem>> {
    let Node::Tracks { tracks, buses, .. } = &doc.root else {
        return None;
    };
    let ctx = Ctx::offline(doc.sample_rate, doc.frame_count(), doc.engine);
    let mut mix = StreamTracks::build(tracks, buses, &[], doc.seed, &ctx)?;
    let stem = |id, is_bus, bus| Stem {
        id,
        is_bus,
        bus,
        left: vec![0.0; ctx.n],
        right: vec![0.0; ctx.n],
    };
    let mut stems = Vec::with_capacity(tracks.len() + buses.len());
    for (i, track) in tracks.iter().enumerate() {
        stems.push(stem(track.layer_id(i), false, track.bus.clone()));
    }
    for bus in buses {
        stems.push(stem(format!("bus:{}", bus.id), true, None));
    }
    let (tracks, buses) = stems.split_at_mut(tracks.len());
    let (mut l, mut r) = ([0.0; CHUNK], [0.0; CHUNK]);
    for pos in (0..ctx.n).step_by(CHUNK) {
        let n = CHUNK.min(ctx.n - pos);
        mix.process(
            &mut l[..n],
            &mut r[..n],
            pos,
            &UNITY_PITCH[..n],
            Capture::Stems { tracks, buses },
        );
    }
    Some(stems)
}
