//! pattern — pure transforms on a [`Pattern`]: rhythm surgery that produces
//! NEW patterns and never mutates its input.
//!
//! Every function takes and returns the song's [`Pattern`] (`name` + `bars` +
//! notes on the step grid); nothing here touches the audio path — transforms
//! compose freely, and the result drops back into
//! [`Song::add_pattern`](super::Song::add_pattern) like any authored phrase.
//! Ops that need the grid (`repeat`, `concat`, `slice`, `rotate`, `reverse`)
//! take `steps_per_bar` explicitly — the song's `beats_per_bar ×
//! steps_per_beat`, floored at 1 like the song compiler — so a pattern stays
//! a self-contained value with no ambient context.
//!
//! Naming: every transform names its result `{input}_{suffix}` —
//! [`repeat`] → `riff_x2`, [`reverse`] → `riff_rev`, [`transpose`] →
//! `riff_t+5` — so a derived pattern reads as derived in the arrangement.
//! The name is a label, not data: rename before `add_pattern` when it
//! matters. The generators ([`euclidean`], [`tuplet`]) take an explicit name
//! instead — they mint a pattern from nothing.
//!
//! Determinism: [`probability`] and [`humanize`] draw per note from
//! `Rng::new(seed ^ note_identity)`, where the identity mixes (step, len,
//! pitch) exactly like the seq renderer's humanize salts — so the same
//! pattern + the same seed always gives the same result, and a note's draw
//! follows the NOTE, never its position in the vec or the wall clock.
//!
//! ```
//! use tono_core::dsl::Value;
//! use tono_core::song::{Pattern, euclidean, note, repeat, transpose};
//!
//! let riff = Pattern {
//!     name: "riff".into(),
//!     bars: 1,
//!     notes: vec![note(0, 4, "C2"), note(8, 4, "G2")],
//! };
//! let doubled = repeat(&riff, 16, 2);
//! assert_eq!(doubled.bars, 2);
//! assert_eq!(doubled.name, "riff_x2");
//!
//! let clave = euclidean("clave", 3, 8, "midi:36", 2, 16).unwrap();
//! assert_eq!(
//!     clave.notes.iter().map(|n| n.step).collect::<Vec<_>>(),
//!     [0, 3, 6]
//! );
//!
//! let up = transpose(&riff, 2).unwrap();
//! let Value::Note(name) = &up.notes[0].pitch else {
//!     panic!("a note name stays a note name")
//! };
//! assert_eq!(name, "D2");
//! ```
//!

use super::Pattern;
use crate::dsl::{SeqNote, Value};
use crate::dsp::Rng;
use crate::music::{MusicError, Pitch};

/// The pattern's total length in steps (`bars × steps_per_bar`), in u64 so a
/// pathological grid can't wrap the arithmetic mid-op.
fn total_steps(p: &Pattern, steps_per_bar: u32) -> u64 {
    p.bars as u64 * steps_per_bar.max(1) as u64
}

/// A short pitch label for error messages: the name, the Hz, or "modulated".
fn pitch_label(v: &Value) -> String {
    match v {
        Value::Note(s) => format!("\"{s}\""),
        Value::Const(hz) => format!("{hz} Hz"),
        Value::Modulated(_) => "a modulated pitch".into(),
    }
}

/// The seed salt shared with the seq renderer's per-note humanize stream
/// (`render/seq.rs`, frac(√2)·2³²) — the draws here stay in the same
/// deterministic family as the render-time jitter, pinned to the same value.
const PATTERN_SEED_SALT: u64 = 0x6A09_E667;

/// A note's stable identity for the deterministic ops: the same (step, len,
/// pitch) mix the seq renderer's humanize uses, so a note's draw follows the
/// note itself. Duplicated notes (same step, len, AND pitch) share a draw —
/// they jitter, keep, and drop together.
fn note_identity(n: &SeqNote) -> u64 {
    let mut id = (n.step as u64) << 32 ^ (n.len as u64) << 8 ^ PATTERN_SEED_SALT;
    id ^= pitch_identity(&n.pitch).rotate_left(17);
    id
}

