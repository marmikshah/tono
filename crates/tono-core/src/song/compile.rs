//! Compiling a [`Song`](super::Song) to a deterministic [`SoundDoc`] — the
//! `tracks` root of `seq` tracks. Length/duration math lives here too, and
//! [`Song::compile`] — the full validation + lowering entry point that
//! returns an immutable [`Program`].

mod track;

use super::{Song, SongError};
use crate::diag::{CompileError, Diagnostic};
use crate::dsl::{Node, SeqNote, SoundDoc};
use crate::program::{PROGRAM_VERSION, Program, ProgramMeta, TrackMeta, blocker_warnings};
use crate::units::Beat;

/// What a compiled [`Program`] will be used for. Offline compilation preserves
/// streaming blockers as warnings; runtime compilation promotes them to errors
/// so a target that requires native streaming cannot silently fall back to a
/// full pre-rendered buffer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompileTarget {
    /// Offline rendering (mix, ranges, stems).
    #[default]
    Offline,
    /// Real-time playback through the runtime engine.
    Runtime,
}

/// Knobs for [`Song::compile`]. `Default`: the document's own sample rate
/// (44 100 Hz), offline target.
#[derive(Debug, Clone, Default)]
pub struct CompileOptions {
    /// Stamp the resolved document with this sample rate (None keeps the
    /// document default, 44 100 Hz).
    pub sample_rate: Option<u32>,
    /// What the program will be used for.
    pub target: CompileTarget,
}

/// Where a note stops sounding, in steps. Zero-length notes still occupy one
/// step (the same floor the seq renderer applies). Saturating: a pathological
/// step/len wraps in release (and panics in debug) for no benefit — the seq
/// renderer already caps notes at the render window.
pub(crate) fn note_end(n: &SeqNote) -> u32 {
    n.step.saturating_add(n.len.max(1))
}

impl Song {
    /// The song's length in bars: the end of its last-ending pattern or of the
    /// last note written directly onto a track (the fluent [`Song::add`] path).
    pub fn length_bars(&self) -> u32 {
        let steps_per_bar = self.steps_per_bar();
        let from_patterns = self
            .arrangement
            .iter()
            .map(|pl| {
                let bars = self
                    .patterns
                    .iter()
                    .find(|p| p.name == pl.pattern)
                    .map(|p| p.bars)
                    .unwrap_or(0);
                pl.bar.saturating_add(bars)
            })
            .max()
            .unwrap_or(0);
        let from_notes = if self.plain_meter() {
            self.tracks
                .iter()
                .flat_map(|t| t.notes.iter())
                .map(|n| note_end(n).div_ceil(steps_per_bar))
                .max()
                .unwrap_or(0)
        } else {
            self.tracks
                .iter()
                .flat_map(|t| t.notes.iter())
                .map(|n| {
                    let beat = Beat::new(note_end(n) as i64, self.steps_per_beat.max(1));
                    self.bar_count_at_beat(beat)
                })
                .max()
                .unwrap_or(0)
        };
        from_patterns.max(from_notes)
    }

    /// Bars elapsed at `beat` under the meter map — the shared walk
    /// ([`crate::units::bar_count_at_beat`]).
    fn bar_count_at_beat(&self, beat: Beat) -> u32 {
        crate::units::bar_count_at_beat(&self.meter_map, self.beats_per_bar, self.pickup, beat)
    }

    /// Steps per bar, degenerate (zero) fields floored to 1 — the one formula
    /// [`length_bars`](Self::length_bars) and [`to_doc`](Self::to_doc) share,
    /// so a deserialized song can't report a length its compile disagrees with.
    fn steps_per_bar(&self) -> u32 {
        self.beats_per_bar
            .max(1)
            .saturating_mul(self.steps_per_beat.max(1))
    }

