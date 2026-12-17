//! Resolve transport positions and queue commands on the render clock.
use super::{
    At, COMMAND_QUEUE_CAP, Command, Performance, PerformanceControl, PerformanceError, Playback,
    PositionChange, Program, QueuedAction, SoundDoc, TimestampedCommand,
};
use std::sync::Arc;

impl Performance {
    /// Resolve an [`At`] to an absolute frame, now.
    pub(super) fn resolve(&self, at: &At) -> Result<u64, PerformanceError> {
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

    pub(super) fn require_queue_room(&mut self) -> Result<(), PerformanceError> {
        if self.queue.len() < COMMAND_QUEUE_CAP {
            return Ok(());
        }
        self.metrics.commands_dropped += 1;
        Err(PerformanceError::QueueFull)
    }

    /// Find the program in effect when a new command fires. At equal frames
    /// every already queued command precedes the new one.
    pub(super) fn playback_at(&mut self, frame: u64) -> &mut Playback {
        self.queue
            .iter_mut()
            .rev()
            .find_map(|entry| match &mut entry.action {
                QueuedAction::Swap(next) if entry.at <= frame => Some(next.as_mut()),
                _ => None,
            })
            .unwrap_or(&mut self.active)
    }

    pub(super) fn push(
        &mut self,
        frame: u64,
        action: QueuedAction,
        command: &Command,
        record: bool,
    ) -> u64 {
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

    /// Schedule a stinger: render the doc NOW — the fire inside [`fill`](super::AudioSource::fill)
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

    pub(super) fn cancel_section_transitions(&mut self) {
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
}
