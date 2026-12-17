//! Heap allocation gates for live playback and pump handoff.
//!
//! A thread-local counter wraps the system allocator in this test binary.
//! Start counting before the first fill, including oversized callbacks.
//! We count allocations, growth and frees. Dropping a finished voice can free
//! memory on the mixing thread. A device callback can use the split Renderer
//! to keep that work on the pump thread.
//!
//! Scheduling, voice construction and command preparation run on the control
//! side, outside the measured region.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use tono_core::adaptive::{AdaptiveMusic, LoopBuffer, Quantize, Stinger};
use tono_core::dsl::{Adsr, SeqWave, SoundDoc};
use tono_core::instrument::{Instrument, InstrumentDesign, Note};
use tono_core::patch::Patch;
use tono_core::runtime::{
    At, AudioSource, Command, Engine, Mixer, Performance, SCRATCH_FRAMES, StreamSource,
};
use tono_core::song::{CompileOptions, Song, note};

// ---------------------------------------------------------------------------
// The counting allocator.
// ---------------------------------------------------------------------------

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
    static FREES: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ENABLED.get() {
            BYTES.set(BYTES.get() + layout.size());
            COUNT.set(COUNT.get() + 1);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ENABLED.get() {
            FREES.set(FREES.get() + 1);
        }
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Vec growth goes through realloc — count it too.
        if ENABLED.get() {
            BYTES.set(BYTES.get() + new_size);
            COUNT.set(COUNT.get() + 1);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

fn start_counting() {
    BYTES.set(0);
    COUNT.set(0);
    FREES.set(0);
    ENABLED.set(true);
}

fn stop_counting() -> usize {
    ENABLED.set(false);
    COUNT.get()
}

// ---------------------------------------------------------------------------
// Fixtures.
// ---------------------------------------------------------------------------

fn amp() -> Adsr {
    Adsr {
        a: 0.005,
        d: 0.1,
        s: 0.8,
        r: 0.2,
        punch: 0.0,
    }
}

/// A small streamable multi-track program at 48 kHz (a plain compiled song
/// streams natively, so the Performance takes the `SongSource::Stream` path).
fn program() -> Arc<tono_core::program::Program> {
    let mut song = Song::new("rt-alloc", 120.0);
    song.add_track("bass", SeqWave::Bass, amp());
    song.add_track("keys", SeqWave::Epiano, amp());
    song.add_pattern("riff", 1, vec![note(0, 4, "C2"), note(8, 4, "G2")]);
    song.add_pattern("stab", 1, vec![note(0, 2, "C4"), note(6, 2, "D#4")]);
    song.arrange_repeat("bass", "riff", 0, 4);
    song.arrange_repeat("keys", "stab", 0, 4);
    Arc::new(
        song.compile(&CompileOptions {
            sample_rate: Some(48_000),
            ..CompileOptions::default()
        })
        .expect("compiles"),
    )
}

fn blip() -> SoundDoc {
    serde_json::from_str(
        r#"{ "name": "blip", "duration": 0.2, "root": { "type": "mul", "inputs": [
            { "type": "sawtooth", "freq": 880 },
            { "type": "env", "a": 0.0, "d": 0.05, "s": 0.0, "r": 0.01 } ] } }"#,
    )
    .unwrap()
}

/// The block sizes under test: odd, typical, the scratch boundary itself,
/// and one LARGER than `SCRATCH_FRAMES`.
const SIZES: [usize; 5] = [333, 512, 1024, SCRATCH_FRAMES, SCRATCH_FRAMES + 4096];

// ---------------------------------------------------------------------------
// The gates.
// ---------------------------------------------------------------------------

#[test]
fn performance_fill_is_allocation_free_from_the_first_call() {
    let mut p = Performance::new(program());
    // Control side: scheduling may allocate (queue growth) — never measured.
    p.schedule(Command::Play, At::Immediate).unwrap();
    // A gain ride lands inside the measured region: executing a scheduled
    // command mid-block is part of the allocation-free promise.
    p.schedule(Command::SetGain(0.7), At::Frame(6 * 1024))
        .unwrap();

    let mut block = vec![0.0f32; SIZES[SIZES.len() - 1] * 2];

    start_counting();
    for _ in 0..3 {
        for size in SIZES {
            p.fill(&mut block[..size * 2]);
        }
    }
    let allocs = stop_counting();
    assert_eq!(allocs, 0, "Performance::fill allocated on the audio path");
}

