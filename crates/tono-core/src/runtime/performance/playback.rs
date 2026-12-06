//! Playback state and the control-side preparation needed for random access.

use std::sync::Arc;

use super::{Program, StreamSource, Transport};

#[derive(Clone)]
pub(super) enum PositionChange {
    Stop,
    Frame(u64),
    Beat(f64),
    Bar(u32),
    Section(String),
    Loop(u32, u32),
}

pub(super) struct Playback {
    pub(super) program: Arc<Program>,
    pub(super) transport: Transport,
    pub(super) source: SongSource,
}

impl Playback {
    pub(super) fn new(program: Arc<Program>) -> Self {
        let transport = Transport::for_program(&program);
        let source = match StreamSource::from_doc(&program.doc) {
            Some(stream) => SongSource::Stream {
                cursor: Box::new(stream.fork()),
                origin: Arc::new(stream),
                rewind: None,
                window: None,
            },
            None => {
                let (left, right) = program.render_stereo();
                SongSource::Buffer(StereoBuffer {
                    left,
                    right,
                    pos: 0,
                })
            }
        };
        Self {
            program,
            transport,
            source,
        }
    }

    /// Describe work using only immutable frame-zero state. The host may keep
    /// rendering with the current cursor while this work runs.
    pub(super) fn preparation(&self, change: &PositionChange) -> Option<Preparation> {
        let SongSource::Stream {
            origin,
            window,
            rewind,
            ..
        } = &self.source
        else {
            return None;
        };
        let kind = match change {
            PositionChange::Section(name) if self.section_frame(name).is_none() => return None,
            PositionChange::Stop if window.is_none() && rewind.is_none() => PrepareKind::Rewind,
            PositionChange::Loop(first, last) => {
                let start = self.transport.frame_at_bar(*first);
                let end = self.transport.frame_at_bar(*last);
                if start >= end || end > self.transport.length_frames() {
                    return None;
                }
                if window.is_none() && rewind.is_none() {
                    PrepareKind::Loop(start as usize, end as usize)
                } else {
                    PrepareKind::Buffer(self.program.doc.frame_count())
                }
            }
            _ => PrepareKind::Buffer(self.program.doc.frame_count()),
        };
        Some(Preparation {
            origin: origin.clone(),
            kind,
        })
    }

    /// Recheck the selected playback and cache mode after off-thread work.
    /// A queued swap or another control may have changed either in the meantime.
    pub(super) fn prepare_position(
        &mut self,
        change: &PositionChange,
        ready: &mut Option<(Preparation, PreparedAudio)>,
    ) -> Result<(), Preparation> {
        let Some(need) = self.preparation(change) else {
            return Ok(());
        };
        if ready
            .as_ref()
            .is_some_and(|(prepared, _)| prepared.matches(&need))
        {
            let (_, audio) = ready.take().expect("the preparation matched");
            self.install(audio);
            Ok(())
        } else {
            Err(need)
        }
    }

    pub(super) fn install(&mut self, audio: PreparedAudio) {
        let SongSource::Stream { rewind, window, .. } = &mut self.source else {
            return;
        };
        match audio {
            PreparedAudio::Rewind(cursor) => *rewind = Some(cursor),
            PreparedAudio::Loop(region) => *window = Some(region),
            PreparedAudio::Buffer(mut samples) => {
                samples.seek(self.transport.position_frames());
                self.source = SongSource::Buffer(samples);
            }
        }
    }

    pub(super) fn section_frame(&self, name: &str) -> Option<u64> {
        self.program
            .meta
            .sections
            .iter()
            .find(|s| s.name == name)
            .map(|section| self.transport.frame_at_bar(section.bar))
    }

    /// Split a block at loop boundaries so the next sample comes from the
    /// wrapped playhead even when the host changes its block size.
    pub(super) fn fill(&mut self, left: &mut [f32], right: &mut [f32]) {
        let mut done = 0;
        while self.transport.is_playing() && done < left.len() {
            let remaining = left.len() - done;
            let end = self
                .transport
                .loop_range()
                .map_or(self.transport.length_frames(), |(_, end)| end);
            let n = end
                .saturating_sub(self.transport.position_frames())
                .min(remaining as u64) as usize;
            self.source
                .fill(&mut left[done..done + n], &mut right[done..done + n]);
            done += n;
            if self.transport.advance(n as u64).wrapped {
                self.source.seek(self.transport.position_frames());
            }
        }
        left[done..].fill(0.0);
        right[done..].fill(0.0);
    }