/// The pitch's contribution to a note identity — the local copy of
/// `render/seq.rs`'s private `pitch_identity` (kept private there; the two
/// must not drift, so both hash through the same primitives).
fn pitch_identity(v: &Value) -> u64 {
    match v {
        Value::Const(c) => c.to_bits() as u64,
        Value::Note(s) => crate::dsp::layer_stream_key(s),
        // A per-note modulated pitch is already unique enough by its step/len
        // in practice; all share one tag.
        Value::Modulated(_) => 0x4D4F_4455,
    }
}

/// The pattern concatenated with itself `times` times: `bars × times`, with
/// copy `i` offset by `i × steps_per_bar × bars`. `times` 0 gives an empty,
/// zero-bar pattern (a deliberate silence — [`Song::add_pattern`](
/// super::Song::add_pattern) floors the bar count back to 1). Name suffix
/// `_x{times}`: `riff` × 2 → `riff_x2`.
pub fn repeat(p: &Pattern, steps_per_bar: u32, times: u32) -> Pattern {
    let stride = total_steps(p, steps_per_bar);
    let mut notes = Vec::with_capacity(p.notes.len().saturating_mul(times as usize));
    for i in 0..times as u64 {
        let off = i * stride;
        for n in &p.notes {
            let mut m = n.clone();
            m.step = (n.step as u64 + off).min(u32::MAX as u64) as u32;
            notes.push(m);
        }
    }
    Pattern {
        name: format!("{}_x{times}", p.name),
        bars: p.bars.saturating_mul(times),
        notes,
    }
}

/// `a` then `b` back-to-back: `b`'s notes offset by `a.bars × steps_per_bar`,
/// `bars = a.bars + b.bars`. Name suffix is the appended pattern's name:
/// `verse` + `chorus` → `verse_chorus`.
pub fn concat(a: &Pattern, b: &Pattern, steps_per_bar: u32) -> Pattern {
    let off = a.bars as u64 * steps_per_bar.max(1) as u64;
    let mut notes = a.notes.clone();
    notes.extend(b.notes.iter().map(|n| {
        let mut m = n.clone();
        m.step = (n.step as u64 + off).min(u32::MAX as u64) as u32;
        m
    }));
    Pattern {
        name: format!("{}_{}", a.name, b.name),
        bars: a.bars.saturating_add(b.bars),
        notes,
    }
}

/// Both patterns played at once: the note sets merged and sorted by step —
/// the sort is stable and `a`'s notes come first, so on a tie `a` leads
/// (its hit is the one a listener hears as "the" downbeat). `bars` is the
/// longer of the two. Name: `a_layer_b`.
pub fn layer(a: &Pattern, b: &Pattern) -> Pattern {
    let mut notes = a.notes.clone();
    notes.extend(b.notes.iter().cloned());
    notes.sort_by_key(|n| n.step);
    Pattern {
        name: format!("{}_layer_{}", a.name, b.name),
        bars: a.bars.max(b.bars),
        notes,
    }
}

/// The window `[start_step, start_step + len_steps)` of the pattern: notes
/// STARTING inside it are kept and re-based to step 0. A kept note's tail may
/// overrun the slice end — slicing cuts on note STARTS, never mid-note. `bars
/// = ceil(len_steps / steps_per_bar)`, at least 1. Name suffix
/// `_slice_{start}_{len}`.
pub fn slice(p: &Pattern, start_step: u32, len_steps: u32, steps_per_bar: u32) -> Pattern {
    let end = start_step as u64 + len_steps as u64;
    let notes = p
        .notes
        .iter()
        .filter(|n| start_step as u64 <= n.step as u64 && (n.step as u64) < end)
        .map(|n| {
            let mut m = n.clone();
            m.step -= start_step;
            m
        })
        .collect();
    let bars = (len_steps as u64)
        .div_ceil(steps_per_bar.max(1) as u64)
        .clamp(1, u32::MAX as u64) as u32;
    Pattern {
        name: format!("{}_slice_{start_step}_{len_steps}", p.name),
        bars,
        notes,
    }
}