#[test]
fn prepared_stops_restart_the_same_samples_without_allocating_in_fill() {
    let mut perf = Performance::new(program());
    let mut first = [0.0; 1024];
    perf.schedule(Command::Play, At::Immediate).unwrap();
    perf.fill(&mut first);
    assert!(first.iter().any(|&sample| sample != 0.0));

    for _ in 0..3 {
        perf.schedule(Command::Stop, At::Immediate).unwrap();
        perf.schedule(Command::Play, At::Immediate).unwrap();
        let mut restarted = [0.0; 1024];
        start_counting();
        perf.fill(&mut restarted);
        assert_eq!(stop_counting(), 0, "rewinding allocated in fill");
        assert_eq!(restarted.map(f32::to_bits), first.map(f32::to_bits));
    }
}

#[test]
fn streamed_loop_wraps_and_exits_match_the_bounce_without_allocating() {
    let program = program();
    let (left, right) = program.render_stereo();
    let mut p = Performance::new(program);
    let start = p.transport().frame_at_bar(1) as usize;
    let end = p.transport().frame_at_bar(2) as usize;
    let span = end - start;
    let clear = end + 2 * span + 137;
    p.schedule(Command::SetLoopBars(1, 2), At::Immediate)
        .unwrap();
    p.schedule(Command::Play, At::Immediate).unwrap();
    p.schedule(Command::ClearLoop, At::Frame(clear as u64))
        .unwrap();

    // Cross three wraps, clear mid-pass, then run beyond the cached window.
    let mut audio = vec![0.0; (clear + span + 333) * 2];
    start_counting();
    for block in audio.chunks_mut(2 * 333) {
        p.fill(block);
    }
    assert_eq!(stop_counting(), 0, "a prepared loop allocated inside fill");
    let (frames, _) = audio.as_chunks::<2>();
    for (i, &frame) in frames.iter().enumerate() {
        let pos = if i < end {
            i
        } else if i < clear {
            start + (i - end) % span
        } else {
            start + (clear - end) % span + i - clear
        };
        assert_eq!(
            frame.map(f32::to_bits),
            [left[pos].to_bits(), right[pos].to_bits()],
            "frame {i}"
        );
    }
}

#[test]
fn oversized_first_callback_matches_small_blocks_through_a_swap() {
    let first = program();
    let next = other_program();
    let make = || {
        let mut p = Performance::new(first.clone());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.swap_to(next.clone(), At::Frame(SCRATCH_FRAMES as u64 + 9))
            .unwrap();
        p.schedule(Command::SetGain(0.3), At::Frame(SCRATCH_FRAMES as u64 + 11))
            .unwrap();
        p
    };
    let (mut large, mut small) = (make(), make());
    let frames = SCRATCH_FRAMES * 3 + 47;
    let mut actual = vec![f32::NAN; 2 * frames + 1];
    let mut expected = vec![0.0; actual.len()];
    start_counting();
    let served = large.fill(&mut actual);
    assert_eq!(stop_counting(), 0);
    assert_eq!(served, frames);
    for block in expected.chunks_mut(2 * 137) {
        small.fill(block);
    }
    assert_eq!(large.clock(), frames as u64);
    assert_eq!(large.snapshot(), small.snapshot());
    for (i, (&a, b)) in actual.iter().zip(expected).enumerate() {
        assert!(a.is_finite());
        assert_eq!(a.to_bits(), b.to_bits(), "sample {i}");
    }
}

#[test]
fn nested_live_sources_allocate_no_scratch_on_first_fill_or_after_routing() {
    let make = || {
        let mut engine = Engine::new(48_000);
        let patch = engine.load(&blip());
        engine.play_looping(patch);
        let mut bed = AdaptiveMusic::new(48_000);
        bed.add_layer(engine, 0.0);
        let design = InstrumentDesign::new(Patch::new(blip())).with_vibrato(4.5, 30.0);
        let mut inst = Instrument::new(design, 48_000).unwrap();
        inst.note_on(Note(64), 0.2);
        let mut mixer = Mixer::new(48_000);
        let input = mixer.bus("music");
        mixer.add_to(input, bed);
        mixer.add(inst);
        (mixer, input)
    };
    let (mut a, input_a) = make();
    let (mut b, input_b) = make();
    let mut actual = vec![f32::NAN; (2 * SCRATCH_FRAMES + 1) * 2 + 1];
    let mut expected = vec![0.0; actual.len()];
    for routed in [false, true] {
        if routed {
            for (mixer, input) in [(&mut a, input_a), (&mut b, input_b)] {
                let fx = mixer
                    .fx_bus(
                        "room",
                        vec![tono_core::dsl::Node::Reverb {
                            room: 0.4,
                            mix: 0.25,
                        }],
                    )
                    .unwrap();
                mixer.set_send(input, fx, 0.1);
            }
        }
        actual.fill(f32::NAN);
        start_counting();
        let served = a.fill(&mut actual);
        assert_eq!(stop_counting(), 0, "routing enabled: {routed}");
        assert_eq!(served, actual.len() / 2);
        for block in expected.chunks_mut(2 * 111) {
            b.fill(block);
        }
        assert!(actual.iter().any(|x| x.abs() > 0.01));
        for (i, (&x, &y)) in actual.iter().zip(&expected).enumerate() {
            assert!(x.is_finite());
            assert_eq!(x.to_bits(), y.to_bits(), "sample {i}");
        }
    }
}