    fn checked_steps_per_bar(&self) -> Result<u32, SongError> {
        self.beats_per_bar
            .max(1)
            .checked_mul(self.steps_per_beat.max(1))
            .ok_or_else(|| {
                SongError::Compile(format!(
                    "beats_per_bar ({}) × steps_per_beat ({}) exceeds the u32 song grid",
                    self.beats_per_bar, self.steps_per_beat
                ))
            })
    }

    /// Whether the meter is plain (`beats_per_bar`/4 throughout, no pickup) —
    /// bar placements use the constant grid in this case.
    pub(crate) fn plain_meter(&self) -> bool {
        self.meter_map.is_empty() && self.pickup.is_none()
    }

    /// The exact beat `bar` starts at — the pickup plus the meter walk,
    /// segment-wise. The shared walk ([`crate::units::beat_at_bar`]) every
    /// tempo-aware path (compiler, transport) uses, so they never disagree.
    pub fn beat_at_bar(&self, bar: u32) -> Beat {
        crate::units::beat_at_bar(&self.meter_map, self.beats_per_bar, self.pickup, bar)
    }

    /// A beat position to a grid step, erroring when it lands between steps
    /// (the grid is the seq's; placements must sit on it).
    pub(crate) fn beat_to_step(&self, beat: Beat) -> Result<u32, SongError> {
        let spb = self.steps_per_beat.max(1) as i128;
        let num = beat.num as i128 * spb;
        if num % beat.den as i128 != 0 {
            return Err(SongError::Compile(format!(
                "a placement at beat {beat} doesn't land on the {}-steps-per-beat \
                 grid — change steps_per_beat or the meter map/pickup",
                self.steps_per_beat.max(1)
            )));
        }
        Ok(u32::try_from((num / beat.den as i128).max(0)).unwrap_or(u32::MAX))
    }

    /// Compile to a deterministic [`SoundDoc`] — a
    /// `tracks` root of `seq` tracks. Errors if the song is empty or an
    /// arrangement references a missing track or pattern.
    pub fn to_doc(&self) -> Result<crate::dsl::SoundDoc, SongError> {
        if self.tracks.is_empty() {
            return Err(SongError::Empty);
        }
        for pl in &self.arrangement {
            if !self.tracks.iter().any(|t| t.name == pl.track) {
                return Err(SongError::UnknownTrack(pl.track.clone()));
            }
            if !self.patterns.iter().any(|p| p.name == pl.pattern) {
                return Err(SongError::UnknownPattern(pl.pattern.clone()));
            }
        }
        self.checked_steps_per_bar()?;

        let sec_per_step = 60.0 / (self.bpm.max(1.0) * self.steps_per_beat.max(1) as f32);
        let any_solo = self.tracks.iter().any(|t| t.solo);
        let mut end_step = 0u32;
        let mut doc_tracks = Vec::with_capacity(self.tracks.len());
        for t in &self.tracks {
            doc_tracks.push(self.compile_track(t, &mut end_step, any_solo)?);
        }

        let duration = if self.tempo_map.is_empty() {
            end_step as f32 * sec_per_step + 2.0 // tail for release/reverb
        } else {
            let end_beat = end_step as f64 / self.steps_per_beat.max(1) as f64;
            crate::dsl::tempo_map_seconds_at(&self.tempo_map, end_beat) as f32 + 2.0
        };
        let root = Node::Tracks {
            tracks: doc_tracks,
            master: self.master.clone(),
            buses: self.buses.clone(),
        };
        let mut doc = crate::dsl::SoundDoc::new(self.name.clone(), root);
        doc.duration = duration;
        doc.engine = self.engine;
        doc.version = self.version;
        Ok(doc)
    }
}

