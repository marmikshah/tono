//! performance — a running Program: sample-accurate transport, a bounded
//! scheduled-command queue, stingers, click-free program swaps, metrics, and
//! deterministic command capture/replay.
//!
//! A [`Performance`] is the runtime half of `Song::compile` → `Program`: the
//! host schedules commands at frames, beats, bars, markers, or sections, and
//! the render executes them at exact frames in submission order — no Python,
//! game loop, or OS timer ever needs to wake on a musical boundary. The
//! callback reuses preallocated scratch (see [`SCRATCH_FRAMES`]) across
//! arbitrary block sizes. Stingers render at schedule time, so firing one
//! mid-callback only mixes a pre-rendered buffer.
//!

mod control;
mod playback;

pub use control::PerformanceControl;

use playback::{Playback, PositionChange};
use std::sync::Arc;

use super::oneshot::OneShot;
use super::ramp::{Ramp, Tween};
use super::timeline::Timeline;
use super::{AudioSource, SCRATCH_FRAMES, StreamSource, Transport, TransportState};
use crate::dsl::SoundDoc;
use crate::program::Program;

/// The command queue's capacity. A full queue rejects the new command (the
/// caller decides what to drop) and counts it — the defined exhaustion
/// behavior.
pub const COMMAND_QUEUE_CAP: usize = 4096;

/// The program-swap crossfade length in frames (~21 ms at 48 kHz): long
/// enough to be click-free, short enough to read as a cut at a bar line.
const SWAP_FADE_FRAMES: u32 = 1024;

/// The master-gain ramp length in frames: gain rides are click-free without
/// waiting a beat.
const GAIN_RAMP_FRAMES: u32 = 256;

/// Where a command lands on the timeline, resolved to an exact frame at
/// schedule time (the transport lives on the control side, so musical
/// resolution never touches the render path).
#[derive(Debug, Clone, PartialEq)]
pub enum At {
    /// The next frame.
    Immediate,
    /// An absolute frame.
    Frame(u64),
    /// An absolute beat (through the tempo map).
    Beat(f64),
    /// An absolute bar (through the meter map and pickup).
    Bar(u32),
    /// The next whole beat after the current position.
    NextBeat,
    /// The next bar line after the current position.
    NextBar,
    /// A named marker's position.
    Marker(String),
    /// A named section's first bar.
    Section(String),
}

/// One schedulable runtime command.
#[derive(Debug, Clone)]
pub enum Command {
    /// Start or resume the transport.
    Play,
    /// Hold the transport.
    Pause,
    /// Stop and rewind.
    Stop,
    /// Seek to a beat (the song source follows, deterministically).
    SeekBeat(f64),
    /// Seek to a bar.
    SeekBar(u32),
    /// Seek to a named section's first bar.
    SeekSection(String),
    /// Loop a bar range.
    SetLoopBars(u32, u32),
    /// Clear the loop.
    ClearLoop,
    /// Ramped master gain. A non-finite value leaves the current ramp alone.
    SetGain(f32),
    /// Swap to a different program (crossfaded; the new program starts from
    /// its frame 0 with its own transport).
    Swap(Arc<Program>),
    /// Fire a one-shot over the song (already rendered — the render happened
    /// at schedule time, never on the render path).
    Stinger {
        /// Pre-rendered interleaved stereo. A trailing unpaired sample is
        /// ignored. Queued, captured and active stingers share the buffer
        /// until the last reference is dropped.
        samples: Arc<[f32]>,
        /// The stinger's gain.
        gain: f32,
    },
}

impl Command {
    /// Render a one-shot into a schedulable command at the performance's sample
    /// rate. Hosts can do this on a worker while the performance keeps playing.
    pub fn render_stinger(doc: &SoundDoc, sample_rate: u32, gain: f32) -> Self {
        let (left, right) = crate::player::render_stereo(&doc.at_sample_rate(sample_rate));
        let mut samples = Vec::with_capacity(left.len() * 2);
        for (l, r) in left.into_iter().zip(right) {
            samples.extend_from_slice(&[l, r]);
        }
        Self::Stinger {
            samples: samples.into(),
            gain,
        }
    }
}

/// A command pinned to an exact frame with its submission order — the unit
/// of deterministic replay.
#[derive(Debug, Clone)]
pub struct TimestampedCommand {
    /// The frame the command executes at.
    pub at_frame: u64,
    /// Submission order — the deterministic tie-break for identical frames.
    pub seq: u64,
    /// The command.
    pub command: Command,
}

/// Why a schedule call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerformanceError {
    /// The queue is full; the command was NOT accepted (and counted).
    QueueFull,
    /// The `At` named a marker or section the program doesn't have.
    UnknownPosition(String),
    /// The replacement failed verification or uses a different sample rate.
    BadProgram(String),
}

impl std::fmt::Display for PerformanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PerformanceError::QueueFull => {
                f.write_str("the command queue is full — the command was rejected and counted")
            }
            PerformanceError::UnknownPosition(name) => {
                write!(f, "no marker or section named '{name}'")
            }
            PerformanceError::BadProgram(why) => write!(f, "program rejected: {why}"),
        }
    }
}

impl std::error::Error for PerformanceError {}

/// A point-in-time health snapshot — read off the audio path; all counters
/// advance on the render side without formatting or allocation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PerformanceMetrics {
    /// Frames rendered since start.
    pub frames_rendered: u64,
    /// Commands executed at their exact frames.
    pub commands_executed: u64,
    /// Commands rejected by a full queue or an invalid swap during replay.
    pub commands_dropped: u64,
    /// Deepest the queue has been.
    pub queue_depth_max: usize,
    /// Program swaps performed.
    pub swaps: u64,
    /// Stingers fired.
    pub stingers_fired: u64,
}

