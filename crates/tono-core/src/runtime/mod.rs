//! runtime — the embeddable real-time control surface over the deterministic engine.
//!
//! The idiomatic library API a game (or any host) drives: [`Engine::load`] a
//! [`SoundDoc`](crate::dsl::SoundDoc) (or [`Engine::load_patch`] a [`Patch`](crate::patch::Patch) with named parameters) as
//! a reusable **resource**, [`Engine::play`] as many independent **instances** as
//! you like, and control each by its [`InstanceHandle`] with [`Tween`]-smoothed
//! setters. Host output adapters (cpal, an AudioWorklet, a Bevy source) target
//! the [`AudioSource`] trait, so they never depend on a concrete engine type.
//!
//! Backed today by the deterministic buffer renderer ([`crate::player::Player`]),
//! which keeps the mix **byte-identical to an offline bounce**. Instance master
//! controls (gain / pan / stop) apply live per block; parameter and layer-gain
//! changes ([`Engine::set_param`] / [`Engine::set_layer_gain`]) re-render the
//! instance and **crossfade** for a click-free swap, so they apply at block
//! boundaries rather than sample-accurately; sample-accurate scheduling is
//! [`Performance`]'s job. Multi-threaded real-time use goes through
//! [`Engine::split`].
//!
//! # Adapters
//!
//! A host output is a thin shim over [`AudioSource`] + [`Engine::split`]. cpal:
//!
//! ```ignore
//! let (mut control, mut audio) = Engine::new(sr).split(2048);
//! let stream = device.build_output_stream(
//!     &config,
//!     move |out: &mut [f32], _| { audio.fill(out); }, // audio thread drains the ring
//!     err_fn, None,
//! )?;
//! stream.play()?;
//! // On a control thread: loop { control.pump(1024); std::thread::sleep(dt); }
//! ```
//!
//! A Bevy `Decodable` / rodio `Source` wraps the same [`Renderer`]; an
//! AudioWorklet calls [`AudioSource::fill`] on each 128-frame quantum.

mod engine;
mod handle;
mod mixer;
pub(crate) mod oneshot;
pub mod performance;
pub(crate) mod ramp;
mod ring;
mod source;
pub(crate) mod timeline;
mod transport;

/// Pre-allocated scratch depth (frames) shared by the runtime's `fill` paths
/// ([`Engine`], [`Mixer`], [`StreamSource`]): covers any host block up to this
/// size without allocating in the audio callback; a larger block grows the
/// scratch once, on the first such call.
pub const SCRATCH_FRAMES: usize = 8192;

pub use engine::{
    Engine, InstanceHandle, LayerId, ParamId, PatchId, PreparedVoice, Priority, Spawn,
};
pub use mixer::{BusId, Mixer, MixerError, SourceId};
pub use performance::{
    At, Command, Performance, PerformanceError, PerformanceMetrics, TimestampedCommand,
};
pub use ramp::Tween;
pub use ring::{Controller, Pump, Renderer, spsc};
pub use source::{AudioSource, StreamSource, write_interleaved};
pub use transport::{Advance, Transport, TransportState};

#[cfg(test)]
mod tests;
