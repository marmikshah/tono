use super::engine::balance;
use super::*;
use crate::dsl::Node;
use crate::dsl::SoundDoc;
use crate::patch::Patch;

fn doc(duration: f32) -> SoundDoc {
    serde_json::from_str(&format!(
        r#"{{ "name": "t", "duration": {duration}, "root": {{ "type": "sine", "freq": 440 }} }}"#
    ))
    .unwrap()
}

fn pitch_patch() -> Patch {
    serde_json::from_str(
        r#"{ "doc": { "name": "t", "duration": 0.5, "root": { "type": "sine", "freq": 440 } },
             "params": [ { "name": "pitch", "paths": ["root.freq"], "min": 100, "max": 2000, "default": 440 } ] }"#,
    )
    .unwrap()
}

fn two_layer_doc() -> SoundDoc {
    serde_json::from_str(
        r#"{ "name": "m", "duration": 0.5, "root": { "type": "tracks", "tracks": [
               { "id": "bass", "node": { "type": "sine", "freq": 110 } },
               { "id": "arp",  "node": { "type": "sine", "freq": 880 } }
             ] } }"#,
    )
    .unwrap()
}

fn peak(buf: &[f32]) -> f32 {
    buf.iter().fold(0.0f32, |m, &x| m.max(x.abs()))
}

#[test]
fn no_cap_spawns_unbounded() {
    // Default (unlimited) preserves the old behavior: every play() lives.
    let mut e = Engine::new(44_100);
    let p = e.load(&doc(1.0));
    for _ in 0..100 {
        e.play(p);
    }
    assert_eq!(e.active(), 100, "no cap → unbounded voices");
    assert_eq!(e.max_voices(), None);
}

#[test]
fn cap_bounds_the_sounding_voices() {
    let mut e = Engine::new(44_100);
    e.set_max_voices(4);
    let p = e.load(&doc(1.0));
    for _ in 0..12 {
        e.play(p); // equal priority — each steals the oldest sounding voice
    }
    let sounding = e.instances.iter().filter(|i| !i.stopping).count();
    assert!(
        sounding <= 4,
        "sounding voices exceeded the cap: {sounding}"
    );
    assert!(e.active() <= 8, "hard bound is 2×max: {}", e.active());
}

#[test]
fn higher_priority_steals_a_lower_one() {
    let mut e = Engine::new(44_100);
    e.set_max_voices(2);
    let p = e.load(&doc(1.0));
    let a = e.spawn(
        p,
        Spawn {
            looping: true,
            priority: Priority::LOW,
        },
    );
    let b = e.spawn(
        p,
        Spawn {
            looping: true,
            priority: Priority::LOW,
        },
    );
    let hi = e.spawn(
        p,
        Spawn {
            looping: false,
            priority: Priority::HIGH,
        },
    );
    assert!(e.is_active(hi), "the high-priority voice got in");
    assert!(e.is_active(a) && e.is_active(b), "the steal fades out");
    e.fill(&mut [0.0; 1024]);
    assert!(!e.is_active(a), "the oldest low-priority voice was stolen");
    assert!(e.is_active(b) && e.is_active(hi));
}

#[test]
fn outranked_voice_is_denied() {
    let mut e = Engine::new(44_100);
    e.set_max_voices(2);
    let p = e.load(&doc(1.0));
    e.spawn(
        p,
        Spawn {
            looping: true,
            priority: Priority::HIGH,
        },
    );
    e.spawn(
        p,
        Spawn {
            looping: true,
            priority: Priority::HIGH,
        },
    );
    let low = e.spawn(
        p,
        Spawn {
            looping: false,
            priority: Priority::LOW,
        },
    );
    assert!(!e.is_active(low), "a fully-outranked voice is denied");
    assert_eq!(
        e.instances.iter().filter(|i| !i.stopping).count(),
        2,
        "the high voices are untouched"
    );
}