/// Every pitch shifted by `semitones` (negative descends). Note names go
/// through [`Pitch`]'s strict grammar and come back in canonical sharp
/// spelling (`"Gb3"` transposed by 0 is `"F#3"`); `"midi:N"` pitches shift
/// the integer and stay in `"midi:N"` form — a kit note stays a kit note.
/// `Value::Const` Hz scales by 2^(semitones/12). A `Value::Modulated` pitch
/// is left untouched (transposing a glide is a design decision, not a
/// transform — reshape the modulator by hand).
///
/// Errors loudly, never skips: an unparseable name fails with
/// [`PatternError::Pitch`] (the music module's own error), a note pushed
/// outside 0..=127 with [`PatternError::BadTranspose`] naming it. Name suffix
/// `_t{semitones:+}`: `riff_t+5`, `riff_t-12`.
pub fn transpose(p: &Pattern, semitones: i16) -> Result<Pattern, PatternError> {
    let factor = crate::dsp::powf(2.0, semitones as f32 / 12.0);
    let mut notes = Vec::with_capacity(p.notes.len());
    for n in &p.notes {
        let mut m = n.clone();
        m.pitch = match &n.pitch {
            Value::Note(s) => {
                let midi_form = s.starts_with("midi:");
                let pitch = Pitch::from_name(s)?;
                let shifted = pitch.add_semitones(semitones).map_err(|_| {
                    PatternError::BadTranspose(format!(
                        "transposing the note at step {} ({}) by {semitones:+} semitones leaves \
                         the MIDI range 0..=127 — transpose fewer semitones, or drop or rewrite \
                         that note first",
                        n.step,
                        pitch_label(&n.pitch),
                    ))
                })?;
                if midi_form {
                    Value::Note(format!("midi:{}", shifted.to_midi()))
                } else {
                    Value::Note(shifted.to_string())
                }
            }
            Value::Const(hz) => {
                let scaled = hz * factor;
                if !scaled.is_finite() || scaled <= 0.0 {
                    return Err(PatternError::BadTranspose(format!(
                        "transposing the note at step {} ({}) by {semitones:+} semitones \
                         overflowed: a Hz constant scales by 2^(semitones/12) — use fewer \
                         semitones, or rewrite the pitch as a note name",
                        n.step,
                        pitch_label(&n.pitch),
                    )));
                }
                Value::Const(scaled)
            }
            Value::Modulated(_) => n.pitch.clone(),
        };
        notes.push(m);
    }
    Ok(Pattern {
        name: format!("{}_t{semitones:+}", p.name),
        bars: p.bars,
        notes,
    })
}

/// Time scaled by exactly `num/den`: every step and len multiplied by `num`
/// and divided by `den` — and EXACTLY means exactly. If any note (or the bar
/// count, `bars × num / den`) would land between grid steps the whole stretch
/// fails with [`PatternError::OffGrid`] naming the offending note; nothing is
/// ever rounded silently. Stretch by 2/1 to double time, 3/2 to play the
/// phrase as a hemiola. A degenerate ratio (either part 0) is
/// [`PatternError::BadParams`]. `steps_per_bar` rides along for a uniform
/// call shape with the other grid ops — the exactness rule needs only the
/// ratio. Name suffix `_stretch_{num}_{den}`.
pub fn stretch(
    p: &Pattern,
    num: u32,
    den: u32,
    steps_per_bar: u32,
) -> Result<Pattern, PatternError> {
    let _ = steps_per_bar;
    if num == 0 || den == 0 {
        return Err(PatternError::BadParams(format!(
            "stretch ratio {num}/{den} is degenerate — numerator and denominator must both be \
             ≥ 1 (2/1 doubles time, 1/2 halves it)"
        )));
    }
    let (num64, den64) = (num as u64, den as u64);
    let scaled_bars = p.bars as u64 * num64;
    if !scaled_bars.is_multiple_of(den64) {
        return Err(PatternError::OffGrid {
            what: "the bar count".into(),
            value: p.bars,
            num,
            den,
        });
    }
    let mut notes = Vec::with_capacity(p.notes.len());
    for n in &p.notes {
        let step = n.step as u64 * num64;
        if !step.is_multiple_of(den64) {
            return Err(PatternError::OffGrid {
                what: format!(
                    "the note at step {} (pitch {})",
                    n.step,
                    pitch_label(&n.pitch)
                ),
                value: n.step,
                num,
                den,
            });
        }
        let len = n.len as u64 * num64;
        if !len.is_multiple_of(den64) {
            return Err(PatternError::OffGrid {
                what: format!(
                    "the length of the note at step {} (pitch {})",
                    n.step,
                    pitch_label(&n.pitch)
                ),
                value: n.len,
                num,
                den,
            });
        }
        let mut m = n.clone();
        m.step = (step / den64).min(u32::MAX as u64) as u32;
        m.len = (len / den64).min(u32::MAX as u64) as u32;
        notes.push(m);
    }
    Ok(Pattern {
        name: format!("{}_stretch_{num}_{den}", p.name),
        bars: (scaled_bars / den64).min(u32::MAX as u64) as u32,
        notes,
    })
}