impl Song {
    /// Compile the song into an immutable, hashed [`Program`] — the central
    /// validation + lowering entry point. Validation collects
    /// every problem in one pass (unknown references, a document that fails
    /// validation); the returned artifact carries the resolved document,
    /// musical metadata, bounded resource estimates and a canonical semantic
    /// hash that a Python-authored equivalent song reproduces exactly.
    ///
    /// ```
    /// use tono_core::song::{CompileOptions, Song, note};
    /// use tono_core::dsl::{Adsr, SeqWave};
    ///
    /// let amp = Adsr { a: 0.005, d: 0.1, s: 0.8, r: 0.2, punch: 0.0 };
    /// let mut song = Song::new("demo", 120.0);
    /// song.add_track("bass", SeqWave::Bass, amp);
    /// song.add_pattern("riff", 1, vec![note(0, 4, "C2")]);
    /// song.arrange("bass", "riff", 0);
    /// let program = song.compile(&CompileOptions::default()).unwrap();
    /// assert!(!program.render_mono().is_empty());
    /// ```
    pub fn compile(&self, opts: &CompileOptions) -> Result<Program, CompileError> {
        // One pass, every problem collected — the author fixes one compile,
        // not a drip-feed of first errors.
        let mut diags = CompileError::default();
        if self.tracks.is_empty() {
            diags.push(Diagnostic::from(&SongError::Empty));
        }
        for (i, pl) in self.arrangement.iter().enumerate() {
            if !self.tracks.iter().any(|t| t.name == pl.track) {
                let mut d = Diagnostic::from(&SongError::UnknownTrack(pl.track.clone()));
                d.path = format!("arrangement[{i}].track");
                diags.push(d);
            }
            if !self.patterns.iter().any(|p| p.name == pl.pattern) {
                let mut d = Diagnostic::from(&SongError::UnknownPattern(pl.pattern.clone()));
                d.path = format!("arrangement[{i}].pattern");
                diags.push(d);
            }
        }
        if diags.has_errors() {
            return Err(diags);
        }

        self.validate_maps(&mut diags);
        if diags.has_errors() {
            return Err(diags);
        }

        let mut doc = match self.to_doc() {
            Ok(doc) => doc,
            Err(e) => {
                diags.push(Diagnostic::from(&e));
                return Err(diags);
            }
        };
        if let Some(rate) = opts.sample_rate {
            doc.sample_rate = rate;
        }
        if let Some(seed) = self.seed {
            doc.seed = seed;
        }
        if let Err(e) = doc.validate() {
            diags.push(
                Diagnostic::error("T2000", "doc", e.to_string())
                    .with_remediation("fix the flagged document field and recompile"),
            );
            return Err(diags);
        }

        let warnings = blocker_warnings(&doc);
        if opts.target == CompileTarget::Runtime && !warnings.is_empty() {
            for mut blocker in warnings {
                blocker.severity = crate::diag::Severity::Error;
                diags.push(blocker);
            }
            return Err(diags);
        }
        let meta = self.program_meta(&doc);
        let estimates = super::estimate::program_estimates(&doc);
        let mut program = Program {
            program_version: PROGRAM_VERSION,
            hash: 0,
            target: opts.target,
            doc,
            meta,
            estimates,
        };
        program.hash = program.computed_hash();
        Ok(program)
    }

    /// The [`ProgramMeta`] of the resolved document: the musical facts a
    /// transport needs, captured at compile time.
    fn program_meta(&self, doc: &SoundDoc) -> ProgramMeta {
        let mut sections = self.sections.clone();
        sections.sort_by_key(|s| s.bar);
        let mut markers = self.markers.clone();
        markers.sort_by_key(|m| m.at);
        ProgramMeta {
            tempo_bpm: self.bpm.max(1.0),
            beats_per_bar: self.beats_per_bar.max(1),
            steps_per_beat: self.steps_per_beat.max(1),
            tempo_map: self.tempo_map.clone(),
            meter_map: self.meter_map.clone(),
            pickup: self.pickup,
            sections,
            markers,
            length_bars: self.length_bars(),
            tracks: self
                .tracks
                .iter()
                .enumerate()
                .map(|(i, t)| TrackMeta {
                    name: t.name.clone(),
                    wave: t.wave,
                    notes: super::estimate::track_note_count(doc, i),
                    mute: t.mute,
                    solo: t.solo,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests;