#[test]
fn stealing_is_deterministic() {
    let run = || {
        let mut e = Engine::new(44_100);
        e.set_max_voices(3);
        let p = e.load(&doc(1.0));
        for i in 0..15 {
            let prio = Priority((i % 3) as u8 * 64);
            e.spawn(
                p,
                Spawn {
                    looping: false,
                    priority: prio,
                },
            );
        }
        let mut ids: Vec<u64> = e.instances.iter().map(|i| i.id).collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(run(), run(), "the same sequence yields the same survivors");
}

#[test]
fn one_patch_spawns_many_independent_instances() {
    let mut e = Engine::new(44_100);
    let p = e.load(&doc(1.0));
    let _a = e.play(p);
    let _b = e.play(p);
    let _c = e.play(p);
    assert_eq!(
        e.active(),
        3,
        "resource → instance: many instances of one patch"
    );

    let mut out = vec![0.0f32; 512 * 2];
    assert_eq!(e.fill(&mut out), 512);
    assert!(peak(&out) > 0.0, "the mix should produce audio");
}

#[test]
fn gain_tween_ramps_to_silence() {
    let mut e = Engine::new(1000);
    let p = e.load(&doc(1.0));
    let h = e.play(p);
    e.set_gain(h, 0.0, Tween::frames(100));
    let mut out = vec![0.0f32; 50 * 2];
    e.fill(&mut out);
    let mut rest = vec![0.0f32; 100 * 2];
    e.fill(&mut rest);
    assert!(
        peak(&rest[80 * 2..]) < 1e-3,
        "gain reached 0 after the tween"
    );
}

#[test]
fn stop_declicks_and_culls_the_instance() {
    let mut e = Engine::new(44_100);
    let p = e.load(&doc(5.0));
    let h = e.play_looping(p);
    assert!(e.is_active(h));
    e.stop(h, Tween::ms(10.0, 44_100));
    let mut out = vec![0.0f32; 1024 * 2];
    e.fill(&mut out);
    e.fill(&mut out);
    assert!(!e.is_active(h), "stopped instance is culled once silent");
}

#[test]
fn one_shot_culls_itself_at_end() {
    let mut e = Engine::new(1000);
    let p = e.load(&doc(0.1));
    e.play(p);
    assert_eq!(e.active(), 1);
    let mut out = vec![0.0f32; 256 * 2];
    e.fill(&mut out);
    assert_eq!(e.active(), 0, "a finished one-shot removes itself");
}

/// Fill `e` for `blocks` blocks of 333 frames and keep every sample.
fn drain(e: &mut Engine, blocks: usize) -> Vec<f32> {
    let mut acc = Vec::new();
    let mut out = vec![0.0f32; 333 * 2];
    for _ in 0..blocks {
        e.fill(&mut out);
        acc.extend_from_slice(&out);
    }
    acc
}

#[test]
fn a_voice_rendered_on_another_thread_matches_spawn() {
    let mut direct = Engine::new(48_000);
    let p = direct.load_patch(&pitch_patch());
    direct.play(p);

    let mut split = Engine::new(48_000);
    let q = split.load_patch(&pitch_patch());
    let mut voice = split.prepare(q).expect("loaded patch");
    assert!(!voice.is_rendered(), "prepare does not render");
    let voice = std::thread::spawn(move || {
        voice.render();
        voice
    })
    .join()
    .unwrap();
    let h = split.spawn_prepared(voice, Spawn::default());
    assert!(split.is_active(h));

    assert_eq!(
        drain(&mut direct, 80),
        drain(&mut split, 80),
        "a prepared voice plays the bytes spawn would"
    );
}

#[test]
fn prepared_parameters_play_from_the_first_sample() {
    let patch = pitch_patch();
    let params = [("pitch".to_string(), 880.0), ("unused".to_string(), 0.5)].into();
    let mut expected = Engine::new(48_000);
    let p = expected.load(&patch.instantiate(&params).unwrap());
    expected.play(p);

    let mut engine = Engine::new(48_000);
    let p = engine.load_patch(&patch);
    let mut voice = engine.prepare_with_params(p, &params).unwrap();
    voice.render();
    engine.spawn_prepared(voice, Spawn::default());
    assert_eq!(drain(&mut engine, 8), drain(&mut expected, 8));
}

#[test]
fn a_cloned_prepared_voice_replays_the_same_render() {
    let mut e = Engine::new(48_000);
    let p = e.load_patch(&pitch_patch());
    let mut voice = e.prepare(p).expect("loaded patch");
    voice.render();
    e.spawn_prepared(voice.clone(), Spawn::default());
    e.spawn_prepared(voice.clone(), Spawn::default());

    let mut twice = Engine::new(48_000);
    let q = twice.load_patch(&pitch_patch());
    twice.play(q);
    twice.play(q);
    assert_eq!(drain(&mut e, 80), drain(&mut twice, 80));

    // The instance keeps its patch, so live parameters still apply.
    let h = e.spawn_prepared(voice, Spawn::default());
    let pitch = e.param(p, "pitch").expect("pitch param");
    e.set_param(h, pitch, 880.0, Tween::IMMEDIATE);
    assert!(e.is_active(h));
}

#[test]
fn a_prepared_voice_cannot_take_the_same_patch_slot_in_another_engine() {
    let mut source = Engine::new(48_000);
    let original = source.load_patch(&pitch_patch());
    let mut voice = source.prepare(original).unwrap();

    let mut destination = Engine::new(48_000);
    let local = destination.load(&two_layer_doc());
    assert_ne!(
        original, local,
        "the first slots belong to different engines"
    );
    destination.set_max_voices(1);
    let playing = destination.play_looping(local);

    for render_first in [false, true] {
        if render_first {
            voice.render();
        }
        let rejected = destination.spawn_prepared(voice.clone(), Spawn::default());
        assert!(!destination.is_active(rejected));
        assert_eq!(destination.active(), 1);
    }
    destination.fill(&mut [0.0; 2048]);
    assert!(destination.is_active(playing));
}

#[test]
fn a_prepared_voice_respects_its_engine_and_the_cap() {
    let mut other = Engine::new(44_100);
    let p = other.load(&doc(0.5));
    let foreign = other.prepare(p).expect("loaded patch");
    let mut e = Engine::new(48_000);
    let p = e.load(&doc(0.5));
    let h = e.spawn_prepared(foreign, Spawn::default());
    assert!(
        !e.is_active(h),
        "a voice rendered at another rate is refused"
    );

    e.set_max_voices(1);
    let high = Spawn {
        priority: Priority::HIGH,
        ..Spawn::default()
    };
    e.spawn_prepared(e.prepare(p).unwrap(), high);
    let low = Spawn {
        priority: Priority::LOW,
        ..Spawn::default()
    };
    let denied = e.spawn_prepared(e.prepare(p).unwrap(), low);
    assert!(!e.is_active(denied), "the cap applies to prepared voices");
}

#[test]
fn param_resolves_and_set_param_keeps_it_playing() {
    let mut e = Engine::new(44_100);
    let p = e.load_patch(&pitch_patch());
    let pitch = e.param(p, "pitch").expect("pitch param");
    assert!(e.param(p, "nope").is_none());
    let h = e.play_looping(p);

    let mut out = vec![0.0f32; 256 * 2];
    e.fill(&mut out);
    e.set_param(h, pitch, 880.0, Tween::ms(5.0, 44_100));
    // Crossfade in progress: still exactly one live instance, still audible.
    assert_eq!(e.active(), 1);
    let mut out2 = vec![0.0f32; 1024 * 2];
    e.fill(&mut out2);
    assert!(peak(&out2) > 0.0, "still playing at the new pitch");
}

#[test]
fn layer_resolves_and_gain_change_is_click_free() {
    let mut e = Engine::new(44_100);
    let p = e.load(&two_layer_doc());
    let arp = e.layer(p, "arp").expect("arp layer");
    assert!(e.layer(p, "missing").is_none());
    let h = e.play_looping(p);
    let mut out = vec![0.0f32; 256 * 2];
    e.fill(&mut out);
    e.set_layer_gain(h, arp, 0.0, Tween::ms(20.0, 44_100));
    e.fill(&mut out);
    assert!(e.is_active(h), "layer move does not drop the instance");
}

#[test]
fn hard_pan_silences_the_opposite_channel() {
    let (l, r) = balance(1.0); // +1 = hard right
    assert!(l.abs() < 1e-6 && (r - 1.0).abs() < 1e-6);
    let (l, r) = balance(-1.0); // -1 = hard left
    assert!((l - 1.0).abs() < 1e-6 && r.abs() < 1e-6);
    let (l, r) = balance(0.0);
    assert!(
        (l - 1.0).abs() < 1e-6 && (r - 1.0).abs() < 1e-6,
        "unity at centre"
    );
}

#[test]
fn ring_counts_frames_through_wrap_and_backpressure() {
    use crate::adaptive::LoopBuffer;
    let signal = LoopBuffer::from_stereo(
        vec![1.0, 2.0, 3.0, 4.0, 5.0],
        vec![-1.0, -2.0, -3.0, -4.0, -5.0],
    );
    let (mut pump, mut renderer) = spsc(signal, 3);
    assert_eq!(pump.pump(7), 3);
    assert_eq!(pump.pump(1), 0);
    assert_eq!(pump.buffered_frames(), 3);
    let mut first = [99.0; 5];
    assert_eq!(renderer.fill(&mut first), 2);
    assert_eq!(first, [1.0, -1.0, 2.0, -2.0, 0.0]);
    assert_eq!(renderer.buffered_frames(), 1);
    assert_eq!(pump.underrun_frames(), 0);
    assert_eq!(pump.pump(7), 2);
    let mut second = [99.0; 10];
    assert_eq!(renderer.fill(&mut second), 5);
    assert_eq!(
        second,
        [3.0, -3.0, 4.0, -4.0, 5.0, -5.0, 0.0, 0.0, 0.0, 0.0]
    );
    assert_eq!(pump.buffered_frames(), 0);
    assert_eq!(pump.underrun_frames(), 2);
    renderer.fill(&mut second);
    assert_eq!(pump.underrun_frames(), 7);
}

#[test]
fn split_pumps_audio_across_the_seam() {
    let mut e = Engine::new(44_100);
    let p = e.load(&doc(1.0));
    let (mut ctl, mut rend) = e.split(1024);
    ctl.play_looping(p); // Deref → Engine::play_looping
    assert!(ctl.pump(512) > 0, "controller produced frames");
    let mut out = vec![0.0f32; 512 * 2];
    assert_eq!(rend.fill(&mut out), 512);
    assert!(peak(&out) > 0.0, "renderer drained real audio");
}

#[test]
fn spsc_pumps_a_mixer_across_the_seam() {
    // The generalized seam drives a whole Mixer, not just an Engine — the
    // shape the Python owned-stream binding pumps.
    let mut engine = Engine::new(44_100);
    let p = engine.load(&doc(1.0));
    engine.play_looping(p);
    let mut mixer = Mixer::new(44_100);
    mixer.add(engine);
    let (mut ctl, mut rend) = spsc(mixer, 1024);
    assert!(ctl.pump(512) > 0, "pump produced frames");
    assert_eq!(ctl.source_count(), 1, "deref reaches the Mixer");
    let mut out = vec![0.0f32; 512 * 2];
    assert_eq!(rend.fill(&mut out), 512);
    assert!(peak(&out) > 0.0, "renderer drained real audio");
}

#[test]
fn pump_never_drops_rendered_frames() {
    // The split path must deliver the same bytes as an unsplit engine:
    // pumping more than the ring can take must not advance play heads
    // past what was actually delivered.
    let mk = || {
        let mut e = Engine::new(44_100);
        let p = e.load(&doc(1.0));
        e.play_looping(p);
        e
    };
    let mut reference = mk();
    let mut expected = vec![0.0f32; 192 * 2];
    reference.fill(&mut expected);

    let (mut ctl, mut rend) = mk().split(64);
    let mut got = Vec::new();
    let mut out = vec![0.0f32; 64 * 2];
    while got.len() < expected.len() {
        ctl.pump(200); // over-ask: the ring only holds 64 frames
        rend.fill(&mut out);
        got.extend_from_slice(&out);
    }
    assert_eq!(
        &got[..expected.len()],
        &expected[..],
        "over-pumping dropped rendered frames"
    );
}

#[test]
fn renderer_drains_whole_frames_only() {
    use crate::adaptive::LoopBuffer;
    let signal = LoopBuffer::from_stereo(vec![1.0, 3.0], vec![2.0, 4.0]);
    let (mut pump, mut renderer) = spsc(signal, 2);
    pump.pump(2);
    let mut odd = [9.0; 3];
    renderer.fill(&mut odd);
    assert_eq!(odd, [1.0, 2.0, 0.0]);
    renderer.fill(&mut odd[..1]);
    assert_eq!(renderer.buffered_frames(), 1);
    renderer.fill(&mut odd);
    assert_eq!(odd, [3.0, 4.0, 0.0]);
    assert_eq!(pump.underrun_frames(), 0);
}

#[test]
fn renderer_underrun_writes_silence() {
    let e = Engine::new(44_100);
    let (_ctl, mut rend) = e.split(256); // nothing pumped
    let mut out = vec![1.0f32; 128 * 2];
    rend.fill(&mut out);
    assert!(peak(&out) < 1e-9, "underrun is clean silence, not garbage");
}

#[test]
fn control_and_audio_sides_are_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Controller>();
    assert_send::<Renderer>();
}