/// Only a prepared replacement can enter the render queue.
enum QueuedAction {
    Play,
    Pause,
    Position(PositionChange),
    ClearLoop,
    Gain(f32),
    Swap(Box<Playback>),
    Stinger(OneShot),
}

/// A running program — see the module docs.
pub struct Performance {
    active: Playback,
    queue: Timeline<QueuedAction>,
    clock: u64,
    /// The master gain, ridden per frame so a gain change never clicks.
    gain: Ramp,
    /// The outgoing program's tail during a swap, with its fade-out weight.
    fade: Option<(Box<Playback>, Ramp)>,
    metrics: PerformanceMetrics,
    capture: Option<Vec<TimestampedCommand>>,
    sample_rate: u32,
    /// Stingers sounding now (pre-reserved at schedule time).
    stingers: Vec<OneShot>,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
    scratch_fl: Vec<f32>,
    scratch_fr: Vec<f32>,
}

impl Performance {
    /// Load a compiled program, stopped at frame 0. The engine's sample rate
    /// is the program's.
    pub fn new(program: Arc<Program>) -> Self {
        let sr = program.doc.sample_rate;
        Performance {
            active: Playback::new(program),
            queue: Timeline::with_capacity(COMMAND_QUEUE_CAP.min(64)),
            clock: 0,
            gain: Ramp::new(1.0),
            fade: None,
            metrics: PerformanceMetrics::default(),
            capture: None,
            sample_rate: sr,
            stingers: Vec::new(),
            scratch_l: vec![0.0; SCRATCH_FRAMES],
            scratch_r: vec![0.0; SCRATCH_FRAMES],
            scratch_fl: vec![0.0; SCRATCH_FRAMES],
            scratch_fr: vec![0.0; SCRATCH_FRAMES],
        }
    }

    /// The running program.
    pub fn program(&self) -> &Arc<Program> {
        &self.active.program
    }

    /// The transport (position, loops — seek helpers are also commands).
    pub fn transport(&self) -> &Transport {
        &self.active.transport
    }

    /// The current master gain (the value a ride is heading for).
    pub fn master_gain(&self) -> f32 {
        self.gain.target()
    }

    /// A health snapshot (queue depth is sampled at call time).
    pub fn metrics(&self) -> PerformanceMetrics {
        self.metrics.clone()
    }

    /// The current queue depth.
    pub fn queue_depth(&self) -> usize {
        self.queue.len()
    }

    /// The command clock (frames rendered).
    pub fn clock(&self) -> u64 {
        self.clock
    }

    /// Resolve an [`At`] to an absolute frame, now.
    fn resolve(&self, at: &At) -> Result<u64, PerformanceError> {
        Ok(match at {
            At::Immediate => self.clock,
            At::Frame(f) => *f,
            At::Beat(b) => {
                self.deadline_for_transport_frame(self.active.transport.frame_at_beat(*b))
            }
            At::Bar(b) => self.deadline_for_transport_frame(self.active.transport.frame_at_bar(*b)),
            At::NextBeat => self.deadline_for_transport_frame(self.active.transport.next_beat()),
            At::NextBar => self.deadline_for_transport_frame(self.active.transport.next_bar(1)),
            At::Marker(name) => {
                let marker = self
                    .active
                    .program
                    .meta
                    .markers
                    .iter()
                    .find(|m| &m.name == name)
                    .ok_or_else(|| PerformanceError::UnknownPosition(name.clone()))?;
                self.deadline_for_transport_frame(
                    self.active.transport.frame_at_beat(marker.at.to_f64()),
                )
            }
            At::Section(name) => {
                let section = self
                    .active
                    .program
                    .meta
                    .sections
                    .iter()
                    .find(|s| &s.name == name)
                    .ok_or_else(|| PerformanceError::UnknownPosition(name.clone()))?;
                self.deadline_for_transport_frame(self.active.transport.frame_at_bar(section.bar))
            }
        })
    }

    /// Map a song-timeline frame to the render clock used by the queue. Seeks,
    /// pauses, loops, and swaps let those clocks diverge, so musical positions
    /// are distances from the current playhead rather than raw song frames.
    fn deadline_for_transport_frame(&self, target: u64) -> u64 {
        let position = self.active.transport.position_frames();
        let distance = if target >= position {
            target - position
        } else if let Some((start, end)) = self.active.transport.loop_range()
            && (start..end).contains(&target)
            && position < end
        {
            (end - position).saturating_add(target - start)
        } else {
            0
        };
        self.clock.saturating_add(distance)
    }

    fn require_queue_room(&mut self) -> Result<(), PerformanceError> {
        if self.queue.len() < COMMAND_QUEUE_CAP {
            return Ok(());
        }
        self.metrics.commands_dropped += 1;
        Err(PerformanceError::QueueFull)
    }

    /// Find the program in effect when a new command fires. At equal frames
    /// every already queued command precedes the new one.
    fn playback_at(&mut self, frame: u64) -> &mut Playback {
        self.queue
            .iter_mut()
            .rev()
            .find_map(|entry| match &mut entry.action {
                QueuedAction::Swap(next) if entry.at <= frame => Some(next.as_mut()),
                _ => None,
            })
            .unwrap_or(&mut self.active)
    }

    fn push(&mut self, frame: u64, action: QueuedAction, command: &Command, record: bool) -> u64 {
        let seq = self.queue.push(frame, action);
        if record && let Some(capture) = &mut self.capture {
            capture.push(TimestampedCommand {
                at_frame: frame,
                seq,
                command: command.clone(),
            });
        }
        self.metrics.queue_depth_max = self.metrics.queue_depth_max.max(self.queue.len());
        seq
    }

