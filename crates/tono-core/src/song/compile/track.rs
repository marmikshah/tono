//! Expand placements and lower a song track, its voice and automation to the DSP graph.
use super::{Song, SongError, note_end};
use crate::dsl::{
    BassKnobs, FmKnobs, Node, PianoKnobs, PluckKnobs, SeqNote, Sf2Knobs, Track, Value,
};
use crate::song::{SongLane, SongTrack};

/// The reverb room size of a track's send (one shared, musical room).
const SEND_ROOM: f32 = 0.6;
/// Mix at full send — half wet keeps the dry signal audible under it.
const SEND_MIX_MAX: f32 = 0.5;

impl Song {
    /// Compile one song track to a mixer [`Track`]: merge its direct notes with
    /// its pattern placements, build the seq node, and wrap the reverb send.
    /// Extends `end_step` to the track's last note end. `any_solo` carries the
    /// song-level solo state: when any track is solo, every non-solo track is
    /// muted (a muted solo track stays muted).
    pub(super) fn compile_track(
        &self,
        t: &SongTrack,
        end_step: &mut u32,
        any_solo: bool,
    ) -> Result<Track, SongError> {
        let steps_per_bar = self.steps_per_bar();
        let mut notes: Vec<SeqNote> = t.notes.clone();
        for n in &notes {
            *end_step = (*end_step).max(note_end(n));
        }
        for pl in self.arrangement.iter().filter(|p| p.track == t.name) {
            let pat = self
                .patterns
                .iter()
                .find(|p| p.name == pl.pattern)
                .expect("pattern existence checked above");
            let offset = if self.plain_meter() {
                pl.bar.saturating_mul(steps_per_bar)
            } else {
                self.beat_to_step(self.beat_at_bar(pl.bar))?
            };
            for n in &pat.notes {
                let placed = SeqNote {
                    step: n.step.saturating_add(offset),
                    len: n.len,
                    pitch: n.pitch.clone(),
                    gain: n.gain,
                };
                *end_step = (*end_step).max(note_end(&placed));
                notes.push(placed);
            }
        }
        notes.sort_by_key(|n| n.step);

        // Every voice knob overrides the engine default of its seq field;
        // `voice_params_reach_every_seq_knob` keeps the mapping complete.
        let v = &t.voice;
        let fm = FmKnobs::default();
        let pluck = PluckKnobs::default();
        let piano = PianoKnobs::default();
        let bass = BassKnobs::default();
        let seq = Node::Seq {
            // bpm/steps_per_beat are clamped exactly like to_doc's duration
            // math — degenerate values would otherwise place notes beyond the
            // computed duration (silently dropping them) or build an invalid seq.
            bpm: self.bpm.max(1.0),
            // The song's tempo map applies to every track's seq (the grid is
            // shared); an empty map is the constant-tempo seq.
            tempo_map: self.tempo_map.clone(),
            steps_per_beat: self.steps_per_beat.max(1),
            wave: t.wave,
            duty: v.duty.map_or_else(crate::dsl::default_duty, Value::Const),
            fm: FmKnobs {
                fm_ratio: v.fm_ratio.unwrap_or(fm.fm_ratio),
                fm_index: v.fm_index.unwrap_or(fm.fm_index),
                fm_strike: v.fm_strike.unwrap_or(fm.fm_strike),
            },
            pluck: PluckKnobs {
                pluck_decay: v.pluck_decay.unwrap_or(pluck.pluck_decay),
                pluck_body: v.pluck_body.unwrap_or(pluck.pluck_body),
                pluck_pick: v.pluck_pick.unwrap_or(pluck.pluck_pick),
                pluck_tone: v.pluck_tone.unwrap_or(pluck.pluck_tone),
            },
            piano: PianoKnobs {
                piano_hammer: v.piano_hammer.unwrap_or(piano.piano_hammer),
                piano_strike: v.piano_strike.unwrap_or(piano.piano_strike),
                piano_inharm: v.piano_inharm.unwrap_or(piano.piano_inharm),
                piano_detune: v.piano_detune.unwrap_or(piano.piano_detune),
                piano_decay: v.piano_decay.unwrap_or(piano.piano_decay),
            },
            kit: v.kit.unwrap_or_default(),
            bass: BassKnobs {
                bass_cutoff: v.bass_cutoff.unwrap_or(bass.bass_cutoff),
                bass_env: v.bass_env.unwrap_or(bass.bass_env),
                bass_env_vel: v.bass_env_vel.unwrap_or(bass.bass_env_vel),
                bass_decay: v.bass_decay.unwrap_or(bass.bass_decay),
                bass_click: v.bass_click.unwrap_or(bass.bass_click),
                bass_body: v.bass_body.unwrap_or(bass.bass_body),
                bass_sub: v.bass_sub.unwrap_or(bass.bass_sub),
                bass_sub_ratio: v.bass_sub_ratio.unwrap_or(bass.bass_sub_ratio),
                bass_drive: v.bass_drive.unwrap_or(bass.bass_drive),
                bass_body_decay: v.bass_body_decay.unwrap_or(bass.bass_body_decay),
            },
            sf2: Sf2Knobs {
                sf2: t.sf2.clone(),
                sf2_preset: t.sf2_preset,
                sf2_bank: t.sf2_bank,
            },
            swing: t.swing.unwrap_or(self.swing),
            humanize: t.humanize.unwrap_or(self.humanize),
            env: t.env,
            notes,
        };

        // A reverb send wraps the seq in a chain (dry when reverb == 0, so
        // the track is byte-identical without it).
        let node = if t.reverb > 0.0 {
            let rv = t.reverb.clamp(0.0, 1.0);
            Node::Chain {
                stages: vec![
                    seq,
                    Node::Reverb {
                        room: SEND_ROOM,
                        mix: SEND_MIX_MAX * rv,
                    },
                ],
            }
        } else {
            seq
        };
        Ok(Track {
            id: Some(t.name.clone()),
            node,
            pan: t.pan,
            gain: t.gain,
            at: 0.0,
            mute: t.mute || (any_solo && !t.solo),
            automation: t
                .automation
                .iter()
                .map(|lane| self.compile_lane(lane))
                .collect(),
            sidechain: None,
            bus: t.bus.clone(),
            sends: t.sends.clone(),
        })
    }

    /// A song lane (beats) to a document lane (seconds): through the tempo
    /// map when the song has one, else the constant bpm.
    fn compile_lane(&self, lane: &SongLane) -> crate::dsl::AutoLane {
        crate::dsl::AutoLane {
            target: lane.target,
            curve: lane.curve,
            points: lane
                .points
                .iter()
                .map(|p| crate::dsl::AutoPoint {
                    t: self.seconds_at_beat(p.at),
                    v: p.v,
                })
                .collect(),
        }
    }

    /// Seconds at a beat position on the song grid (the lane conversion).
    fn seconds_at_beat(&self, beat: f32) -> f32 {
        if self.tempo_map.is_empty() {
            beat * 60.0 / self.bpm.max(1.0)
        } else {
            crate::dsl::tempo_map_seconds_at(&self.tempo_map, beat as f64) as f32
        }
    }
}