/// Every note's start moved by `shift_steps` within the pattern's total
/// length, WRAPPING — a true rotate, `(step + shift) mod total`, so a note
/// pushed past the end comes back in at the top. Only the starts wrap; a
/// wrapped note's tail may poke past the pattern end (the seq renderer caps
/// notes at the render window anyway). Notes come out sorted by step. Name
/// suffix `_rot{shift:+}`.
pub fn rotate(p: &Pattern, shift_steps: i64, steps_per_bar: u32) -> Pattern {
    let total = total_steps(p, steps_per_bar) as i128;
    let mut notes: Vec<SeqNote> = p
        .notes
        .iter()
        .map(|n| {
            let mut m = n.clone();
            if total > 0 {
                m.step = (n.step as i128 + shift_steps as i128).rem_euclid(total) as u32;
            }
            m
        })
        .collect();
    notes.sort_by_key(|n| n.step);
    Pattern {
        name: format!("{}_rot{shift_steps:+}", p.name),
        bars: p.bars,
        notes,
    }
}

/// The pattern mirrored in time: a note occupying `[s, s + len)` maps to
/// `[total − s − len, total − s)`, so what answered now calls. A note poking
/// past the pattern end mirrors onto step 0 (saturating — nothing wraps).
/// Notes come out sorted by step. Name suffix `_rev`.
pub fn reverse(p: &Pattern, steps_per_bar: u32) -> Pattern {
    let total = total_steps(p, steps_per_bar);
    let mut notes: Vec<SeqNote> = p
        .notes
        .iter()
        .map(|n| {
            let mut m = n.clone();
            m.step = total
                .saturating_sub(n.step as u64 + n.len as u64)
                .min(u32::MAX as u64) as u32;
            m
        })
        .collect();
    notes.sort_by_key(|n| n.step);
    Pattern {
        name: format!("{}_rev", p.name),
        bars: p.bars,
        notes,
    }
}

/// Note starts snapped to the nearest multiple of `grid_steps` (halves round
/// away from zero, so a 2 on a 4-grid snaps forward to 4); lengths are
/// unchanged — quantize places attacks, it doesn't rephrase. `grid_steps` is
/// floored at 1 (a no-op grid). Notes come out sorted by step. Name suffix
/// `_q{grid_steps}`.
pub fn quantize(p: &Pattern, grid_steps: u32) -> Pattern {
    let grid = grid_steps.max(1) as u64;
    let mut notes: Vec<SeqNote> = p
        .notes
        .iter()
        .map(|n| {
            let mut m = n.clone();
            let s = n.step as u64;
            m.step = (((s + grid / 2) / grid) * grid).min(u32::MAX as u64) as u32;
            m
        })
        .collect();
    notes.sort_by_key(|n| n.step);
    Pattern {
        name: format!("{}_q{grid_steps}", p.name),
        bars: p.bars,
        notes,
    }
}