    /// Schedule a command at `at`. Musical positions resolve to exact frames
    /// now; identical frames execute in submission order. A full queue
    /// rejects the command (counted in the metrics).
    ///
    /// On a streamable program, the first loop prepares just its region.
    /// A stop prepares a frame-zero cursor. Arbitrary seeks and overlapping
    /// loop/rewind preparations can cache a finite stereo bounce (eight bytes per frame).
    /// Hosts sharing a pump can use [`PerformanceControl`] to prepare outside its lock.
    pub fn schedule(&mut self, command: Command, at: At) -> Result<u64, PerformanceError> {
        PerformanceControl::direct(self).schedule(command, at)
    }

    /// Pin a command's musical position before preparing it off-thread. A full
    /// queue rejects the request here. This check does not reserve a slot, so
    /// [`schedule`](Self::schedule) also checks capacity when the command arrives.
    pub fn command_deadline(&mut self, at: &At) -> Result<u64, PerformanceError> {
        let frame = self.resolve(at)?;
        self.require_queue_room()?;
        Ok(frame)
    }

    /// Schedule a stinger: render the doc NOW — the fire inside [`fill`](AudioSource::fill)
    /// then only mixes a pre-rendered buffer, so the render path never
    /// renders or allocates at fire time — and fire it at `at` with `gain`.
    pub fn stinger(&mut self, doc: &SoundDoc, gain: f32, at: At) -> Result<u64, PerformanceError> {
        let frame = self.command_deadline(&at)?;
        self.schedule(
            Command::render_stinger(doc, self.sample_rate, gain),
            At::Frame(frame),
        )
    }

    /// Schedule a program swap (crossfaded at `at`). The target must load
    /// clean — a rejected target changes nothing (the last valid program
    /// keeps running).
    pub fn swap_to(&mut self, program: Arc<Program>, at: At) -> Result<u64, PerformanceError> {
        self.schedule(Command::Swap(program), at)
    }

    /// A quantized section transition: seek to the section's first bar at
    /// the next bar line (or immediately with `At::Immediate`). The latest
    /// transition wins: scheduling one while another is pending drops the
    /// older pending seek (defined interruption behavior). An unknown
    /// section is rejected now — never a silent no-op later.
    pub fn transition_to_section(&mut self, name: &str, at: At) -> Result<u64, PerformanceError> {
        PerformanceControl::direct(self).transition_to_section(name, at)
    }

    fn cancel_section_transitions(&mut self) {
        // Drop pending section seeks; executed ones are history.
        let replaced: Vec<u64> = self
            .queue
            .iter()
            .filter(|c| matches!(c.action, QueuedAction::Position(PositionChange::Section(_))))
            .map(|c| c.seq)
            .collect();
        self.queue
            .retain(|c| !matches!(c.action, QueuedAction::Position(PositionChange::Section(_))));
        if let Some(capture) = &mut self.capture {
            capture.retain(|c| !replaced.contains(&c.seq));
        }
    }

    /// Start recording scheduled commands for deterministic replay.
    pub fn start_capture(&mut self) {
        self.capture = Some(Vec::new());
    }

    /// Stop recording and take the captured commands.
    pub fn stop_capture(&mut self) -> Vec<TimestampedCommand> {
        self.capture.take().unwrap_or_default()
    }

    /// Replay commands at their recorded frames, in order. A full queue or an
    /// invalid swap drops that command and increments the dropped-command metric.
    pub fn replay(&mut self, commands: &[TimestampedCommand]) {
        for c in commands {
            if let Err(PerformanceError::BadProgram(_)) = PerformanceControl::direct(self).submit(
                &c.command,
                c.at_frame,
                control::Submission::Replay,
            ) {
                // QueueFull is already counted at admission.
                self.metrics.commands_dropped += 1;
            }
        }
    }

    /// A state snapshot: transport position/state, master gain, loop range.
    /// Applying it returns the performance to this exact control state.
    pub fn snapshot(&self) -> PerformanceSnapshot {
        PerformanceSnapshot {
            position: self.active.transport.position_frames(),
            state: self.active.transport.state(),
            master_gain: self.gain.target(),
            loop_range: self.active.transport.loop_range(),
        }
    }

    /// Restore a snapshot (deterministic: the song source re-seeks).
    pub fn apply_snapshot(&mut self, snapshot: &PerformanceSnapshot) {
        PerformanceControl::direct(self).apply_snapshot(snapshot);
    }

    fn restore_snapshot(&mut self, snapshot: &PerformanceSnapshot) {
        self.set_master_gain(snapshot.master_gain, Tween::IMMEDIATE);
        if let Some((start, end)) = snapshot.loop_range {
            self.active.transport.set_loop_frames(start, end);
        } else {
            self.active.transport.clear_loop();
        }
        match snapshot.state {
            TransportState::Stopped => self.active.transport.stop(),
            TransportState::Playing => self.active.transport.play(),
            TransportState::Paused => self.active.transport.pause(),
        }
        self.active.seek_frame(snapshot.position);
    }

    fn set_master_gain(&mut self, gain: f32, tween: Tween) {
        if gain.is_finite() {
            self.gain.set(gain.clamp(0.0, 2.0), tween);
        }
    }

