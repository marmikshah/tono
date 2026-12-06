//! Schedule with short access to the render state, even when preparing a long score.

use std::collections::HashSet;
use std::ops::ControlFlow::{self, Break, Continue};
use std::sync::{Arc, Mutex};

use super::playback::{Playback, PositionChange, Preparation, PreparedAudio};
use super::{
    At, Command, OneShot, Performance, PerformanceError, PerformanceSnapshot, Program,
    QueuedAction, Tween,
};
use crate::runtime::Pump;

/// Control a performance while another thread feeds its sample ring. Preparing
/// a loop, a seek or a replacement program leaves the pump
/// available. Deadlines missed during preparation land at the next available frame.
pub struct PerformanceControl<'a>(Access<'a>);

enum Access<'a> {
    Direct(&'a mut Performance),
    Shared(&'a Mutex<Pump<Performance>>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Submission {
    Schedule,
    Transition,
    Replay,
}

impl<'a> PerformanceControl<'a> {
    /// Borrow the same pump that the output thread uses to render ahead.
    pub fn new(pump: &'a Mutex<Pump<Performance>>) -> Self {
        Self(Access::Shared(pump))
    }

    pub(super) fn direct(performance: &'a mut Performance) -> Self {
        Self(Access::Direct(performance))
    }

    fn with<T>(&mut self, deadline: u64, f: impl FnOnce(&mut Performance, u64) -> T) -> T {
        match &mut self.0 {
            Access::Direct(perf) => f(perf, deadline),
            Access::Shared(shared) => {
                let mut pump = shared.lock().unwrap_or_else(|err| err.into_inner());
                let frame = deadline.max(pump.clock);
                f(&mut pump, frame)
            }
        }
    }

    /// Schedule a command against the current transport.
    pub fn schedule(&mut self, command: Command, at: At) -> Result<u64, PerformanceError> {
        let deadline = self.with(0, |perf, _| perf.resolve(&at))?;
        self.submit(&command, deadline, Submission::Schedule)
    }

    /// Replace pending section transitions after the new destination has been prepared.
    pub fn transition_to_section(&mut self, name: &str, at: At) -> Result<u64, PerformanceError> {
        let deadline = self.with(0, |perf, _| perf.resolve(&at))?;
        self.submit(
            &Command::SeekSection(name.to_owned()),
            deadline,
            Submission::Transition,
        )
    }

    // Read only the immutable preparation inputs under the lock. Recheck them
    // when returning so a concurrent submission or swap cannot use stale audio.
    fn with_preparation<T>(
        &mut self,
        frame: u64,
        mut attempt: impl FnMut(
            &mut Performance,
            u64,
            &mut Option<(Preparation, PreparedAudio)>,
        ) -> ControlFlow<T, Preparation>,
    ) -> T {
        let mut ready = None;
        loop {
            match self.with(frame, |perf, frame| attempt(perf, frame, &mut ready)) {
                Break(result) => return result,
                Continue(job) => {
                    let audio = job.run();
                    ready = Some((job, audio));
                }
            }
        }
    }

    pub(super) fn submit(
        &mut self,
        command: &Command,
        deadline: u64,
        submission: Submission,
    ) -> Result<u64, PerformanceError> {
        let record = submission != Submission::Replay;
        let transition = submission == Submission::Transition;
        if let Command::Swap(program) = command {
            return self.swap(program, deadline, record);
        }
        self.with_preparation(deadline, |perf, frame, ready| {
            if transition
                && let Command::SeekSection(name) = command
                && perf.playback_at(frame).section_frame(name).is_none()
            {
                return Break(Err(PerformanceError::UnknownPosition(name.clone())));
            }
            // A replacement transition can take its predecessor's slot in a full queue.
            if !(transition
                && perf.queue.iter().any(|entry| {
                    matches!(
                        entry.action,
                        QueuedAction::Position(PositionChange::Section(_))
                    )
                }))
                && let Err(err) = perf.require_queue_room()
            {
                return Break(Err(err));
            }
            let action = match command {
                Command::Play => QueuedAction::Play,
                Command::Pause => QueuedAction::Pause,
                Command::Stop => QueuedAction::Position(PositionChange::Stop),
                Command::SeekBeat(beat) => QueuedAction::Position(PositionChange::Beat(*beat)),
                Command::SeekBar(bar) => QueuedAction::Position(PositionChange::Bar(*bar)),
                Command::SeekSection(name) => {
                    QueuedAction::Position(PositionChange::Section(name.clone()))
                }
                Command::SetLoopBars(start, end) => {
                    QueuedAction::Position(PositionChange::Loop(*start, *end))
                }
                Command::ClearLoop => QueuedAction::ClearLoop,
                Command::SetGain(gain) => QueuedAction::Gain(*gain),
                Command::Stinger { samples, gain } => {
                    let pending = perf
                        .queue
                        .iter()
                        .filter(|c| matches!(c.action, QueuedAction::Stinger(_)))
                        .count();
                    perf.stingers.reserve(pending + 1);
                    QueuedAction::Stinger(OneShot::new(
                        samples.clone(),
                        *gain,
                        Tween::ms(2.0, perf.sample_rate),
                    ))
                }
                Command::Swap(_) => unreachable!("swaps prepare their own playback"),
            };
            if let QueuedAction::Position(change) = &action
                && let Err(work) = perf.playback_at(frame).prepare_position(change, ready)
            {
                return Continue(work);
            }
            if transition {
                perf.cancel_section_transitions();
            }
            Break(Ok(perf.push(frame, action, command, record)))
        })
    }

    fn swap(
        &mut self,
        program: &Arc<Program>,
        deadline: u64,
        record: bool,
    ) -> Result<u64, PerformanceError> {
        let sample_rate = self.with(deadline, |perf, _| {
            perf.require_queue_room().map(|()| perf.sample_rate)
        })?;
        program
            .verify()
            .map_err(|err| PerformanceError::BadProgram(err.to_string()))?;
        if program.doc.sample_rate != sample_rate {
            return Err(PerformanceError::BadProgram(format!(
                "sample rate mismatch — performance is {sample_rate} Hz, program is {} Hz",
                program.doc.sample_rate
            )));
        }
        let mut next = Box::new(Playback::new(program.clone()));
        let mut prepared = HashSet::new();
        loop {
            // An earlier swap changes the program later position commands act on.
            // Equal-frame commands already in the queue precede this swap.
            let pending = self.with(deadline, |perf, frame| {
                if let Err(err) = perf.require_queue_room() {
                    return Break(Err(err));
                }
                let changes: Vec<_> = perf
                    .queue
                    .iter()
                    .filter(|entry| entry.at > frame)
                    .take_while(|entry| !matches!(entry.action, QueuedAction::Swap(_)))
                    .filter_map(|entry| match &entry.action {
                        QueuedAction::Position(change) if !prepared.contains(&entry.seq) => {
                            Some((entry.seq, change.clone()))
                        }
                        _ => None,
                    })
                    .collect();
                if changes.is_empty() {
                    return Break(Ok(perf.push(
                        frame,
                        QueuedAction::Swap(next),
                        &Command::Swap(program.clone()),
                        record,
                    )));
                }
                Continue((next, changes))
            });
            match pending {
                Break(result) => return result,
                Continue((playback, changes)) => {
                    next = playback;
                    for (seq, change) in changes {
                        if let Some(job) = next.preparation(&change) {
                            next.install(job.run());
                        }
                        prepared.insert(seq);
                    }
                }
            }
        }
    }

    /// Restore control state, preparing random access outside the pump lock.
    pub fn apply_snapshot(&mut self, snapshot: &PerformanceSnapshot) {
        self.with_preparation(0, |perf, _, ready| {
            if let Err(work) = perf
                .active
                .prepare_position(&PositionChange::Frame(snapshot.position), ready)
            {
                return Continue(work);
            }
            perf.restore_snapshot(snapshot);
            Break(())
        });
    }
}