#[test]
fn changing_a_running_loop_and_seeking_keeps_fill_allocation_free() {
    let program = program();
    let (left, right) = program.render_stereo();
    let mut p = Performance::new(program);
    let bar = p.transport().frame_at_bar(1) as usize;
    p.schedule(Command::SetLoopBars(0, 1), At::Immediate)
        .unwrap();
    p.schedule(Command::Play, At::Immediate).unwrap();
    let mut block = [0.0; 512];
    let mut remaining = bar + 137;
    while remaining > 0 {
        let frames = remaining.min(block.len() / 2);
        p.fill(&mut block[..frames * 2]);
        remaining -= frames;
    }

    let now = p.clock();
    p.schedule(Command::SetLoopBars(1, 2), At::Frame(now + 8))
        .unwrap();
    p.schedule(Command::SeekBar(1), At::Frame(now + 8)).unwrap();
    p.schedule(Command::Stop, At::Frame(now + 16)).unwrap();
    p.schedule(Command::ClearLoop, At::Frame(now + 20)).unwrap();
    p.schedule(Command::Play, At::Frame(now + 20)).unwrap();
    start_counting();
    p.fill(&mut block);
    assert_eq!(stop_counting(), 0);
    let (frames, _) = block.as_chunks::<2>();
    for (i, &frame) in frames.iter().enumerate() {
        let pos = match i {
            0..8 => 137 + i,
            8..16 => bar + i - 8,
            16..20 => {
                assert_eq!(frame, [0.0, 0.0]);
                continue;
            }
            _ => i - 20,
        };
        assert_eq!(
            frame.map(f32::to_bits),
            [left[pos].to_bits(), right[pos].to_bits()],
            "frame {i}"
        );
    }
}

#[test]
fn performance_fill_firing_a_stinger_is_allocation_free() {
    let program = program();
    let mut p = Performance::new(program.clone());
    p.start_capture();
    p.schedule(Command::Play, At::Immediate).unwrap();
    // Schedule-time work (the stinger's render + voice-capacity reserve)
    // happens HERE, off the audio path — before counting starts.
    p.stinger(&blip(), 0.8, At::Frame(8 * 1024)).unwrap();
    let samples: Arc<[f32]> = vec![0.2; 256].into();
    for _ in 0..8 {
        p.schedule(
            Command::Stinger {
                samples: samples.clone(),
                gain: 0.5,
            },
            At::Frame(8 * 1024),
        )
        .unwrap();
    }

    let mut replay = Performance::new(program);
    replay.replay(&p.stop_capture());
    for mut performance in [p, replay] {
        let mut block = [0.0f32; 1024 * 2];
        performance.fill(&mut block);
        start_counting();
        for _ in 0..12 {
            performance.fill(&mut block);
        }
        let allocs = stop_counting();
        assert_eq!(
            performance.metrics().stingers_fired,
            9,
            "all queued stingers fired"
        );
        assert_eq!(allocs, 0, "firing scheduled or replayed stingers allocated");
    }
}

#[test]
fn adaptive_fill_firing_scheduled_stingers_is_allocation_free() {
    let mut music = AdaptiveMusic::new(48_000);
    music.add_layer(LoopBuffer::from_doc(&blip()), 0.0);
    music.set_tempo(120.0, 4); // a beat every 24 000 frames
    // The renders and the queue's growth happen here, off the audio path.
    // The caller keeps the stingers, so a finished one frees nothing in fill.
    let a = Stinger::render(&blip(), 48_000);
    let b = music.render_stinger(&blip());
    music.play_stinger_at(&a, Quantize::AtBeat(1));
    music.play_stinger_at(&b, Quantize::Beat);
    music.play_stinger_at(&a, Quantize::AtBeat(2));

    let mut block = vec![0.0f32; 1024 * 2];
    start_counting();
    for _ in 0..60 {
        music.fill(&mut block); // past beat 2: all three fire mid-block
    }
    let allocs = stop_counting();
    assert_eq!(
        allocs, 0,
        "firing a scheduled stinger inside AdaptiveMusic::fill must not allocate"
    );
}