    pub(super) fn apply(&mut self, change: PositionChange) {
        let frame = match change {
            PositionChange::Stop => {
                self.transport.stop();
                if let SongSource::Stream { cursor, rewind, .. } = &mut self.source {
                    // An isolated stop owns a fresh cursor. Overlapping position
                    // changes can use the finite random-access buffer.
                    *cursor = rewind.take().expect("a streamed stop was prepared");
                    return;
                }
                0
            }
            PositionChange::Frame(frame) => frame,
            PositionChange::Beat(beat) => self.transport.frame_at_beat(beat),
            PositionChange::Bar(bar) => self.transport.frame_at_bar(bar),
            PositionChange::Section(name) => {
                let Some(frame) = self.section_frame(&name) else {
                    return;
                };
                frame
            }
            PositionChange::Loop(start, end) => {
                self.transport.set_loop_bars(start, end);
                return;
            }
        };
        self.seek_frame(frame);
    }

    pub(super) fn seek_frame(&mut self, frame: u64) {
        self.transport.seek_frame(frame);
        self.source.seek(self.transport.position_frames());
    }
}

pub(super) struct StereoBuffer {
    left: Vec<f32>,
    right: Vec<f32>,
    pos: usize,
}

impl StereoBuffer {
    fn render(stream: &mut StreamSource, frames: usize) -> Self {
        let mut left = vec![0.0; frames];
        let mut right = vec![0.0; frames];
        stream.fill_stereo(&mut left, &mut right);
        Self {
            left,
            right,
            pos: 0,
        }
    }

    fn seek(&mut self, frame: u64) {
        self.pos = frame.min(self.left.len() as u64) as usize;
    }

    fn read(&mut self, left: &mut [f32], right: &mut [f32]) -> usize {
        let n = left.len().min(self.left.len() - self.pos);
        left[..n].copy_from_slice(&self.left[self.pos..self.pos + n]);
        right[..n].copy_from_slice(&self.right[self.pos..self.pos + n]);
        self.pos += n;
        n
    }
}

pub(super) struct LoopWindow {
    start: usize,
    audio: StereoBuffer,
    reading: bool,
    /// Ready at the end of the loop. Clearing the loop mid-pass can finish
    /// the cached region and continue streaming from exactly its end.
    after: Box<StreamSource>,
}

pub(super) enum SongSource {
    Stream {
        cursor: Box<StreamSource>,
        origin: Arc<StreamSource>,
        rewind: Option<Box<StreamSource>>,
        window: Option<LoopWindow>,
    },
    Buffer(StereoBuffer),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrepareKind {
    Rewind,
    Loop(usize, usize),
    Buffer(usize),
}

pub(super) struct Preparation {
    origin: Arc<StreamSource>,
    kind: PrepareKind,
}

pub(super) enum PreparedAudio {
    Rewind(Box<StreamSource>),
    Loop(LoopWindow),
    Buffer(StereoBuffer),
}

impl Preparation {
    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.origin, &other.origin) && self.kind == other.kind
    }

    pub(super) fn run(&self) -> PreparedAudio {
        let mut cursor = Box::new(self.origin.fork());
        match self.kind {
            PrepareKind::Rewind => PreparedAudio::Rewind(cursor),
            PrepareKind::Buffer(frames) => {
                PreparedAudio::Buffer(StereoBuffer::render(&mut cursor, frames))
            }
            PrepareKind::Loop(start, end) => {
                let mut left = [0.0; 1024];
                let mut right = [0.0; 1024];
                let mut remaining = start;
                while remaining > 0 {
                    let n = remaining.min(left.len());
                    cursor.fill_stereo(&mut left[..n], &mut right[..n]);
                    remaining -= n;
                }
                let audio = StereoBuffer::render(&mut cursor, end - start);
                PreparedAudio::Loop(LoopWindow {
                    start,
                    audio,
                    reading: false,
                    after: cursor,
                })
            }
        }
    }
}

impl SongSource {
    pub(super) fn fill(&mut self, left: &mut [f32], right: &mut [f32]) {
        match self {
            Self::Stream { cursor, window, .. } => {
                if let Some(region) = window
                    && region.reading
                {
                    let n = region.audio.read(left, right);
                    region.after.fill_stereo(&mut left[n..], &mut right[n..]);
                } else {
                    cursor.fill_stereo(left, right);
                }
            }
            Self::Buffer(audio) => {
                let n = audio.read(left, right);
                left[n..].fill(0.0);
                right[n..].fill(0.0);
            }
        }
    }

    fn seek(&mut self, frame: u64) {
        match self {
            Self::Buffer(audio) => audio.seek(frame),
            Self::Stream { window, .. } => {
                // General seeks use a prepared buffer. The only remaining
                // stream seek is a transport wrap into its prepared window.
                let region = window.as_mut().expect("a streamed loop was prepared");
                region.audio.seek(frame - region.start as u64);
                region.reading = true;
            }
        }
    }
}