#[test]
fn stream_source_streams_a_streamable_doc() {
    let d: SoundDoc = serde_json::from_str(
        r#"{ "name":"s", "duration":0.1, "root": { "type":"chain", "stages": [
            { "type":"sawtooth", "freq":220 },
            { "type":"lowpass", "cutoff":900, "q":0.7 } ] } }"#,
    )
    .unwrap();
    let mut src = StreamSource::from_doc(&d).expect("streamable");
    let mut out = vec![0.0f32; 256 * 2];
    assert_eq!(src.fill(&mut out), 256);
    assert!(peak(&out) > 0.0, "streams real audio");
    // Mono duplicated to stereo: channels are identical.
    assert!((0..256).all(|f| out[f * 2] == out[f * 2 + 1]));
}

#[test]
fn stream_source_matches_the_bounce_including_its_peak_limit() {
    // A full-scale sine peaks above the 0.989 ceiling, so the offline
    // bounce attenuates it. The stream must carry the identical gain or
    // it plays louder than the bounce and can clip the DAC.
    let d: SoundDoc = serde_json::from_str(
        r#"{ "name":"loud", "duration":0.1, "root": { "type":"sine", "freq":220 } }"#,
    )
    .unwrap();
    let bounce = crate::render::render(&d);
    let mut src = StreamSource::from_doc(&d).expect("streamable");
    let mut out = vec![0.0f32; bounce.len() * 2];
    src.fill(&mut out);
    for (i, b) in bounce.iter().enumerate() {
        assert_eq!(
            out[i * 2].to_bits(),
            b.to_bits(),
            "stream diverges from the bounce at sample {i}"
        );
    }
}

