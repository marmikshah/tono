//! The crate's output seam: the [`AudioSource`] trait every adapter targets,
//! the interleaved-stereo channel spread, and the allocation-free
//! [`StreamSource`] over a streamable doc.

use super::whole_frames;
use crate::dsl::SoundDoc;
use crate::dsp::{finite_sample, peak_gain, scrub_peak};
use crate::streaming::{CHUNK, StreamGraph};

/// A block-serving audio source: fill `out` (interleaved stereo L,R,L,R…) and
/// return the number of frames written. Runs indefinitely. This is the single
/// seam host output adapters target, so a `cpal` callback, an AudioWorklet, or a
/// Bevy source never depend on a concrete engine type.
///
/// Implementations overwrite the **whole** `out` buffer (silence where there is
/// nothing to play), so a caller may mix several sources through one scratch
/// buffer without re-zeroing. Silence any trailing unpaired sample without
/// consuming a frame.
pub trait AudioSource {
    /// Fill `out` with the next block of interleaved-stereo audio.
    fn fill(&mut self, out: &mut [f32]) -> usize;

    /// Rewind the source to its start (playback position / phase to zero).
    /// Defaults to a no-op; a looping source overrides it so a transport can
    /// restart it from the top. [`AdaptiveMusic::reset`](crate::adaptive::AdaptiveMusic::reset)
    /// calls this on each layer.
    fn reset(&mut self) {}
}

/// Spread an interleaved-stereo buffer across a device's channel layout: mono
/// devices get the mid (`0.5 * (l + r)`), stereo gets L/R, extra channels are
/// zeroed. The one channel-adaptation every output adapter (cpal callback,
/// AudioWorklet shim) needs — pure sample shuffling, no device dependency.
/// `data` holds `channels` interleaved device channels; `stereo` holds the same
/// frame count as L,R pairs.
pub fn write_interleaved(data: &mut [f32], channels: usize, stereo: &[f32]) {
    let channels = channels.max(1);
    // Silence missing and incomplete frames if the host supplies short slices.
    let frames = (data.len() / channels).min(stereo.len() / 2);
    data[frames * channels..].fill(0.0);
    for f in 0..frames {
        let (l, r) = (stereo[f * 2], stereo[f * 2 + 1]);
        let base = f * channels;
        if channels == 1 {
            data[base] = 0.5 * (l + r);
        } else {
            data[base] = l;
            data[base + 1] = r;
            for c in 2..channels {
                data[base + c] = 0.0;
            }
        }
    }
}

/// An [`AudioSource`] over the stateful streaming renderer: streams a
/// doc's graph **indefinitely** — mono duplicated to stereo, or the real
/// stereo bus of a schema-v2 `tracks` mixer. Returns `None`
/// for docs outside the streamable subset (the caller falls back to a
/// buffer-backed [`Player`](crate::player::Player)/instance). This is how a game
/// feeds the streaming renderer straight to a cpal / AudioWorklet callback
/// for continuous generative content.
///
/// `fill` is allocation-free at every block size. Past the document's
/// `duration`, a `seq` yields silence after its pre-rendered buffer,
/// and the baked peak-limit gain was measured over the document only —
/// free-running output past `duration` is un-limited and can clip where the
/// finite bounce could not.
///
/// Byte-identity: the offline bounce ends in a transparent sample-peak safety
/// limit, a whole-buffer gain that cannot be computed causally. [`StreamSource::from_doc`] therefore measures the finite render's peak with
/// one extra pass of the same deterministic graph. It uses bounded scratch
/// and shares any pre-rendered sequences. The constant gain matches the
/// bounce bit-for-bit over the document's duration. A `tracks` document is
/// probed over BOTH channels — the offline limits the stereo bus jointly.
pub struct StreamSource {
    graph: StreamGraph,
    /// The bounce's peak-limit gain (1.0 when the doc never exceeds the ceiling).
    gain: f32,
}

impl StreamSource {
    /// Build a streaming source for `doc`, or `None` if it isn't streamable.
    pub fn from_doc(doc: &SoundDoc) -> Option<Self> {
        let graph = StreamGraph::try_from_doc(doc)?;
        let stereo = graph.is_stereo();
        // Probe pass: same graph, same bytes — find the peak the offline
        // output stage would have limited against.
        // Start the probe from the same graph. Sequenced audio is immutable
        // and shared, while each cursor advances its own DSP state.
        let mut probe = graph.clone();
        let mut remaining = doc.frame_count();
        let mut block = [0.0f32; 1024];
        let mut block_r = [0.0f32; 1024];
        let mut peak = 0.0f32;
        while remaining > 0 {
            let take = block.len().min(remaining);
            if stereo {
                probe.fill_stereo(&mut block[..take], &mut block_r[..take]);
                peak = peak.max(scrub_peak(&mut block_r[..take]));
            } else {
                probe.fill(&mut block[..take]);
            }
            peak = peak.max(scrub_peak(&mut block[..take]));
            remaining -= take;
        }
        let gain = peak_gain(peak);
        Some(Self { graph, gain })
    }

    /// Fork the frame-zero graph for a Performance control thread.
    pub(super) fn fork(&self) -> Self {
        Self {
            graph: self.graph.clone(),
            gain: self.gain,
        }
    }

    pub(super) fn fill_stereo(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.graph.fill_stereo(left, right);
        for sample in left.iter_mut().chain(right) {
            *sample = finite_sample(*sample) * self.gain;
        }
    }
}

impl AudioSource for StreamSource {
    fn fill(&mut self, out: &mut [f32]) -> usize {
        let out = whole_frames(out);
        let (mut left, mut right) = ([0.0; CHUNK], [0.0; CHUNK]);
        for block in out.chunks_mut(CHUNK * 2) {
            let n = block.len() / 2;
            self.fill_stereo(&mut left[..n], &mut right[..n]);
            for (i, frame) in block.chunks_exact_mut(2).enumerate() {
                frame[0] = left[i];
                frame[1] = right[i];
            }
        }
        out.len() / 2
    }
}
