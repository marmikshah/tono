//! The wait-free SPSC transport: a stereo frame ring joining a control
//! thread ([`Pump`]) to the audio callback ([`Renderer`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use super::engine::Engine;
use super::source::AudioSource;

/// Only Pump writes tail and only Renderer writes head. Each side acquires
/// the peer's cursor once per block. The release store publishes both
/// channels of every completed frame together, even across a wrap.
struct FrameRing {
    buf: Vec<[AtomicU32; 2]>,
    head: AtomicUsize,
    tail: AtomicUsize,
    underrun_frames: AtomicUsize,
}

impl FrameRing {
    fn new(capacity: usize) -> Self {
        // One slot stays empty so full and empty are distinguishable.
        Self {
            buf: (0..=capacity)
                .map(|_| [AtomicU32::new(0), AtomicU32::new(0)])
                .collect(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            underrun_frames: AtomicUsize::new(0),
        }
    }

    fn len(&self) -> usize {
        let tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        if tail >= head {
            tail - head
        } else {
            self.buf.len() - head + tail
        }
    }

    fn free(&self) -> usize {
        self.buf.len() - 1 - self.len()
    }

    /// The sole producer already checked space before advancing its source.
    fn publish(&self, block: &[f32]) {
        debug_assert!(block.len() / 2 <= self.free());
        let mut tail = self.tail.load(Ordering::Relaxed);
        for pair in block.chunks_exact(2) {
            let slot = &self.buf[tail];
            slot[0].store(pair[0].to_bits(), Ordering::Relaxed);
            slot[1].store(pair[1].to_bits(), Ordering::Relaxed);
            tail += 1;
            if tail == self.buf.len() {
                tail = 0;
            }
        }
        self.tail.store(tail, Ordering::Release);
    }

    /// Take one snapshot of available audio. A producer racing this callback
    /// can supply the next callback, never a fragment after a silent gap.
    fn drain(&self, out: &mut [f32]) {
        let frames = out.len() / 2;
        let take = frames.min(self.len());
        let mut head = self.head.load(Ordering::Relaxed);
        for pair in out[..take * 2].chunks_exact_mut(2) {
            let slot = &self.buf[head];
            pair[0] = f32::from_bits(slot[0].load(Ordering::Relaxed));
            pair[1] = f32::from_bits(slot[1].load(Ordering::Relaxed));
            head += 1;
            if head == self.buf.len() {
                head = 0;
            }
        }
        self.head.store(head, Ordering::Release);
        out[take * 2..].fill(0.0);
        if take < frames {
            // Only this consumer updates the counter. No read-modify-write
            // loop on a starving callback.
            let previous = self.underrun_frames.load(Ordering::Relaxed);
            self.underrun_frames
                .store(previous.saturating_add(frames - take), Ordering::Relaxed);
        }
    }
}

/// The control side of a split source: owns any [`AudioSource`] and produces
/// audio into the shared ring. Lives on any non-audio thread — deref to call
/// every method of the wrapped source (for an [`Engine`]: `play`, `set_gain`,
/// `set_param`, …), then [`pump`](Self::pump) to keep the audio thread fed.
///
/// Generic over the source so the same seam drives a bare [`Engine`](super::Engine), a
/// [`Mixer`](super::Mixer) of instruments + SFX, or any other [`AudioSource`]. [`Controller`]
/// is the `Engine` specialization returned by [`Engine::split`].
pub struct Pump<S: AudioSource> {
    source: S,
    ring: Arc<FrameRing>,
    pump_buf: Vec<f32>,
}

impl<S: AudioSource> Pump<S> {
    /// Mix up to `frames` frames and hand them to the audio thread. Returns the
    /// number of frames actually pushed — fewer when the ring is full, which is
    /// the backpressure signal to stop pumping until the next tick.
    pub fn pump(&mut self, frames: usize) -> usize {
        // Render only what the ring can take. `fill` advances every play head,
        // so a frame rendered but not pushed would be audio lost forever — not
        // deferred. As the sole producer, the space observed here can only grow
        // before the pushes below.
        let frames = frames.min(self.ring.free());
        let mut remaining = frames;
        while remaining > 0 {
            let n = remaining.min(self.pump_buf.len() / 2);
            let block = &mut self.pump_buf[..n * 2];
            self.source.fill(block);
            self.ring.publish(block);
            remaining -= n;
        }
        frames
    }

    /// Stereo frames waiting for the callback. Divide by the sample rate
    /// to estimate the queued audio latency in seconds.
    pub fn buffered_frames(&self) -> usize {
        self.ring.len()
    }

    /// Cumulative frames the renderer replaced with silence because it ran
    /// out of audio. Excludes silence rendered by the source itself.
    /// Saturates at `usize::MAX`.
    pub fn underrun_frames(&self) -> usize {
        self.ring.underrun_frames.load(Ordering::Relaxed)
    }
}

impl<S: AudioSource> std::ops::Deref for Pump<S> {
    type Target = S;
    fn deref(&self) -> &S {
        &self.source
    }
}

impl<S: AudioSource> std::ops::DerefMut for Pump<S> {
    fn deref_mut(&mut self) -> &mut S {
        &mut self.source
    }
}

/// The control side of a split [`Engine`] — see [`Pump`] and [`Engine::split`].
pub type Controller = Pump<Engine>;

/// Split any [`AudioSource`] into a [`Pump`] (control thread) and a [`Renderer`]
/// (audio thread) joined by a wait-free ring of at least one stereo frame.
/// Fill the ring before starting the device, then replenish it on a worker.
/// Only the renderer needs to run on the device thread.
///
/// ```
/// use tono_core::runtime::{AudioSource, Engine, spsc};
///
/// let (mut pump, mut audio) = spsc(Engine::new(48_000), 2_048);
/// assert_eq!(pump.pump(512), 512);
/// let mut block = [0.0; 2 * 256];
/// audio.fill(&mut block);
/// assert_eq!(pump.buffered_frames(), 256);
/// assert_eq!(pump.underrun_frames(), 0);
/// audio.fill(&mut block);
/// audio.fill(&mut block); // No refill, so this callback receives silence.
/// assert_eq!(pump.underrun_frames(), 256);
/// ```
pub fn spsc<S: AudioSource>(source: S, ring_frames: usize) -> (Pump<S>, Renderer) {
    let capacity = ring_frames.max(1);
    let ring = Arc::new(FrameRing::new(capacity));
    (
        Pump {
            source,
            ring: ring.clone(),
            pump_buf: vec![0.0; capacity.min(super::SCRATCH_FRAMES) * 2],
        },
        Renderer { ring },
    )
}

/// The audio side of a split engine: drains the ring in the output callback.
/// `Send`, alloc-free, lock-free — safe to hand to a cpal / AudioWorklet thread.
/// On underrun it writes silence (the ring depth chosen at [`Engine::split`]
/// trades latency against underrun safety).
pub struct Renderer {
    ring: Arc<FrameRing>,
}

impl Renderer {
    /// Stereo frames ready to drain. Only this renderer can remove them.
    pub fn buffered_frames(&self) -> usize {
        self.ring.len()
    }
}

impl AudioSource for Renderer {
    fn fill(&mut self, out: &mut [f32]) -> usize {
        self.ring.drain(out);
        out.len() / 2
    }
}