#[test]
fn stream_source_fill_is_allocation_free_from_the_first_call() {
    let program = program();
    let mut src = StreamSource::from_doc(&program.doc).expect("the program streams");
    let mut block = vec![0.0f32; SIZES[SIZES.len() - 1] * 2];
    start_counting();
    for _ in 0..3 {
        for size in SIZES {
            src.fill(&mut block[..size * 2]);
        }
    }
    assert_eq!(
        stop_counting(),
        0,
        "StreamSource::fill allocated on the audio path"
    );
}

#[test]
fn split_engine_handles_large_first_blocks_and_underruns_without_heap_traffic() {
    let mut engine = Engine::new(48_000);
    let patch = engine.load(&blip());
    engine.play_looping(patch);
    let capacity = SCRATCH_FRAMES * 2 + 5;
    let (mut ctl, mut rend) = engine.split(capacity);
    let mut block = vec![f32::NAN; capacity * 2];
    start_counting();
    for size in [capacity, 128, 333, 512, 1024] {
        assert_eq!(ctl.pump(size), size);
        assert_eq!(rend.fill(&mut block[..size * 2]), size);
    }
    rend.fill(&mut block[..2]);
    assert_eq!(stop_counting(), 0);
    assert_eq!(FREES.get(), 0);
    assert_eq!(ctl.underrun_frames(), 1);
    assert_eq!(block[..2], [0.0, 0.0]);
}

/// A small second program for swap tests (a plain lead, also streamable).
fn other_program() -> Arc<tono_core::program::Program> {
    let mut song = Song::new("rt-alloc-other", 100.0);
    song.tempo_map.push(tono_core::dsl::TempoPoint {
        at: tono_core::units::Beat::zero(),
        bpm: 100.0,
    });
    song.add_track("lead", SeqWave::Square, amp());
    song.tracks[0].notes.push(note(0, 16, "A4"));
    Arc::new(
        song.compile(&CompileOptions {
            sample_rate: Some(48_000),
            ..CompileOptions::default()
        })
        .expect("compiles"),
    )
}

#[test]
fn performance_fill_across_a_swap_is_allocation_free() {
    let mut p = Performance::new(program());
    p.schedule(Command::Play, At::Immediate).unwrap();
    // The new program's source builds HERE, at schedule time (a full probe
    // render) — off the audio path, before counting starts.
    p.swap_to(other_program(), At::Frame(8 * 1024)).unwrap();

    let mut block = vec![0.0f32; 1024 * 2];
    for _ in 0..4 {
        p.fill(&mut block); // frames 0..4096, counted off
    }
    start_counting();
    for _ in 0..12 {
        p.fill(&mut block); // the swap executes at frame 8192, mid-block
    }
    let allocs = stop_counting();
    assert_eq!(p.metrics().swaps, 1, "the swap really happened");
    assert_eq!(
        allocs, 0,
        "executing a swap inside Performance::fill must not render or allocate \
         (the source built at schedule time)"
    );
}

/// Count total requested bytes, including temporary allocations. Only the
/// output planes should scale with length for these graphs (no seq or stems).
#[test]
fn bounce_scratch_is_independent_of_duration() {
    let mixer: SoundDoc = serde_json::from_str(
        r#"{
        "name":"desk", "duration":1, "root":{"type":"tracks", "tracks":[
            {"id":"lead","bus":"fx","node":{"type":"mix","inputs":[
                {"type":"sawtooth","freq":110},{"type":"sine","freq":220}]}},
            {"id":"pad","node":{"type":"noise","color":"pink"}},
            {"id":"bass","node":{"type":"square","freq":55}},
            {"id":"hat","node":{"type":"noise","color":"white"}}
        ], "buses":[{"id":"fx","effects":[]}]}
    }"#,
    )
    .unwrap();
    for (mut doc, planes) in [(mixer, 3), (blip(), 1)] {
        doc.sample_rate = 48_000;
        let mut costs = Vec::new();
        for seconds in [0.25, 2.0] {
            doc.duration = seconds;
            doc.validate().unwrap();
            start_counting();
            let product = tono_core::render::render_product(&doc);
            stop_counting();
            let bytes = BYTES.get();
            assert_eq!(product.mono.len(), doc.frame_count());
            let output = planes * std::mem::size_of_val(product.mono.as_slice());
            costs.push(bytes - output);
            eprintln!(
                "{} {seconds}s: {bytes} bytes total, {} scratch",
                doc.name,
                bytes - output
            );
        }
        assert!(
            costs[1] <= costs[0] + 4096,
            "{} scratch grew: {costs:?}",
            doc.name
        );
    }
}