/// Every gain multiplied by `scale`, clamped to the seq's 0..1 velocity
/// convention — `vel(&p, 0.7)` to sit a part back in the mix. Name suffix
/// `_vel{scale}`.
pub fn vel(p: &Pattern, scale: f32) -> Pattern {
    let notes = p
        .notes
        .iter()
        .map(|n| {
            let mut m = n.clone();
            m.gain = (n.gain * scale).clamp(0.0, 1.0);
            m
        })
        .collect();
    Pattern {
        name: format!("{}_vel{scale}", p.name),
        bars: p.bars,
        notes,
    }
}

/// Every length multiplied by `factor`, rounded to the nearest step and
/// floored at 1 — a note never vanishes. 0.5 is the classic staccato tighten,
/// 2.0 doubles the sustain. Name suffix `_gate{factor}`.
pub fn gate(p: &Pattern, factor: f32) -> Pattern {
    let notes = p
        .notes
        .iter()
        .map(|n| {
            let mut m = n.clone();
            m.len = ((n.len as f32 * factor).round() as u32).max(1);
            m
        })
        .collect();
    Pattern {
        name: format!("{}_gate{factor}", p.name),
        bars: p.bars,
        notes,
    }
}

/// Deterministic per-note keep/drop: a note survives when its draw from
/// `Rng::new(seed ^ note_identity)` falls under `keep` (clamped to 0..1).
/// Same pattern + same seed ⇒ same drops — guaranteed: the draw depends only
/// on (seed, step, len, pitch), never on vec order, so reordering the notes
/// changes nothing and two identical notes drop or keep together. `keep` 1.0
/// keeps everything, 0.0 drops everything. Name suffix `_prob{keep}`.
pub fn probability(p: &Pattern, keep: f32, seed: u64) -> Pattern {
    let keep = keep.clamp(0.0, 1.0);
    let notes = p
        .notes
        .iter()
        .filter(|n| Rng::new(seed ^ note_identity(n)).unit() < keep)
        .cloned()
        .collect();
    Pattern {
        name: format!("{}_prob{keep}", p.name),
        bars: p.bars,
        notes,
    }
}

/// `pulses` hits Bresenham-evenly across `steps` grid positions — the
/// euclidean-rhythm construction: `euclidean("clave", 3, 8, ..)` places hits
/// at 0, 3, 6, the tresillo. Every hit gets `pitch` (a kit note like
/// `"midi:36"` reads naturally here) and length `len` (floored at 1), at full
/// velocity. `bars = ceil(steps / steps_per_bar)`, at least 1. Errors
/// [`PatternError::BadParams`] when there are more pulses than positions (or
/// no positions at all) — for density past 1.0, [`layer`] two patterns.
pub fn euclidean(
    name: &str,
    pulses: u32,
    steps: u32,
    pitch: &str,
    len: u32,
    steps_per_bar: u32,
) -> Result<Pattern, PatternError> {
    if steps == 0 {
        return Err(PatternError::BadParams(
            "euclidean needs at least 1 grid step — steps is the cycle length".into(),
        ));
    }
    if pulses > steps {
        return Err(PatternError::BadParams(format!(
            "euclidean({pulses} pulses, {steps} steps) packs more pulses than grid positions — \
             pulses must be ≤ steps; for denser hits, layer two patterns"
        )));
    }
    let notes = (0..steps)
        .filter(|i| (*i as u64 * pulses as u64) % (steps as u64) < pulses as u64)
        .map(|i| SeqNote {
            step: i,
            len: len.max(1),
            pitch: Value::Note(pitch.into()),
            gain: 1.0,
        })
        .collect();
    let bars = (steps as u64)
        .div_ceil(steps_per_bar.max(1) as u64)
        .clamp(1, u32::MAX as u64) as u32;
    Ok(Pattern {
        name: name.into(),
        bars,
        notes,
    })
}

