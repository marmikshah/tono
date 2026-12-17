//! Seq synthesis: the step-sequencer voice — per-note synthesis for every
//! `SeqWave`, groove (swing / humanize), and the SoundFont sampler path.

mod kit;
#[cfg(feature = "sampler")]
mod sampler;
mod voices;
#[cfg(feature = "sampler")]
pub(super) use sampler::sampler_seq_stereo;

use crate::dsl::{
    Adsr, BassKnobs, FmKnobs, KitStyle, Node, PianoKnobs, PluckKnobs, SeqNote, SeqWave, TempoPoint,
    Value,
};
use crate::dsp::Rng;
use crate::streaming::value::Val;
use std::ops::Range;
use std::sync::Arc;
use voices::{Instrument, instrument_for};

/// The per-seq instrument settings shared by every note.
pub(super) struct SeqVoice<'a> {
    pub(super) wave: SeqWave,
    pub(super) duty: &'a Value,
    pub(super) fm: &'a FmKnobs,
    pub(super) pluck: &'a PluckKnobs,
    pub(super) piano: &'a PianoKnobs,
    // Drum-kit voicing (the `kit` wave).
    pub(super) kit: KitStyle,
    pub(super) bass: &'a BassKnobs,
    // Read only by the SoundFont sampler path (feature = "sampler").
    #[cfg_attr(not(feature = "sampler"), allow(dead_code))]
    pub(super) sf2: &'a str,
    #[cfg_attr(not(feature = "sampler"), allow(dead_code))]
    pub(super) sf2_preset: u32,
    #[cfg_attr(not(feature = "sampler"), allow(dead_code))]
    pub(super) sf2_bank: u32,
    pub(super) swing: f32,
    pub(super) humanize: f32,
    pub(super) env: &'a Adsr,
    /// The seq's tempo map (empty = constant tempo, the f32 timing path).
    pub(super) tempo_map: &'a [TempoPoint],
}

impl<'a> SeqVoice<'a> {
    /// Borrow a `Node::Seq`'s instrument settings as a voice, along with its
    /// timing (`bpm`, `steps_per_beat`) and notes. The single construction
    /// site for every seq render path — `None` for a non-Seq node.
    pub(super) fn from_node(node: &'a Node) -> Option<(SeqVoice<'a>, f32, u32, &'a [SeqNote])> {
        let Node::Seq {
            bpm,
            tempo_map,
            steps_per_beat,
            wave,
            duty,
            fm,
            pluck,
            piano,
            kit,
            bass,
            sf2,
            swing,
            humanize,
            env,
            notes,
        } = node
        else {
            return None;
        };
        let voice = SeqVoice {
            wave: *wave,
            duty,
            fm,
            pluck,
            piano,
            kit: *kit,
            bass,
            sf2: &sf2.sf2,
            sf2_preset: sf2.sf2_preset,
            sf2_bank: sf2.sf2_bank,
            swing: *swing,
            humanize: *humanize,
            env,
            tempo_map,
        };
        Some((voice, *bpm, *steps_per_beat, notes))
    }
}

/// A stable identity for a note's pitch, mixed into the humanize
/// seed so chord notes (same step, same length) jitter independently.
fn pitch_identity(v: &Value) -> u64 {
    match v {
        Value::Const(c) => c.to_bits() as u64,
        Value::Note(s) => crate::dsp::layer_stream_key(s),
        // A per-note modulated pitch (a slide) is already unique enough by
        // its step/len in practice; all share one tag.
        Value::Modulated(_) => 0x4D4F_4455,
    }
}

/// Swing delays an off-beat by this fraction of a step at `swing: 1.0` —
/// half a step is the classic triplet-feel ceiling.
const SWING_MAX_STEP_FRACTION: f32 = 0.5;
/// Humanize timing jitter at `humanize: 1.0`, as a fraction of a step.
const HUMANIZE_TIMING_STEP_FRACTION: f32 = 0.12;
/// Humanize velocity wobble at `humanize: 1.0`, as a fraction of the gain.
const HUMANIZE_VELOCITY_FRACTION: f32 = 0.15;
/// Seed salt for the per-note humanize RNG: frac(√2)·2⁳² — an arbitrary
/// odd-looking constant that decorrelates it from the doc-seed streams.
/// PINNED: the humanize golden hashes depend on it.
const HUMANIZE_SEED_SALT: u64 = 0x6A09_E667;

/// The two per-note humanize draws (timing and velocity), seeded from the
/// note's identity so the jitter is stable per note. Callers scale them by
/// their own step duration — the constant-tempo path in f32, the tempo-map
/// path in f64 — while sharing these exact draws.
fn humanize_draws(note: &SeqNote) -> (f32, f32) {
    let mut seed = (note.step as u64) << 32 ^ (note.len as u64) << 8 ^ HUMANIZE_SEED_SALT;
    {
        seed ^= pitch_identity(&note.pitch).rotate_left(17);
    }
    let mut hr = Rng::new(seed);
    (hr.bi(), hr.bi())
}

