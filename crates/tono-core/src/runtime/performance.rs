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
mod schedule;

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
mod tests;