#[test]
fn stream_source_rejects_non_streamable() {
    let d: SoundDoc = serde_json::from_str(
        r#"{ "name":"n", "duration":0.05, "normalize": { "ceiling_dbtp": -1.0 },
          "root": { "type":"noise", "color":"white" } }"#,
    )
    .unwrap();
    assert!(StreamSource::from_doc(&d).is_none());
}

#[test]
fn stream_source_matches_the_stereo_bounce_of_a_tracks_doc() {
    // A schema-v2 mixer streams its real stereo bus now. Hot faders push the
    // joint peak past the 0.989 ceiling, so the bounce's shared peak-limit
    // gain bites — the stream must carry the identical gain and reproduce
    // both channels bit-for-bit (pan/sidechain/bus/master chain included).
    let d: SoundDoc = serde_json::from_str(
        r#"{ "name":"loudmix", "duration":0.4, "seed":5, "version":2, "engine":5,
            "root": { "type":"tracks",
              "buses": [ { "id":"verb", "gain":0.9, "effects": [
                  { "type":"reverb", "room":0.5, "mix":0.4 } ] } ],
              "tracks": [
                { "id":"kick", "node": { "type":"seq", "bpm":180, "steps_per_beat":4, "wave":"kit",
                    "env": { "a":0.001, "d":0.08, "s":0.0, "r":0.04 },
                    "notes": [ { "step":0, "len":1, "pitch":"midi:36" },
                               { "step":2, "len":1, "pitch":"midi:38" } ] },
                  "gain":1.4 },
                { "id":"bass", "node": { "type":"chain", "stages": [
                      { "type":"sawtooth", "freq":55 }, { "type":"lowpass", "cutoff":500, "q":0.9 } ] },
                  "gain":1.2, "pan":-0.5,
                  "sidechain": { "source":"kick", "amount":0.8, "attack":0.004, "release":0.1 } },
                { "id":"pad", "node": { "type":"super", "wave":"sawtooth", "freq":220,
                      "voices":5, "detune_cents":12 },
                  "gain":0.9, "pan":0.6, "at":0.02,
                  "sends": [ { "bus":"verb", "amount":0.7 } ] }
              ],
              "master": [ { "type":"reverb", "room":0.4, "mix":0.25 } ] } }"#,
    )
    .unwrap();
    assert!(crate::streaming::StreamGraph::blockers(&d).is_empty());
    let product = crate::render::render_product(&d);
    let (el, er) = product.stereo.expect("a tracks doc renders stereo");
    let mut src = StreamSource::from_doc(&d).expect("streamable");
    let mut out = vec![0.0f32; el.len() * 2];
    src.fill(&mut out);
    for (i, (l, r)) in el.iter().zip(er.iter()).enumerate() {
        assert_eq!(out[i * 2].to_bits(), l.to_bits(), "left diverges at {i}");
        assert_eq!(
            out[i * 2 + 1].to_bits(),
            r.to_bits(),
            "right diverges at {i}"
        );
    }
}