/// Groove placement for one note: its start sample (swing + humanize timing)
/// and its humanized gain.
fn groove_note(note: &SeqNote, voice: &SeqVoice, step_dur: f32) -> (usize, f32) {
    // Swing delays every off-beat (odd) step by a fraction of a step;
    // humanize adds a deterministic per-note timing push/pull and velocity
    // wobble so repeats stop sounding machine-perfect.
    let swing_delay = if note.step % 2 == 1 {
        voice.swing * SWING_MAX_STEP_FRACTION * step_dur
    } else {
        0.0
    };
    let (human_delay, gain) = if voice.humanize > 0.0 {
        let (timing_draw, gain_draw) = humanize_draws(note);
        (
            voice.humanize * HUMANIZE_TIMING_STEP_FRACTION * step_dur * timing_draw,
            note.gain * (1.0 + voice.humanize * HUMANIZE_VELOCITY_FRACTION * gain_draw),
        )
    } else {
        (0.0, note.gain)
    };
    let start = (note.step as f32 * step_dur + swing_delay + human_delay).max(0.0) as usize;
    (start, gain.clamp(0.0, 1.0))
}

/// Segment-wise tempo-map timing: beats convert to seconds in
/// f64, segment by segment, and cross to frames once with halves rounded
/// away from zero. Notes spanning a tempo change keep their musical length.
/// The walk itself is shared ([`crate::dsl::tempo_map_seconds_at`]) so the
/// renderer and the compiler can never disagree.
struct TempoMap<'a> {
    points: &'a [TempoPoint],
}

impl TempoMap<'_> {
    /// Seconds elapsed at `beat` — the segment walk.
    fn seconds_at(&self, beat: f64) -> f64 {
        crate::dsl::tempo_map_seconds_at(self.points, beat)
    }

    /// The tempo in effect at `beat` (the local step duration derives from it).
    fn bpm_at(&self, beat: f64) -> f64 {
        crate::dsl::tempo_map_bpm_at(self.points, beat)
    }
}

/// Where a note stops, in steps (at least one step).
fn note_end_step(n: &SeqNote) -> u32 {
    n.step.saturating_add(n.len.max(1))
}

/// Groove placement under a tempo map: the same swing/humanize math as
/// [`groove_note`], scaled by the LOCAL step duration at the note's start,
/// with the final frame rounded halves-away-from-zero (the scheduling rule).
fn groove_note_mapped(
    note: &SeqNote,
    voice: &SeqVoice,
    map: &TempoMap,
    steps_per_beat: u32,
    sr: u32,
) -> (usize, usize, f32) {
    let spb = steps_per_beat as f64;
    let start_beat = note.step as f64 / spb;
    let local_step_secs = 60.0 / map.bpm_at(start_beat) / spb;
    let local_step_frames = local_step_secs * sr as f64;
    let swing_delay = if note.step % 2 == 1 {
        voice.swing as f64 * SWING_MAX_STEP_FRACTION as f64 * local_step_frames
    } else {
        0.0
    };
    let (human_delay, gain) = if voice.humanize > 0.0 {
        let (timing_draw, gain_draw) = humanize_draws(note);
        (
            voice.humanize as f64
                * HUMANIZE_TIMING_STEP_FRACTION as f64
                * local_step_frames
                * timing_draw as f64,
            note.gain * (1.0 + voice.humanize * HUMANIZE_VELOCITY_FRACTION * gain_draw),
        )
    } else {
        (0.0, note.gain)
    };
    let start_frames = map.seconds_at(start_beat) * sr as f64 + swing_delay + human_delay;
    let start = start_frames.round().max(0.0) as usize;
    let end_beat = note_end_step(note) as f64 / spb;
    let end = (map.seconds_at(end_beat) * sr as f64).round().max(0.0) as usize;
    (start, end, gain.clamp(0.0, 1.0))
}

/// The mixer builds each note once and advances it only over its audible range.
/// Pitch and envelope time still use the nominal length of a truncated note.
#[derive(Clone)]
struct Note {
    frames: Range<usize>,
    pitch: Val,
    envelope: Envelope,
    instrument: Box<dyn Instrument>,
}

#[derive(Clone)]
struct Envelope {
    adsr: Adsr,
    srf: f32,
    release: f32,
    gain: f32,
}

#[derive(Clone)]
pub(crate) enum Sequence {
    Synth(Score),
    #[cfg(feature = "sampler")]
    Sampler(Arc<[f32]>),
}

