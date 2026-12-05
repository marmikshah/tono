//! Preparing patch voices on a worker and spawning them on their owning engine.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::{Engine, Instance, InstanceHandle, PatchId, Spawn};
use crate::patch::Patch;
use crate::player::Player;
use crate::runtime::handle::ScopedId;
use crate::runtime::ramp::Ramp;

/// A patch voice that can be rendered on a worker and played by its originating engine.
///
/// When the audio pump shares an engine lock, call [`Engine::prepare`], release the
/// lock, and call [`render`](Self::render) before returning the voice to
/// [`Engine::spawn_prepared`]. Spawning an unrendered voice renders it synchronously.
/// Clones of a rendered voice share the audio and can play independently.
#[derive(Clone)]
pub struct PreparedVoice {
    patch: PatchId,
    resource: Arc<Patch>,
    sample_rate: u32,
    values: BTreeMap<String, f32>,
    player: Option<Player>,
}

impl PreparedVoice {
    /// Render the voice's audio now, if it is not rendered yet. This is the
    /// O(duration) step; call it wherever a render may block.
    pub fn render(&mut self) {
        if self.player.is_none() {
            self.player = Some(self.render_patch());
        }
    }

    fn render_patch(&self) -> Player {
        let mut doc = Engine::build_doc(&self.resource, &self.values, &BTreeMap::new());
        doc.sample_rate = self.sample_rate;
        Player::new(doc)
    }

    /// Whether [`render`](Self::render) has run.
    pub fn is_rendered(&self) -> bool {
        self.player.is_some()
    }

    /// The patch this voice plays.
    pub fn patch(&self) -> PatchId {
        self.patch
    }
}

impl Engine {
    /// Capture a patch at its default parameters for a later
    /// [`spawn_prepared`](Self::spawn_prepared), without rendering it. `None`
    /// if the patch is not loaded in this engine.
    pub fn prepare(&self, patch: PatchId) -> Option<PreparedVoice> {
        self.prepare_with_params(patch, &BTreeMap::new())
    }

    /// Prepare a new voice with its named parameters applied from the first
    /// sample. Omitted parameters use their patch defaults. Unknown names are
    /// ignored. Render the returned voice outside the engine lock.
    pub fn prepare_with_params(
        &self,
        patch: PatchId,
        params: &BTreeMap<String, f32>,
    ) -> Option<PreparedVoice> {
        let resource = self.patch(patch)?;
        let mut values = resource.defaults();
        for (name, value) in &mut values {
            if let Some(initial) = params.get(name) {
                *value = *initial;
            }
        }
        Some(PreparedVoice {
            patch,
            resource: Arc::clone(resource),
            sample_rate: self.sample_rate,
            values,
            player: None,
        })
    }

    /// Spawn a voice from [`prepare`](Self::prepare), rendering it first if
    /// [`PreparedVoice::render`] has not run. Behaves as [`spawn`](Self::spawn)
    /// does, including denial under the voice cap. Only the engine that
    /// prepared the voice can spawn it. Passing it to another engine returns
    /// an inert handle.
    pub fn spawn_prepared(&mut self, mut voice: PreparedVoice, how: Spawn) -> InstanceHandle {
        let Spawn { looping, priority } = how;
        // Patch slots are local to an engine. The shared allocation identifies
        // the loaded resource even after a worker has rendered the voice.
        let loaded = self.patch(voice.patch);
        if !loaded.is_some_and(|patch| Arc::ptr_eq(patch, &voice.resource)) {
            return InstanceHandle::INACTIVE;
        }
        // Enforce the polyphony budget (if any) before adding a voice.
        if let Some(max) = self.max_voices
            && !self.make_room(max, priority)
        {
            // Outranked by every sounding voice — deny (virtualize to silence).
            return InstanceHandle::INACTIVE;
        }
        let mut player = voice.player.take().unwrap_or_else(|| voice.render_patch());
        player.looping = looping;
        player.play();
        let id = self.next_id;
        self.next_id += 1;
        self.instances.push(Instance {
            id,
            patch: voice.patch,
            values: voice.values,
            layer_gains: BTreeMap::new(),
            player,
            fading_in: None,
            gain: Ramp::new(1.0),
            pan: Ramp::new(0.0),
            stopping: false,
            priority,
        });
        InstanceHandle(ScopedId::new(self.owner, id))
    }
}