#[test]
fn mixer_sums_and_reaches_in_by_type() {
    let mut e = Engine::new(44_100);
    let p = e.load(&doc(1.0));
    e.play_looping(p);
    let mut mixer = Mixer::new(44_100);
    let id = mixer.add(e);
    assert_eq!(mixer.source_count(), 1);
    // Reach back into the owned Engine and spawn another instance.
    mixer.get_mut::<Engine>(id).unwrap().play_looping(p);
    assert_eq!(mixer.get_mut::<Engine>(id).unwrap().active(), 2);
    mixer.set_gain(id, 0.5);
    let mut out = vec![0.0f32; 256 * 2];
    assert_eq!(mixer.fill(&mut out), 256);
    assert!(peak(&out) > 0.0, "mixer sums its sources");
    mixer.remove(id);
    assert_eq!(mixer.source_count(), 0);
}

/// A fixed stereo source: every frame is `(l, r)`, forever. Deterministic.
struct Const {
    l: f32,
    r: f32,
}
impl AudioSource for Const {
    fn fill(&mut self, out: &mut [f32]) -> usize {
        for frame in out.chunks_mut(2) {
            frame[0] = self.l;
            frame[1] = self.r;
        }
        out.len() / 2
    }
}

/// Sounds one full block, then silence — to test that a reverb tail outlives it.
struct Burst {
    fired: bool,
}
impl AudioSource for Burst {
    fn fill(&mut self, out: &mut [f32]) -> usize {
        let v = if self.fired { 0.0 } else { 1.0 };
        out.fill(v);
        self.fired = true;
        out.len() / 2
    }
}

#[test]
fn no_bus_mix_is_the_plain_additive_sum() {
    // With no buses/effects, the routing mixer must be byte-identical to a
    // bare additive sum (back-compat for existing callers like tono-py).
    let mut mixer = Mixer::new(44_100);
    mixer.add(Const { l: 0.3, r: -0.2 });
    let b = mixer.add(Const { l: 0.1, r: 0.4 });
    mixer.set_gain(b, 0.5);
    let mut out = vec![0.0f32; 64 * 2];
    mixer.fill(&mut out);
    for frame in out.chunks(2) {
        assert_eq!(frame[0], 0.3 + 0.1 * 0.5);
        assert_eq!(frame[1], -0.2 + 0.4 * 0.5);
    }
}

#[test]
fn bus_insert_scales_only_its_bus() {
    // A gain insert on one bus halves it; a source on master is untouched.
    let mut mixer = Mixer::new(44_100);
    mixer.add(Const { l: 0.4, r: 0.4 }); // master, dry
    let music = mixer.bus("music");
    mixer.add_to(music, Const { l: 0.4, r: 0.4 });
    mixer.set_bus_effects(music, vec![gain_node(0.5)]).unwrap();
    let mut out = vec![0.0f32; 32 * 2];
    mixer.fill(&mut out);
    // master 0.4 (dry) + music 0.4 * 0.5 (halved) = 0.6
    for frame in out.chunks(2) {
        assert!((frame[0] - 0.6).abs() < 1e-6, "got {}", frame[0]);
    }
}