/// Construct two identical phrases with different amounts of silence between
/// them. Only count the graph itself. No full-length output is requested.
#[test]
fn a_long_rest_does_not_cost_a_sequence_buffer() {
    let mut doc: SoundDoc = serde_json::from_str(
        r#"{
        "name":"rests", "duration":2, "sample_rate":48000,
        "root":{"type":"seq", "wave":"noise", "bpm":120, "steps_per_beat":4,
            "env":{"a":0.001,"d":0.01,"s":0.7,"r":0.02},
            "notes":[{"step":14,"len":1,"pitch":220},
                     {"step":0,"len":1,"pitch":220}]}
    }"#,
    )
    .unwrap();
    let mut render_phrase = |seconds: u32| {
        doc.duration = seconds as f32;
        if let tono_core::dsl::Node::Seq { notes, .. } = &mut doc.root {
            notes[0].step = seconds * 8 - 2;
        }
        doc.validate().unwrap();
        start_counting();
        let mut graph = tono_core::streaming::StreamGraph::try_from_doc(&doc).unwrap();
        stop_counting();
        let bytes = BYTES.get();
        eprintln!("{seconds}s sparse sequence allocated {bytes} bytes");
        let mut phrase = [0.0; 12000];
        let mut block = [0.0; 513];
        start_counting();
        graph.fill(&mut phrase[..6000]);
        let mut rest = doc.frame_count() - 18000;
        while rest > 0 {
            let n = rest.min(block.len());
            graph.fill(&mut block[..n]);
            assert!(block[..n].iter().all(|s| *s == 0.0));
            rest -= n;
        }
        graph.fill(&mut phrase[6000..]);
        assert_eq!(stop_counting(), 0);
        assert!(phrase.chunks(6000).all(|p| p.iter().any(|x| x.abs() > 0.1)));
        (bytes, phrase.map(f32::to_bits))
    };
    let (short, first) = render_phrase(2);
    let (long, second) = render_phrase(120);
    for (i, (a, b)) in first.iter().zip(&second).enumerate() {
        assert_eq!(a, b, "different phrase sample {i}");
    }
    assert!(long <= short + 4096, "rest added {} bytes", long - short);
}

/// With the same chord and polyphony, a longer sustain must not require more
/// storage. Exercise both the original cursor and the clone used for peak scans.
#[test]
fn dense_sequences_keep_voice_state_and_fill_without_allocating() {
    let mut doc: SoundDoc = serde_json::from_str(
        r#"{"name":"sustain", "seed":55, "duration":2, "sample_rate":48000,
        "root":{"type":"seq", "wave":"flute", "bpm":120, "steps_per_beat":4,
            "env":{"a":0.001,"d":0.01,"s":0.7,"r":0.02},
            "notes":[{"step":1,"len":16,"pitch":330},{"step":0,"len":16,"pitch":220},
                     {"step":1,"len":16,"pitch":440},{"step":0,"len":16,"pitch":550}]}
        }"#,
    )
    .unwrap();
    let mut build = |seconds: u32| {
        doc.duration = seconds as f32;
        if let tono_core::dsl::Node::Seq { notes, .. } = &mut doc.root {
            for n in notes {
                n.len = seconds * 8;
            }
        }
        doc.validate().unwrap();
        start_counting();
        let mut graph = tono_core::streaming::StreamGraph::try_from_doc(&doc).unwrap();
        let mut probe = graph.clone();
        stop_counting();
        let bytes = BYTES.get();
        eprintln!("{seconds}s dense sequence and clone allocated {bytes} bytes");
        let mut left = [0.0; 8193];
        let mut right = [0.0; 8193];
        start_counting();
        for block in left.chunks_mut(113) {
            graph.fill(block);
        }
        probe.fill(&mut right);
        assert_eq!(stop_counting(), 0);
        assert_eq!(FREES.get(), 0);
        assert!(left.iter().any(|x| x.abs() > 0.1));
        assert!(
            left.iter()
                .zip(&right)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        bytes
    };
    let short = build(2);
    let long = build(120);
    assert!(long <= short + 4096, "sustain added {} bytes", long - short);
}