/// `count` notes spaced evenly across `in_steps` steps — the triplet/quintuplet
/// constructor: position `round(i × in_steps / count)`, halves away from zero,
/// each `len_steps` long (floored at 1) at full velocity. The tuplet is
/// written for one bar (`bars` is 1 — [`repeat`] or [`stretch`] it to span
/// more). `count` 0 gives an empty pattern.
pub fn tuplet(name: &str, count: u32, in_steps: u32, pitch: &str, len_steps: u32) -> Pattern {
    let notes = (0..count)
        .map(|i| {
            // round(i × in_steps / count) with halves away from zero, in u64
            // so a pathological grid can't wrap the multiply.
            let num = 2 * i as u64 * in_steps as u64 + count as u64;
            let step = (num / (2 * count as u64)).min(u32::MAX as u64) as u32;
            SeqNote {
                step,
                len: len_steps.max(1),
                pitch: Value::Note(pitch.into()),
                gain: 1.0,
            }
        })
        .collect();
    Pattern {
        name: name.into(),
        bars: 1,
        notes,
    }
}

/// Deterministic per-note jitter, baked into the pattern: each note's step
/// shifts by `±timing` steps at `timing` 1.0 (drawn from `Rng::new(seed ^
/// note_identity)`, rounded to an integer, clamped ≥ 0) and each gain wobbles
/// by `±velocity` at `velocity` 1.0 (clamped to 0..1). Same pattern + same
/// seed ⇒ same result — the draws follow (step, len, pitch), not vec order.
/// Notes come out sorted by step. Name suffix `_hum`.
///
/// This is STRUCTURAL humanization: the jitter becomes the pattern, so it
/// exports, serializes, and renders identically under any engine settings.
/// The song/track `humanize` field applies the same idea per render instead
/// — use that while the amount is still a mix decision, and this when the
/// slop IS the part.
pub fn humanize(p: &Pattern, timing: f32, velocity: f32, seed: u64) -> Pattern {
    let timing = timing.max(0.0);
    let velocity = velocity.max(0.0);
    let mut notes: Vec<SeqNote> = p
        .notes
        .iter()
        .map(|n| {
            let mut rng = Rng::new(seed ^ note_identity(n));
            let (timing_draw, gain_draw) = (rng.bi(), rng.bi());
            let mut m = n.clone();
            let jitter = (timing_draw * timing).round() as i64;
            m.step = (n.step as i64)
                .saturating_add(jitter)
                .clamp(0, u32::MAX as i64) as u32;
            m.gain = (n.gain + gain_draw * velocity).clamp(0.0, 1.0);
            m
        })
        .collect();
    notes.sort_by_key(|n| n.step);
    Pattern {
        name: format!("{}_hum", p.name),
        bars: p.bars,
        notes,
    }
}

/// Why a pattern transform failed. Hand-rolled, like the rest of the core's
/// errors; every message names the note or parameter and suggests the fix, so
/// a tool can pattern-match and self-correct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternError {
    /// A [`stretch`] would land a value between grid steps — stretch never
    /// rounds silently.
    OffGrid {
        /// Which value broke: the note (named by step and pitch) or the bar
        /// count.
        what: String,
        /// The unscaled value (the note's step or len, or the bar count).
        value: u32,
        /// The stretch numerator attempted.
        num: u32,
        /// The stretch denominator attempted.
        den: u32,
    },
    /// A [`transpose`] pushed a note outside the usable range — the message
    /// names the note, the shift, and the fix.
    BadTranspose(String),
    /// Degenerate parameters (a zero stretch ratio, more pulses than steps) —
    /// the message names the parameter and the fix.
    BadParams(String),
    /// The pitch math itself rejected a name — the [`music`](crate::music)
    /// module's own error, verbatim (its messages already name the input and
    /// the valid grammar).
    Pitch(MusicError),
}

impl std::fmt::Display for PatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PatternError::OffGrid {
                what,
                value,
                num,
                den,
            } => write!(
                f,
                "stretch {num}/{den} pulls {what} off the grid: {value} × {num} isn't divisible \
                 by {den} — pick a ratio that keeps every step, len, and the bar count integral, \
                 or quantize first"
            ),
            PatternError::BadTranspose(msg) | PatternError::BadParams(msg) => f.write_str(msg),
            PatternError::Pitch(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PatternError {}

impl From<MusicError> for PatternError {
    fn from(e: MusicError) -> Self {
        PatternError::Pitch(e)
    }
}

#[cfg(test)]
mod tests;