#[test]
fn reverb_send_tail_outlives_the_source() {
    let mut mixer = Mixer::new(44_100);
    let sfx = mixer.bus("sfx");
    mixer.add_to(sfx, Burst { fired: false });
    let rev = mixer.fx_bus("rev", vec![reverb_node()]).unwrap();
    mixer.set_send(sfx, rev, 0.9);
    // First block: the burst sounds.
    let mut out = vec![0.0f32; 128 * 2];
    mixer.fill(&mut out);
    assert!(peak(&out) > 0.0);
    // Later blocks: the source is silent, but the reverb tail keeps ringing.
    let mut tail = 0.0f32;
    for _ in 0..8 {
        mixer.fill(&mut out);
        tail = tail.max(peak(&out));
    }
    assert!(
        tail > 0.0,
        "reverb send should ring after the source goes silent"
    );
}

#[test]
fn master_fader_scales_the_whole_mix() {
    // set_bus_gain(MASTER, ..) must actually attenuate the output.
    let mut mixer = Mixer::new(44_100);
    mixer.add(Const { l: 0.4, r: 0.4 });
    mixer.set_bus_gain(BusId::MASTER, 0.5);
    let mut out = vec![0.0f32; 32 * 2];
    mixer.fill(&mut out);
    for frame in out.chunks(2) {
        assert!(
            (frame[0] - 0.2).abs() < 1e-6,
            "master fader must scale output, got {}",
            frame[0]
        );
    }
}

#[test]
fn source_routed_onto_an_fx_bus_still_sounds() {
    // add_to(fx_bus, ..) used to silently drop the source; it must be mixed
    // through the bus's inserts and returned to master.
    let mut mixer = Mixer::new(44_100);
    let rev = mixer.fx_bus("rev", vec![gain_node(0.5)]).unwrap();
    mixer.add_to(rev, Const { l: 0.8, r: 0.8 });
    let mut out = vec![0.0f32; 32 * 2];
    mixer.fill(&mut out);
    assert!(
        peak(&out) > 0.3,
        "a source on an fx bus must be audible through its inserts, got {}",
        peak(&out)
    );
}

#[test]
fn bus_routing_is_deterministic() {
    let build = || {
        let mut mixer = Mixer::new(44_100);
        let music = mixer.bus("music");
        mixer.add_to(music, Const { l: 0.2, r: 0.1 });
        mixer.set_bus_effects(music, vec![gain_node(0.7)]).unwrap();
        let rev = mixer.fx_bus("rev", vec![reverb_node()]).unwrap();
        mixer.set_send(music, rev, 0.5);
        mixer.master_effects(vec![gain_node(0.9)]).unwrap();
        mixer
    };
    let render = |mut mixer: Mixer| {
        let mut acc = Vec::new();
        let mut out = vec![0.0f32; 96 * 2];
        for _ in 0..6 {
            mixer.fill(&mut out);
            acc.extend_from_slice(&out);
        }
        acc
    };
    assert_eq!(
        render(build()),
        render(build()),
        "bus routing must be byte-identical"
    );
}

