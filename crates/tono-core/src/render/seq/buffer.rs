//! Sparse storage for synthesized notes. Only the spans with notes need PCM.
//! The graph shares the finished buffer between playback and probe cursors.

use std::ops::Range;

struct Span {
    start: usize,
    samples: Vec<f32>,
}

#[derive(Default)]
pub(crate) struct SeqBuffer {
    spans: Vec<Span>,
}

impl SeqBuffer {
    /// Coalesce overlapping and adjacent notes before allocating samples.
    /// Only this copy of the ranges is sorted. Synthesis stays in score order.
    pub(super) fn for_notes(mut ranges: Vec<Range<usize>>) -> Self {
        ranges.sort_unstable_by_key(|r| r.start);
        let mut ranges = ranges.into_iter().peekable();
        let mut spans = Vec::new();
        while let Some(mut range) = ranges.next() {
            while let Some(next) = ranges.next_if(|next| next.start <= range.end) {
                range.end = range.end.max(next.end);
            }
            spans.push(Span {
                start: range.start,
                samples: vec![0.0; range.len()],
            });
        }
        Self { spans }
    }

    /// A shared SoundFont synthesizer can ring across rests.
    #[cfg(feature = "sampler")]
    pub(super) fn continuous(samples: Vec<f32>) -> Self {
        Self {
            spans: vec![Span { start: 0, samples }],
        }
    }

    fn first_unfinished(&self, frame: usize) -> usize {
        self.spans
            .partition_point(|s| s.start + s.samples.len() <= frame)
    }

    /// Each original note fits entirely within a single coalesced span.
    pub(super) fn note_mut(&mut self, frames: Range<usize>) -> &mut [f32] {
        let index = self.first_unfinished(frames.start);
        let span = &mut self.spans[index];
        &mut span.samples[frames.start - span.start..frames.end - span.start]
    }

    /// A block can start inside a note, cross any number of rests, or be
    /// entirely past the score. Reading never allocates or moves a cursor.
    pub(crate) fn read(&self, frame: usize, out: &mut [f32]) {
        out.fill(0.0);
        for span in &self.spans[self.first_unfinished(frame)..] {
            let dest = span.start.saturating_sub(frame);
            if dest >= out.len() {
                break;
            }
            let source = &span.samples[frame.saturating_sub(span.start)..];
            let len = source.len().min(out.len() - dest);
            out[dest..dest + len].copy_from_slice(&source[..len]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_of_order_chords_share_storage_and_reads_span_rests() {
        let notes = [10..12, 2..5, 4..7, 3..4, 7..8];
        let mut buffer = SeqBuffer::for_notes(notes.to_vec());
        assert_eq!(buffer.spans.len(), 2);
        for note in notes {
            for sample in buffer.note_mut(note) {
                *sample += 1.0;
            }
        }
        let expected = [0., 0., 1., 2., 2., 1., 1., 1., 0., 0., 1., 1., 0., 0.];
        for block_size in 1..=expected.len() {
            let mut actual = [f32::NAN; 14];
            for (i, block) in actual.chunks_mut(block_size).enumerate() {
                buffer.read(i * block_size, block);
            }
            assert_eq!(actual, expected);
        }
    }
}