    /// Execute one command (at its exact frame).
    fn execute(&mut self, action: QueuedAction) {
        self.metrics.commands_executed += 1;
        match action {
            QueuedAction::Play => self.active.transport.play(),
            QueuedAction::Pause => self.active.transport.pause(),
            QueuedAction::Position(change) => {
                if matches!(change, PositionChange::Stop) {
                    self.fade = None;
                }
                self.active.apply(change);
            }
            QueuedAction::ClearLoop => self.active.transport.clear_loop(),
            QueuedAction::Gain(gain) => {
                self.set_master_gain(gain, Tween::frames(GAIN_RAMP_FRAMES));
            }
            QueuedAction::Swap(mut next) => {
                // Reuse the prepared box for the outgoing transport. Its
                // play state, loop and end still govern the fading audio.
                std::mem::swap(&mut self.active, &mut next);
                self.fade = next.transport.is_playing().then(|| {
                    let mut weight = Ramp::new(1.0);
                    weight.set(0.0, Tween::frames(SWAP_FADE_FRAMES));
                    (next, weight)
                });
                self.active.transport.play();
                self.metrics.swaps += 1;
            }
            QueuedAction::Stinger(stinger) => {
                self.stingers.push(stinger);
                self.metrics.stingers_fired += 1;
            }
        }
    }

    /// Render one slice of song + stingers + fade into the interleaved
    /// output, advancing the transport. `out` is stereo-interleaved. All
    /// buffers are the pre-sized scratch fields — no allocation here.
    fn render_slice(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        self.active
            .fill(&mut self.scratch_l[..frames], &mut self.scratch_r[..frames]);
        // Complementary gains keep correlated sources at unity. Stop
        // evaluating the old program on the last frame of the fade.
        if let Some((outgoing, weight)) = &mut self.fade
            && self.active.transport.state() != TransportState::Paused
        {
            let n = frames.min(weight.remaining());
            outgoing.fill(&mut self.scratch_fl[..n], &mut self.scratch_fr[..n]);
            for i in 0..n {
                let w = weight.tick();
                self.scratch_l[i] = self.scratch_l[i] * (1.0 - w) + self.scratch_fl[i] * w;
                self.scratch_r[i] = self.scratch_r[i] * (1.0 - w) + self.scratch_fr[i] * w;
            }
            if weight.at_target() {
                self.fade = None;
            }
        }
        // Accumulate stingers in the destination. Adding the song last
        // preserves the original summation order without another buffer.
        out.fill(0.0);
        for stinger in &mut self.stingers {
            stinger.mix_into(out);
        }
        self.stingers.retain(|s| !s.done());
        for (i, frame) in out.chunks_exact_mut(2).enumerate() {
            let gain = self.gain.tick();
            frame[0] = (self.scratch_l[i] + frame[0]) * gain;
            frame[1] = (self.scratch_r[i] + frame[1]) * gain;
        }
        self.metrics.frames_rendered += frames as u64;
    }
}

impl AudioSource for Performance {
    /// Render the half-open interval starting at the current clock. All
    /// commands for a frame execute in submission order before its sample.
    /// Commands at the exclusive end wait together for the next fill.
    fn fill(&mut self, out: &mut [f32]) -> usize {
        let out = super::whole_frames(out);
        let frames = out.len() / 2;
        let mut done = 0;
        while done < frames {
            while let Some(stamped) = self.queue.pop_due(self.clock) {
                self.execute(stamped.action);
            }
            let n = self.queue.span(self.clock, frames - done);
            self.render_slice(&mut out[done * 2..(done + n) * 2]);
            self.clock += n as u64;
            done += n;
        }
        frames
    }
}

/// A point-in-time control snapshot (see [`Performance::snapshot`]).
#[derive(Debug, Clone, PartialEq)]
pub struct PerformanceSnapshot {
    /// Transport position in frames.
    pub position: u64,
    /// Transport state.
    pub state: TransportState,
    /// Master gain.
    pub master_gain: f32,
    /// Loop range in frames.
    pub loop_range: Option<(u64, u64)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{Adsr, SeqWave};
    use crate::song::{CompileOptions, Song, note};

    fn amp() -> Adsr {
        Adsr {
            a: 0.005,
            d: 0.1,
            s: 0.8,
            r: 0.2,
            punch: 0.0,
        }
    }

    fn demo_program() -> Arc<Program> {
        let mut song = Song::new("perf-demo", 120.0);
        song.add_track("bass", SeqWave::Bass, amp());
        song.add_track("keys", SeqWave::Epiano, amp());
        song.add_pattern("riff", 1, vec![note(0, 4, "C2"), note(8, 4, "G2")]);
        song.add_pattern("stab", 1, vec![note(0, 2, "C4"), note(6, 2, "D#4")]);
        song.arrange_repeat("bass", "riff", 0, 4);
        song.arrange_repeat("keys", "stab", 0, 4);
        song.sections.push(crate::song::Section {
            name: "second".into(),
            bar: 2,
            bars: 2,
        });
        Arc::new(song.compile(&CompileOptions::default()).unwrap())
    }

    fn other_program() -> Arc<Program> {
        let mut song = Song::new("perf-other", 100.0);
        song.add_track("lead", SeqWave::Square, amp());
        song.tracks[0].notes.push(note(0, 16, "A4"));
        Arc::new(song.compile(&CompileOptions::default()).unwrap())
    }

    fn other_program_at(sample_rate: u32) -> Arc<Program> {
        let mut song = Song::new("perf-other-rate", 100.0);
        song.add_track("lead", SeqWave::Square, amp());
        song.tracks[0].notes.push(note(0, 16, "A4"));
        Arc::new(
            song.compile(&CompileOptions {
                sample_rate: Some(sample_rate),
                ..CompileOptions::default()
            })
            .unwrap(),
        )
    }