#[derive(Clone, Default)]
pub(crate) struct Score {
    notes: Vec<Note>,
    /// Indices into notes, sorted by onset and shared by probe and live cursors.
    starts: Arc<[usize]>,
    next: usize,
    /// A fixed slice makes clones allocation-free on their first callback too.
    active: Box<[usize]>,
    count: usize,
}

impl Default for Sequence {
    fn default() -> Self {
        Self::Synth(Score::default())
    }
}

pub(crate) fn prepare_sequence(
    node: &Node,
    ctx: &crate::streaming::Ctx,
    rng: &mut Rng,
) -> Sequence {
    let sr = ctx.sr;
    let n = ctx.n;
    let Some((voice, bpm, steps_per_beat, notes)) = SeqVoice::from_node(node) else {
        return Sequence::default();
    };
    let srf = sr as f32;
    let step_dur = srf * 60.0 / bpm / steps_per_beat.max(1) as f32; // samples per step
    // The sampler plays all notes through one shared synthesizer (voices
    // interact via polyphony), so it renders the sequence as a whole.
    #[cfg(feature = "sampler")]
    if voice.wave == SeqWave::Sampler {
        return Sequence::Sampler(sampler::sampler_seq(&voice, notes, step_dur, n, sr).into());
    }
    #[cfg(not(feature = "sampler"))]
    if voice.wave == SeqWave::Sampler {
        return Sequence::default();
    }
    let map = TempoMap {
        points: voice.tempo_map,
    };
    let mut plan = Vec::new();
    for note in notes {
        // Engine 5 uses distinct rounding rules for the two timing paths.
        let (start, len, gain) = if map.points.is_empty() {
            let (start, gain) = groove_note(note, &voice, step_dur);
            let len = ((note.len as f32 * step_dur).min(n as f32) as usize).max(1);
            (start, len, gain)
        } else {
            let (start, end, gain) = groove_note_mapped(note, &voice, &map, steps_per_beat, sr);
            (start, end.saturating_sub(start).max(1).min(n), gain)
        };
        if start >= n {
            continue;
        }
        let frames = start..start + len.min(n - start);
        let pitch = Val::build(&note.pitch, sr, len);
        let instrument = instrument_for(&voice, note.gain, &pitch, len, frames.len(), ctx, rng);
        plan.push(Note {
            frames,
            pitch,
            envelope: Envelope {
                adsr: *voice.env,
                srf,
                release: (len as f32 / srf - voice.env.r).max(0.0),
                gain,
            },
            instrument,
        });
    }
    let mut starts: Vec<_> = (0..plan.len()).collect();
    starts.sort_unstable_by_key(|&index| plan[index].frames.start);
    Sequence::Synth(Score {
        active: vec![0; plan.len()].into_boxed_slice(),
        notes: plan,
        starts: starts.into(),
        next: 0,
        count: 0,
    })
}

impl Sequence {
    /// The graph always supplies consecutive blocks starting at frame zero.
    pub(crate) fn read(&mut self, at: usize, out: &mut [f32]) {
        out.fill(0.0);
        match self {
            Self::Synth(score) => score.mix(at, out),
            #[cfg(feature = "sampler")]
            Self::Sampler(pcm) => {
                if let Some(tail) = pcm.get(at..) {
                    let n = tail.len().min(out.len());
                    out[..n].copy_from_slice(&tail[..n]);
                }
            }
        }
    }
}

impl Score {
    fn mix(&mut self, at: usize, out: &mut [f32]) {
        let end = at.saturating_add(out.len());
        let previous = self.count;
        while let Some(&index) = self.starts.get(self.next) {
            if self.notes[index].frames.start >= end {
                break;
            }
            self.active[self.count] = index;
            self.count += 1;
            self.next += 1;
        }
        // The order of additions is audible. Only re-sort when notes enter.
        if self.count != previous {
            self.active[..self.count].sort_unstable();
        }
        let mut keep = 0;
        for i in 0..self.count {
            let index = self.active[i];
            let note = &mut self.notes[index];
            let start = note.frames.start.max(at);
            let stop = note.frames.end.min(end);
            note.instrument.mix(
                &mut note.pitch,
                &note.envelope,
                start - note.frames.start,
                &mut out[start - at..stop - at],
            );
            if note.frames.end > end {
                self.active[keep] = index;
                keep += 1;
            }
        }
        self.count = keep;
    }
}

/// Number of audible samples satisfying the original f32 attack test. Using
/// ceil(seconds * sr) can move a random draw between notes at the boundary.
fn attack_frames(frames: usize, sr: u32, seconds: f32) -> usize {
    let mut lo = 0;
    let mut hi = frames;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if mid as f32 / (sr as f32) < seconds {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}