fn gain_node(amount: f32) -> Node {
    serde_json::from_str(&format!(r#"{{ "type": "gain", "amount": {amount} }}"#)).unwrap()
}

fn reverb_node() -> Node {
    serde_json::from_str(r#"{ "type": "reverb", "room": 0.6, "mix": 0.5 }"#).unwrap()
}

#[test]
fn foreign_patch_and_param_handles_are_inert_never_panic() {
    // Handles are Copy and can cross Engines by mistake; the documented
    // contract is "inert, never a panic".
    let mut a = Engine::new(44_100);
    let patch_a = a.load(&doc(0.5)); // a's patch 0 is param-less
    let h = a.play(patch_a);

    let mut b = Engine::new(44_100);
    let patch_b = b.load_patch(&pitch_patch()); // b's patch 0 has one param
    let pid = b.param(patch_b, "pitch").unwrap(); // {patch: 0, index: 0}
    // a's patch 0 has no params — this used to index out of bounds and panic.
    a.set_param(h, pid, 880.0, Tween::IMMEDIATE);

    // A PatchId from an Engine with more patches than this one.
    let foreign = b.load(&doc(0.5)); // b's patch 1; a has no patch 1
    let h2 = a.play(foreign);
    assert!(
        !a.is_active(h2),
        "a foreign PatchId resolves to the inert handle"
    );

    let mut out = vec![0.0f32; 256];
    a.fill(&mut out);
    assert!(peak(&out) > 0.0, "the legit instance still sounds");
}

#[test]
fn param_change_mid_crossfade_carries_the_blend_weight() {
    // A second set_param landing mid-crossfade must continue the blend, not
    // restart it from 0 — restarting drops the in-progress fade tail at full
    // weight, an audible click.
    let mut e = Engine::new(44_100);
    let p = e.load_patch(&pitch_patch());
    let h = e.play_looping(p);
    let pid = e.param(p, "pitch").unwrap();
    let mut block = vec![0.0f32; 441 * 2];
    e.fill(&mut block); // get sounding
    e.set_param(h, pid, 880.0, Tween::ms(100.0, 44_100));
    e.fill(&mut block); // ≈10% into the first fade
    let w = e.fade_weight(0).expect("first crossfade installed");
    assert!(w > 0.0, "the fade has started (w={w})");
    e.set_param(h, pid, 1320.0, Tween::ms(100.0, 44_100));
    let w2 = e.fade_weight(0).expect("second crossfade installed");
    assert_eq!(
        w.to_bits(),
        w2.to_bits(),
        "the new fade continues at the old weight"
    );
    for _ in 0..20 {
        e.fill(&mut block);
        assert!(block.iter().all(|x| x.is_finite()), "output stays finite");
    }
}

#[test]
fn nan_pan_is_sanitized_not_mixed() {
    let mut e = Engine::new(44_100);
    let p = e.load(&doc(0.5));
    let h = e.play_looping(p);
    e.set_pan(h, f32::NAN, Tween::IMMEDIATE); // clamp() passes NaN through
    let mut out = vec![0.0f32; 256];
    e.fill(&mut out);
    assert!(
        out.iter().all(|x| x.is_finite()),
        "a NaN pan must not poison the whole mix"
    );
    assert!(peak(&out) > 0.0);
}

#[test]
fn engine_single_instance_matches_offline_bounce() {
    // The runtime's headline promise: one sounding instance through
    // Engine::fill is byte-identical to an offline bounce.
    let d = doc(0.5);
    let (exp_l, exp_r) = crate::player::render_stereo(&d);
    let n = exp_l.len();

    let mut e = Engine::new(44_100);
    let p = e.load(&d);
    e.play(p); // one-shot
    let mut got = Vec::with_capacity(n * 2);
    while got.len() < n * 2 {
        let mut block = vec![0.0f32; 257 * 2];
        e.fill(&mut block);
        got.extend_from_slice(&block);
    }
    let bits = |s: &[f32]| s.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    let gl: Vec<f32> = got[..n * 2].iter().step_by(2).copied().collect();
    let gr: Vec<f32> = got[..n * 2].iter().skip(1).step_by(2).copied().collect();
    assert_eq!(bits(&gl), bits(&exp_l), "left byte-identical");
    assert_eq!(bits(&gr), bits(&exp_r), "right byte-identical");
}

#[test]
fn spsc_threaded_pump_and_drain_is_byte_identical() {
    // The ring's Release/Acquire ordering was previously exercised only
    // single-threaded; soak it across real threads and demand byte-equality.
    let mk = || {
        let mut e = Engine::new(44_100);
        let p = e.load(&doc(0.5));
        e.play_looping(p);
        e
    };
    let total = 22_050usize; // 0.5 s at 44.1 kHz
    let mut reference = mk();
    let mut expected = vec![0.0f32; total * 2];
    reference.fill(&mut expected);

    let (mut ctl, mut rend) = mk().split(2048);
    let producer = std::thread::spawn(move || {
        let mut done = 0usize;
        while done < total {
            done += ctl.pump(512);
        }
    });
    let mut got = Vec::with_capacity(total * 2);
    while got.len() < total * 2 {
        // Wait for a full block so an underrun can't insert fake silence —
        // but once the producer is done, drain the exact tail: `total` isn't
        // a multiple of the block, so demanding full blocks to the end can
        // starve the last partial one (a hang under load, when backpressure
        // shaved the final pumps down to exactly `total`).
        let avail = rend.buffered_frames() * 2;
        if avail >= 192 * 2 || (avail >= 2 && producer.is_finished()) {
            let n = (total * 2 - got.len()).min(if avail >= 192 * 2 { 192 * 2 } else { avail });
            let mut block = vec![0.0f32; n];
            rend.fill(&mut block);
            got.extend_from_slice(&block);
        } else {
            std::thread::yield_now();
        }
    }
    producer.join().unwrap();
    assert_eq!(
        &got[..expected.len()],
        &expected[..],
        "threaded pump/drain diverged from the unsplit engine"
    );
}

#[test]
fn split_zero_ring_is_floored_not_dead() {
    // split(0) used to build a ring that can never hold a whole frame —
    // pump returned 0 forever, silently. It is floored to one frame now.
    let mut e = Engine::new(44_100);
    let p = e.load(&doc(0.5));
    let (mut ctl, mut rend) = e.split(0);
    ctl.play_looping(p);
    assert_eq!(ctl.pump(8), 1, "a one-frame ring pushes a frame at a time");
    let mut out = vec![0.0f32; 2];
    assert_eq!(rend.fill(&mut out), 1);
    assert!(ctl.pump(8) > 0, "and keeps going after a drain");
}

#[test]
fn foreign_handles_cannot_control_coincident_engine_slots() {
    let mut a = Engine::new(44_100);
    let mut b = Engine::new(44_100);
    let patch_a = a.load_patch(&pitch_patch());
    let patch_b = b.load_patch(&pitch_patch());
    let voice_a = a.play_looping(patch_a);
    let voice_b = b.play_looping(patch_b);
    assert_ne!(patch_a, patch_b);
    assert_ne!(voice_a, voice_b);
    assert!(b.prepare(patch_a).is_none());
    assert!(b.param(patch_a, "pitch").is_none());
    let denied = b.play(patch_a);
    assert!(!b.is_active(denied));
    b.set_param(
        voice_b,
        a.param(patch_a, "pitch").unwrap(),
        880.0,
        Tween::IMMEDIATE,
    );
    assert!(b.fade_weight(0).is_none());
    b.stop(voice_a, Tween::IMMEDIATE);
    b.fill(&mut [0.0; 1024]);
    assert!(!b.is_active(voice_a));
    assert!(b.is_active(voice_b));

    let layers_a = a.load(&two_layer_doc());
    let layers_b = b.load(&two_layer_doc());
    let layered_voice = b.play(layers_b);
    assert!(b.layer(layers_a, "arp").is_none());
    b.set_layer_gain(
        layered_voice,
        a.layer(layers_a, "arp").unwrap(),
        0.0,
        Tween::IMMEDIATE,
    );
    assert!(b.fade_weight(1).is_none());
}

#[test]
fn foreign_handles_cannot_control_coincident_mixer_slots() {
    let mut a = Mixer::new(44_100);
    let mut b = Mixer::new(44_100);
    let bus_a = a.bus("music");
    let bus_b = b.bus("music");
    let fx_a = a.fx_bus("fx", vec![]).unwrap();
    let fx_b = b.fx_bus("fx", vec![]).unwrap();
    let source_a = a.add_to(bus_a, Const { l: 1.0, r: 1.0 });
    let source_b = b.add_to(bus_b, Const { l: 1.0, r: 1.0 });
    assert_ne!(bus_a, bus_b);
    assert_ne!(source_a, source_b);
    assert_eq!(b.bus_named("master"), Some(BusId::MASTER));
    assert_eq!(b.bus_named("music"), Some(bus_b));
    assert_eq!(
        b.set_bus_effects(bus_a, vec![]),
        Err(MixerError::UnknownBus)
    );
    assert!(b.get_mut::<Const>(source_a).is_none());
    b.set_bus_gain(bus_a, 0.0);
    b.set_gain(source_a, 0.0);
    b.remove(source_a);
    assert!(b.contains(source_b));
    b.set_send(bus_a, fx_b, 1.0);
    b.set_send(bus_b, fx_a, 1.0);
    let mut frame = [0.0; 2];
    b.fill(&mut frame);
    assert_eq!(frame, [1.0; 2]);
    b.set_bus_gain(bus_b, 0.0);
    b.add_to(bus_a, Const { l: 0.25, r: 0.25 });
    b.fill(&mut frame);
    assert_eq!(frame, [0.25; 2], "unknown destinations fall back to master");
}

#[test]
fn set_bus_effects_on_unknown_bus_errors() {
    let mut m = Mixer::new(44_100);
    let mut other = Mixer::new(44_100);
    other.bus("a");
    let foreign = other.bus("b"); // index 2 — beyond m's buses
    let err = m.set_bus_effects(foreign, Vec::new()).unwrap_err();
    assert_eq!(err, MixerError::UnknownBus);
}

#[test]
fn stream_source_serves_varying_block_sizes() {
    let d: SoundDoc = serde_json::from_str(
        r#"{ "name":"s", "duration":0.2, "root": { "type":"sine", "freq": 440 } }"#,
    )
    .unwrap();
    let mut whole_src = StreamSource::from_doc(&d).unwrap();
    let mut whole = vec![0.0f32; 4410 * 2];
    whole_src.fill(&mut whole);

    let mut s = StreamSource::from_doc(&d).unwrap();
    let mut got = Vec::new();
    // Varying sizes, including one bigger than the pre-allocated scratch.
    for frames in [37usize, 512, 9000, 3, 1000] {
        let mut block = vec![0.0f32; frames * 2];
        s.fill(&mut block);
        got.extend_from_slice(&block);
    }
    assert_eq!(
        &got[..whole.len()],
        &whole[..],
        "block size must not change the stream"
    );
}

#[test]
fn stream_peak_probe_and_output_match_the_finite_bounce_on_overflow() {
    // Each amount is finite and legal. The product overflows only near
    // the sine peaks. Valid samples must still get the measured gain.
    let doc: SoundDoc = serde_json::from_str(
        r#"{
        "name":"overflow", "duration":0.02, "root":{"type":"chain","stages":[
            {"type":"sine","freq":440},
            {"type":"gain","amount":2e19},
            {"type":"gain","amount":2e19}
        ]}
    }"#,
    )
    .unwrap();
    doc.validate().unwrap();
    let expected = crate::render::render(&doc);
    assert!(peak(&expected) > 0.9);
    let mut source = StreamSource::from_doc(&doc).unwrap();
    let mut actual = vec![f32::NAN; expected.len() * 2];
    source.fill(&mut actual);
    for (i, (pair, sample)) in actual.chunks_exact(2).zip(expected).enumerate() {
        assert_eq!(pair[0].to_bits(), sample.to_bits(), "left frame {i}");
        assert_eq!(pair[1].to_bits(), sample.to_bits(), "right frame {i}");
    }
}

#[test]
fn short_channel_input_silences_the_remainder_of_the_device_buffer() {
    let mut device = [f32::NAN; 7];
    write_interleaved(&mut device, 3, &[0.3, -0.1, 0.8]);
    assert_eq!(device, [0.3, -0.1, 0.0, 0.0, 0.0, 0.0, 0.0]);
}