    fn stinger_doc() -> SoundDoc {
        serde_json::from_str(
            r#"{ "name": "blip", "duration": 0.2, "root": { "type": "mul", "inputs": [
                { "type": "sawtooth", "freq": 880 },
                { "type": "env", "a": 0.0, "d": 0.05, "s": 0.0, "r": 0.01 } ] } }"#,
        )
        .unwrap()
    }

    fn bounce_interleaved(program: &Program) -> Vec<f32> {
        let (l, r) = program.render_stereo();
        let mut out = Vec::with_capacity(l.len() * 2);
        for i in 0..l.len() {
            out.push(l[i]);
            out.push(r[i]);
        }
        out
    }

    fn fill_all(p: &mut Performance, frames: usize, block: usize) -> Vec<f32> {
        let mut got = Vec::with_capacity(frames * 2);
        while got.len() < frames * 2 {
            let take = block.min(frames - got.len() / 2);
            let mut buf = vec![0.0f32; take * 2];
            p.fill(&mut buf);
            got.extend_from_slice(&buf);
        }
        got
    }

    fn bits(s: &[f32]) -> Vec<u32> {
        s.iter().map(|x| x.to_bits()).collect()
    }

    #[test]
    fn plays_byte_identical_to_the_bounce() {
        let program = demo_program();
        let expected = bounce_interleaved(&program);
        let mut p = Performance::new(program.clone());
        assert!(program.is_streamable(), "the demo streams natively");
        p.schedule(Command::Play, At::Immediate).unwrap();
        for block in [1usize, 7, 64, 333, 4096] {
            let mut p = Performance::new(program.clone());
            p.schedule(Command::Play, At::Immediate).unwrap();
            let got = fill_all(&mut p, expected.len() / 2, block);
            assert_eq!(bits(&got), bits(&expected), "block size {block} diverged");
        }
    }

    #[test]
    fn a_prepared_position_is_rechecked_against_an_intervening_swap() {
        let target = other_program();
        let mut p = Performance::new(demo_program());
        let stop = PositionChange::Stop;
        let job = p.playback_at(16).preparation(&stop).unwrap();
        let audio = job.run();
        // A different control thread inserts a replacement before the stop.
        p.swap_to(target.clone(), At::Frame(8)).unwrap();
        let new_job = p
            .playback_at(16)
            .prepare_position(&stop, &mut Some((job, audio)))
            .unwrap_err();
        // The replacement has its own restart state and stays streamed.
        let audio = new_job.run();
        assert!(
            p.playback_at(16)
                .prepare_position(&stop, &mut Some((new_job, audio)))
                .is_ok()
        );
        assert!(matches!(
            p.playback_at(16).source,
            playback::SongSource::Stream { .. }
        ));
        assert!(Arc::ptr_eq(&p.playback_at(16).program, &target));
    }

    #[test]
    fn a_stream_stops_at_the_exact_program_end_inside_a_block() {
        let mut program = other_program();
        let edited = Arc::make_mut(&mut program);
        // An oscillator would continue past the finite document if the block
        // were handed to the free-running stream in its entirety.
        edited.doc.root = serde_json::from_str(r#"{"type":"sine","freq":440}"#).unwrap();
        edited.hash = edited.computed_hash();
        edited.verify().unwrap();
        let mut p = Performance::new(program);
        let frames = p.transport().length_frames() as usize;
        p.schedule(Command::Play, At::Immediate).unwrap();
        let audio = fill_all(&mut p, frames + 128, frames + 128);
        assert!(audio[..frames * 2].iter().any(|&x| x != 0.0));
        assert!(audio[frames * 2..].iter().all(|&x| x == 0.0));
        assert_eq!(p.transport().state(), TransportState::Stopped);
    }

    #[test]
    fn commands_at_the_exclusive_end_wait_together() {
        let mut p = Performance::new(demo_program());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.schedule(Command::Pause, At::Frame(17)).unwrap();
        p.schedule(Command::Play, At::Frame(17)).unwrap();
        p.fill(&mut [0.0; 34]);
        p.fill(&mut []);
        assert_eq!(p.queue_depth(), 2);
        assert_eq!(p.transport().state(), TransportState::Playing);
        p.fill(&mut [0.0; 2]);
        assert_eq!(p.metrics().commands_executed, 3);
        assert_eq!(p.transport().position_frames(), 18);
    }

    #[test]
    fn scheduled_gain_lands_on_the_exact_frame() {
        let program = demo_program();
        let expected = bounce_interleaved(&program);
        let at = 10_000usize;
        let mut p = Performance::new(program);
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.schedule(Command::SetGain(0.0), At::Frame(at as u64))
            .unwrap();
        let got = fill_all(&mut p, expected.len() / 2, 512);
        // Before the command: byte-identical to the bounce.
        assert_eq!(bits(&got[..at * 2]), bits(&expected[..at * 2]));
        // Well after it (past the ramp and its block-boundary wind-down):
        // silence.
        let tail_rms: f32 = {
            let start = (at + 1_024) * 2;
            let sum: f32 = got[start..].iter().map(|x| x * x).sum();
            (sum / (got.len() - start) as f32).sqrt()
        };
        assert_eq!(tail_rms, 0.0, "gain 0 after the ramp");
        assert_eq!(p.metrics().commands_executed, 2);
    }

    #[test]
    fn seek_and_loop_reproduce_the_bounce_region() {
        let program = demo_program();
        let expected = bounce_interleaved(&program);
        // Seek to bar 2 (beat 8, 4 s at 120 BPM — wait: 8 beats × 0.5 s = 4 s;
        // the demo is longer than that? length is 4 bars + tail).
        let bar2 = {
            let t = Transport::for_program(&program);
            t.frame_at_bar(2) as usize
        };
        let mut p = Performance::new(program.clone());
        p.schedule(Command::SeekBar(2), At::Immediate).unwrap();
        p.schedule(Command::Play, At::Immediate).unwrap();
        let got = fill_all(&mut p, 8_000, 512);
        assert_eq!(bits(&got), bits(&expected[bar2 * 2..(bar2 + 8_000) * 2]));
        // Loop bars 1..2: the wrapped second pass repeats the region.
        let mut p = Performance::new(program);
        p.schedule(Command::SetLoopBars(1, 2), At::Immediate)
            .unwrap();
        p.schedule(Command::SeekBar(1), At::Immediate).unwrap();
        p.schedule(Command::Play, At::Immediate).unwrap();
        let bar1 = {
            let t = Transport::for_program(p.program());
            t.frame_at_bar(1) as usize
        };
        let span = bar2 - bar1;
        let got = fill_all(&mut p, span + 2_000, 256);
        assert_eq!(
            bits(&got[..2_000 * 2]),
            bits(&expected[bar1 * 2..(bar1 + 2_000) * 2]),
            "first pass"
        );
        assert_eq!(
            bits(&got[span * 2..(span + 2_000) * 2]),
            bits(&expected[bar1 * 2..(bar1 + 2_000) * 2]),
            "the wrapped pass repeats the loop region exactly"
        );
    }

    #[test]
    fn section_transition_lands_on_the_section_bar() {
        let program = demo_program();
        let expected = bounce_interleaved(&program);
        let bar2 = {
            let t = Transport::for_program(&program);
            t.frame_at_bar(2) as usize
        };
        let mut p = Performance::new(program);
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.transition_to_section("second", At::Frame(5_000)).unwrap();
        let got = fill_all(&mut p, 12_000, 512);
        assert_eq!(
            bits(&got[5_000 * 2..7_000 * 2]),
            bits(&expected[bar2 * 2..(bar2 + 2_000) * 2]),
            "post-transition audio is the section's first bar"
        );
        // An unknown section is a structured error, not a silence.
        let mut p = Performance::new(demo_program());
        assert!(p.transition_to_section("nope", At::Immediate).is_err());

        let mut p = Performance::new(other_program());
        p.swap_to(demo_program(), At::Frame(100)).unwrap();
        assert!(p.transition_to_section("second", At::Frame(99)).is_err());
        p.transition_to_section("second", At::Frame(100)).unwrap();
        fill_all(&mut p, 101, 101);
        assert_eq!(p.transport().position_frames(), bar2 as u64 + 1);
    }

    #[test]
    fn master_gain_scales_swap_tails_and_stingers() {
        let program = other_program();
        let target = demo_program();
        let mix = |gain| {
            let mut p = Performance::new(program.clone());
            p.schedule(Command::Play, At::Immediate).unwrap();
            p.schedule(Command::SetGain(gain), At::Immediate).unwrap();
            fill_all(&mut p, GAIN_RAMP_FRAMES as usize + 1, 17);
            p.swap_to(target.clone(), At::Immediate).unwrap();
            p.stinger(&stinger_doc(), 1.0, At::Immediate).unwrap();
            fill_all(&mut p, SWAP_FADE_FRAMES as usize + 64, 17)
        };
        let reference = mix(1.0);
        assert!(reference.iter().any(|&sample| sample != 0.0));
        for gain in [0.0, 0.25] {
            let expected: Vec<_> = reference.iter().map(|sample| sample * gain).collect();
            assert_eq!(mix(gain), expected);
        }
    }

    #[test]
    fn nonfinite_gain_controls_do_not_poison_a_running_ramp() {
        let program = demo_program();
        let play = |invalid: bool| {
            let mut p = Performance::new(program.clone());
            p.schedule(Command::Play, At::Immediate).unwrap();
            p.schedule(Command::SetGain(0.25), At::Frame(32)).unwrap();
            if invalid {
                for (i, value) in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY]
                    .into_iter()
                    .enumerate()
                {
                    p.schedule(Command::SetGain(value), At::Frame(33 + i as u64))
                        .unwrap();
                }
            }
            let audio = fill_all(&mut p, 1024, 37);
            let mut snapshot = p.snapshot();
            snapshot.master_gain = f32::NAN;
            p.apply_snapshot(&snapshot);
            assert_eq!(p.snapshot().master_gain, 0.25);
            audio
        };
        assert_eq!(play(true), play(false));
    }

    #[test]
    fn an_incomplete_stinger_frame_does_not_keep_the_voice_alive() {
        let mut p = Performance::new(demo_program());
        let samples: Arc<[f32]> = Arc::from([0.2, 0.4, 0.9]);
        p.schedule(
            Command::Stinger {
                samples: samples.clone(),
                gain: 1.0,
            },
            At::Immediate,
        )
        .unwrap();
        let mut block = [f32::NAN; 5];
        assert_eq!(p.fill(&mut block), 2);
        assert_eq!(block, [0.2, 0.4, 0.0, 0.0, 0.0]);
        assert_eq!(Arc::strong_count(&samples), 1);
    }

    #[test]
    fn stinger_fires_on_the_exact_beat() {
        let program = demo_program();
        let stinger = stinger_doc();
        // Beat 4 at 120 BPM = 2 s = frame 88 200 at 44 100.
        let at = {
            let t = Transport::for_program(&program);
            t.frame_at_beat(4.0) as usize
        };
        let mut p = Performance::new(program.clone());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.stinger(&stinger, 1.0, At::Beat(4.0)).unwrap();
        let got = fill_all(&mut p, at + 4_000, 512);
        // The stinger's first sample lands exactly on the beat (the blip's
        // env has a 0 attack, so the onset is immediate and large).
        let before = &got[(at - 8) * 2..at * 2];
        let after = &got[at * 2..(at + 64) * 2];
        let bmax = before.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let amax = after.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(amax > bmax, "the stinger onset lands on the beat");
        // The onset lands within the beat's first frames (the blip's env has
        // a 0 attack, so sample 0 is 0 and the saw is audible immediately).
        let mix_window = &got[at * 2..(at + 64) * 2];
        let bounce = bounce_interleaved(&program);
        let diverges = mix_window
            .iter()
            .zip(&bounce[at * 2..(at + 64) * 2])
            .any(|(a, b)| (a - b).abs() > 1e-6);
        assert!(diverges, "the mix at the beat carries the stinger");
        assert_eq!(p.metrics().stingers_fired, 1);
    }

    #[test]
    fn swapping_a_signal_onto_itself_does_not_double_its_level() {
        let program = other_program();
        let reference = bounce_interleaved(&program);
        let n = SWAP_FADE_FRAMES as usize + 17;
        assert!(reference[..2 * n].iter().any(|x| x.abs() > 0.01));
        for state in [None, Some(Command::Play), Some(Command::Pause)] {
            let mut p = Performance::new(program.clone());
            if let Some(command) = state {
                p.schedule(command, At::Immediate).unwrap();
            }
            p.swap_to(program.clone(), At::Immediate).unwrap();
            let actual = fill_all(&mut p, n, 137);
            for (i, (a, b)) in actual.iter().zip(&reference).enumerate() {
                assert!((a - b).abs() <= f32::EPSILON, "sample {i}: {a} vs {b}");
            }
        }
    }

    #[test]
    fn swapping_a_paused_program_cannot_restart_its_tail() {
        let target = other_program();
        let mut p = Performance::new(demo_program());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.schedule(Command::Pause, At::Frame(300)).unwrap();
        p.swap_to(target.clone(), At::Frame(420)).unwrap();
        let actual = fill_all(&mut p, 1700, 313);
        let reference = bounce_interleaved(&target);
        assert_eq!(bits(&actual[840..]), bits(&reference[..actual.len() - 840]));
    }

    #[test]
    fn swap_crossfades_deterministically() {
        let run = || {
            let mut p = Performance::new(demo_program());
            p.schedule(Command::Play, At::Immediate).unwrap();
            p.swap_to(other_program(), At::Frame(20_000)).unwrap();
            fill_all(&mut p, 60_000, 512)
        };
        let a = run();
        let b = run();
        assert_eq!(bits(&a), bits(&b), "the swap is deterministic");
        // Click-free: no outlier discontinuity at the swap point (the
        // crossfade blends the two programs).
        let window = &a[19_000 * 2..21_500 * 2];
        let max_step = window
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_step < 1.5, "no click at the swap ({max_step})");
        assert_eq!(Performance::new(demo_program()).metrics().swaps, 0);
    }

    #[test]
    fn capture_and_replay_reproduces_the_take() {
        let program = demo_program();
        let scripted = |p: &mut Performance| {
            p.schedule(Command::Play, At::Immediate).unwrap();
            p.schedule(Command::SetGain(0.5), At::Frame(8_000)).unwrap();
            p.schedule(Command::SeekBar(1), At::Frame(12_000)).unwrap();
            p.schedule(Command::SetGain(1.0), At::Frame(16_000))
                .unwrap();
        };
        let mut p = Performance::new(program.clone());
        p.start_capture();
        scripted(&mut p);
        let captured = p.stop_capture();
        assert_eq!(captured.len(), 4);
        let take_a = fill_all(&mut p, 40_000, 512);

        let mut q = Performance::new(program);
        q.replay(&captured);
        let take_b = fill_all(&mut q, 40_000, 512);
        assert_eq!(bits(&take_a), bits(&take_b), "replay reproduces the take");
    }

    #[test]
    fn captured_stinger_replays_on_a_fresh_performance() {
        let program = demo_program();
        let mut p = Performance::new(program.clone());
        p.start_capture();
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.stinger(&stinger_doc(), 0.75, At::Frame(1_000)).unwrap();
        let captured = p.stop_capture();
        let take_a = fill_all(&mut p, 12_000, 333);

        let mut q = Performance::new(program);
        q.replay(&captured);
        let take_b = fill_all(&mut q, 12_000, 512);
        assert_eq!(bits(&take_a), bits(&take_b));
        assert_eq!(q.metrics().stingers_fired, 1);
    }

    #[test]
    fn musical_deadlines_are_relative_to_the_current_transport() {
        let mut p = Performance::new(demo_program());
        p.schedule(Command::Play, At::Immediate).unwrap();
        fill_all(&mut p, 1_000, 512);
        p.schedule(Command::Pause, At::Immediate).unwrap();
        fill_all(&mut p, 5_000, 512);
        assert_eq!(p.clock(), 6_000);
        assert_eq!(p.transport().position_frames(), 1_000);

        let next_beat = p.transport().frame_at_beat(1.0);
        p.schedule(Command::SetGain(0.5), At::NextBeat).unwrap();
        let queued = p.queue.last().unwrap();
        assert_eq!(queued.at, 6_000 + next_beat - 1_000);
    }

    #[test]
    fn swap_rejects_a_different_sample_rate_in_core() {
        let mut p = Performance::new(demo_program());
        let err = p
            .swap_to(other_program_at(48_000), At::Immediate)
            .unwrap_err();
        assert!(matches!(err, PerformanceError::BadProgram(_)));
        assert_eq!(p.program().doc.sample_rate, 44_100);
    }

    #[test]
    fn scheduling_and_replay_validate_swaps_before_admission() {
        let original = demo_program();
        let mut p = Performance::new(original.clone());
        p.start_capture();
        let mut edited = other_program();
        Arc::make_mut(&mut edited).hash ^= 1;
        let invalid = [other_program_at(48_000), edited];
        for target in &invalid {
            assert!(matches!(
                p.schedule(Command::Swap(target.clone()), At::Immediate),
                Err(PerformanceError::BadProgram(_))
            ));
        }
        assert_eq!(p.queue_depth(), 0);
        let commands = [
            Command::Swap(invalid[0].clone()),
            Command::Swap(invalid[1].clone()),
            Command::Play,
        ];
        let replay: Vec<_> = commands
            .into_iter()
            .enumerate()
            .map(|(i, command)| TimestampedCommand {
                at_frame: 0,
                seq: i as u64,
                command,
            })
            .collect();
        p.replay(&replay);
        assert!(p.stop_capture().is_empty());
        assert_eq!(p.queue_depth(), 1);
        fill_all(&mut p, 8, 8);
        assert!(Arc::ptr_eq(p.program(), &original));
        assert!(p.transport().is_playing());
        let metrics = p.metrics();
        assert_eq!(metrics.commands_dropped, 2);
        assert_eq!(metrics.commands_executed, 1);
        assert_eq!(metrics.queue_depth_max, 1);
    }

    #[test]
    fn a_queued_loop_uses_the_program_playing_at_its_frame() {
        let original = demo_program();
        let target = other_program();
        let bar = Transport::for_program(&target).frame_at_bar(1) as usize;
        let expected = bounce_interleaved(&target);
        // A swap can be inserted before an already queued loop. On a tie,
        // only a loop submitted after the swap belongs to the new program.
        for (swap_first, loop_frame, loops) in
            [(false, 51, true), (true, 50, true), (false, 50, false)]
        {
            let mut p = Performance::new(original.clone());
            p.start_capture();
            let swap = Command::Swap(target.clone());
            if swap_first {
                p.schedule(swap.clone(), At::Frame(50)).unwrap();
            }
            p.schedule(Command::SetLoopBars(0, 1), At::Frame(loop_frame))
                .unwrap();
            if !swap_first {
                p.schedule(swap, At::Frame(50)).unwrap();
            }
            let captured = p.stop_capture();
            let got = fill_all(&mut p, 50 + bar + 128, 333);
            assert_eq!(p.transport().loop_range().is_some(), loops);
            let pos = if loops { 0 } else { bar };
            assert_eq!(
                bits(&got[(50 + bar) * 2..]),
                bits(&expected[pos * 2..(pos + 128) * 2])
            );
            let mut replay = Performance::new(original.clone());
            replay.replay(&captured);
            assert_eq!(bits(&fill_all(&mut replay, got.len() / 2, 512)), bits(&got));
        }
    }

    #[test]
    fn a_prepared_stinger_rechecks_capacity_after_other_submissions() {
        let mut p = Performance::new(other_program());
        let deadline = p.command_deadline(&At::NextBeat).unwrap();
        let command = Command::render_stinger(&stinger_doc(), p.sample_rate, 0.5);
        for _ in 0..COMMAND_QUEUE_CAP {
            p.schedule(Command::Play, At::Frame(deadline)).unwrap();
        }
        assert_eq!(
            p.schedule(command, At::Frame(deadline)),
            Err(PerformanceError::QueueFull)
        );
        assert_eq!(
            p.command_deadline(&At::NextBeat),
            Err(PerformanceError::QueueFull)
        );
        assert_eq!(p.metrics().commands_dropped, 2);
        assert_eq!(p.queue_depth(), COMMAND_QUEUE_CAP);
    }

    #[test]
    fn a_full_queue_rejects_and_counts() {
        let mut p = Performance::new(demo_program());
        for i in 0..COMMAND_QUEUE_CAP {
            p.schedule(Command::SetGain(0.5), At::Frame(1_000_000 + i as u64))
                .unwrap();
        }
        let err = p.schedule(Command::Play, At::Immediate).unwrap_err();
        assert_eq!(err, PerformanceError::QueueFull);
        assert_eq!(p.metrics().commands_dropped, 1);
        assert_eq!(p.queue_depth(), COMMAND_QUEUE_CAP);
    }

    #[test]
    fn snapshot_restores_the_control_state() {
        let mut p = Performance::new(demo_program());
        p.schedule(Command::Play, At::Immediate).unwrap();
        fill_all(&mut p, 10_000, 512);
        let snap = p.snapshot();
        let take_a = fill_all(&mut p, 4_000, 512);
        p.apply_snapshot(&snap);
        let take_b = fill_all(&mut p, 4_000, 512);
        assert_eq!(
            bits(&take_a),
            bits(&take_b),
            "the snapshot replays the position"
        );

        let mut stopped = Performance::new(demo_program());
        stopped.active.transport.seek_frame(12_345);
        let snap = stopped.snapshot();
        stopped.apply_snapshot(&snap);
        assert_eq!(stopped.transport().state(), TransportState::Stopped);
        assert_eq!(stopped.transport().position_frames(), 12_345);
    }

    #[test]
    fn gain_ride_and_swap_fade_are_block_size_invariant() {
        // The ramp and crossfade advance per frame, so any blocking yields
        // the same bytes (the threaded soak hammers this across threads).
        let run_gain = |block: usize| {
            let mut p = Performance::new(demo_program());
            p.schedule(Command::Play, At::Immediate).unwrap();
            p.schedule(Command::SetGain(0.5), At::Frame(1_000)).unwrap();
            p.schedule(Command::SetGain(1.0), At::Frame(1_500)).unwrap();
            fill_all(&mut p, 8_000, block)
        };
        for block in [1usize, 7, 333, 512, 4096] {
            assert_eq!(
                bits(&run_gain(block)),
                bits(&run_gain(512)),
                "gain ride diverged at block size {block}"
            );
        }
        let run_swap = |block: usize| {
            let mut p = Performance::new(demo_program());
            p.schedule(Command::Play, At::Immediate).unwrap();
            p.swap_to(other_program(), At::Frame(1_000)).unwrap();
            fill_all(&mut p, 8_000, block)
        };
        for block in [1usize, 7, 333, 512, 4096] {
            assert_eq!(
                bits(&run_swap(block)),
                bits(&run_swap(512)),
                "swap crossfade diverged at block size {block}"
            );
        }
    }
}
