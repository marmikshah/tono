//! Playback state and the control-side preparation needed for random access.

use std::sync::Arc;

use super::{Program, StreamSource, Transport};
use crate::dsl::SoundDoc;

pub(super) enum PositionChange {
    Stop,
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
                stream: Box::new(stream),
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

    /// A single loop needs only its region and a cursor ready to resume at its
    /// end. Arbitrary seeks or competing loop regions share one finite bounce.
    pub(super) fn prepare(&mut self, change: &PositionChange) {
        if let PositionChange::Section(name) = change
            && self.section_frame(name).is_none()
        {
            return;
        }
        if let PositionChange::Loop(first, last) = *change {
            let start = self.transport.frame_at_bar(first);
            let end = self.transport.frame_at_bar(last);
            if start >= end || end > self.transport.length_frames() {
                return;
            }
            if self
                .source
                .prepare_loop(&self.program.doc, start as usize, end as usize)
            {
                return;
            }
        }
        self.prepare_seek();
    }

    pub(super) fn prepare_seek(&mut self) {
        if let SongSource::Stream { stream, .. } = &self.source {
            let mut cursor = stream.restarted(&self.program.doc);
            let mut samples = StereoBuffer::render(&mut cursor, self.program.doc.frame_count());
            samples.seek(self.transport.position_frames());
            self.source = SongSource::Buffer(samples);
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
                0
            }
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
        stream: Box<StreamSource>,
        window: Option<LoopWindow>,
    },
    Buffer(StereoBuffer),
}

impl SongSource {
    fn prepare_loop(&mut self, doc: &SoundDoc, start: usize, end: usize) -> bool {
        let Self::Stream { stream, window } = self else {
            return true;
        };
        if window.is_some() {
            // Another loop can start after the first has cleared and its
            // continuation has advanced, even if it requests the same bars.
            return false;
        }
        let mut after = Box::new(stream.restarted(doc));
        let mut left = [0.0; 1024];
        let mut right = [0.0; 1024];
        let mut remaining = start;
        while remaining > 0 {
            let n = remaining.min(left.len());
            after.fill_stereo(&mut left[..n], &mut right[..n]);
            remaining -= n;
        }
        let audio = StereoBuffer::render(&mut after, end - start);
        *window = Some(LoopWindow {
            start,
            audio,
            reading: false,
            after,
        });
        true
    }

    pub(super) fn fill(&mut self, left: &mut [f32], right: &mut [f32]) {
        match self {
            Self::Stream { stream, window } => {
                if let Some(region) = window
                    && region.reading
                {
                    let n = region.audio.read(left, right);
                    region.after.fill_stereo(&mut left[n..], &mut right[n..]);
                } else {
                    stream.fill_stereo(left, right);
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
