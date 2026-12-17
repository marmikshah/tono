//! Real-time allocation gates: the audio-callback
//! paths must not touch the heap once their scratch is grown.
//!
//! A counting [`GlobalAlloc`] wraps the system allocator for THIS test crate
//! only (a `#[global_allocator]` is one-per-crate, which is why this gets its
//! own integration test file). Each test warms up with counting off, then
//! enables the counter across the measured `fill` calls and demands zero.
//!
//! The documented boundary (runtime/mod.rs, `SCRATCH_FRAMES`): the runtime's
//! scratch is pre-sized to 8192 frames at construction; a block LARGER than
//! that grows the scratch exactly once, on the first such call. So the first
//! oversized `fill` may allocate (that growth is asserted once, explicitly),
//! and every call after it — at any block size up to the largest seen — must
//! be allocation-free.
//!
//! Counting is thread-local so allocations from another test or the test
//! harness cannot contaminate the measured audio path.
//!
//! Not covered (documented control-side operations, off the audio path):
//! scheduling commands, `Performance::stinger`/`swap_to` and the
//! `AdaptiveMusic` stinger calls (they render or reserve at schedule time),
//! and `Pump::pump` (the control thread's own buffer).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use tono_core::adaptive::{AdaptiveMusic, LoopBuffer, Quantize, Stinger};
use tono_core::dsl::{Adsr, SeqWave, SoundDoc};
use tono_core::runtime::{
    At, AudioSource, Command, Engine, Performance, SCRATCH_FRAMES, StreamSource,
};
use tono_core::song::{CompileOptions, Song, note};

// ---------------------------------------------------------------------------
// The counting allocator.
// ---------------------------------------------------------------------------

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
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
fn performance_fill_is_allocation_free_after_warmup() {
    let mut p = Performance::new(program());
    // Control side: scheduling may allocate (queue growth) — never measured.
    p.schedule(Command::Play, At::Immediate).unwrap();
    // A gain ride lands inside the measured region: executing a scheduled
    // command mid-block is part of the allocation-free promise.
    p.schedule(Command::SetGain(0.7), At::Frame(6 * 1024))
        .unwrap();

    // Warm up every block size with counting OFF. The oversized block grows
    // the scratch once here (performance.rs render_slice's first-use growth).
    let mut block = vec![0.0f32; SIZES[SIZES.len() - 1] * 2];
    for size in SIZES {
        p.fill(&mut block[..size * 2]);
    }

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
fn performance_first_oversized_fill_grows_scratch_once() {
    let mut p = Performance::new(program());
    p.schedule(Command::Play, At::Immediate).unwrap();
    // Blocks at or under SCRATCH_FRAMES never allocate: the scratch was
    // pre-sized at construction.
    let mut block = vec![0.0f32; (SCRATCH_FRAMES + 4096) * 2];
    p.fill(&mut block[..512 * 2]);
    start_counting();
    p.fill(&mut block[..SCRATCH_FRAMES * 2]);
    assert_eq!(stop_counting(), 0, "scratch-boundary block must not grow");

    // The first block LARGER than SCRATCH_FRAMES grows the scratch exactly
    // once — the documented boundary (this call MAY allocate).
    start_counting();
    p.fill(&mut block[..(SCRATCH_FRAMES + 4096) * 2]);
    let growth = stop_counting();
    assert!(growth > 0, "the first oversized fill grows the scratch");
    start_counting();
    p.fill(&mut block[..(SCRATCH_FRAMES + 4096) * 2]);
    p.fill(&mut block[..(SCRATCH_FRAMES + 4096) * 2]);
    assert_eq!(
        stop_counting(),
        0,
        "the oversized scratch is grown once, then reused"
    );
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
    music.fill(&mut block); // warm-up: grows the bed's scratch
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
fn stream_source_fill_is_allocation_free_after_warmup() {
    let program = program();
    let mut src = StreamSource::from_doc(&program.doc).expect("the program streams");
    let mut block = vec![0.0f32; SIZES[SIZES.len() - 1] * 2];
    for size in SIZES {
        src.fill(&mut block[..size * 2]); // warm-up: oversized grows scratch once
    }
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
fn renderer_fill_is_allocation_free() {
    let mut engine = Engine::new(48_000);
    let patch = engine.load(&blip());
    engine.play_looping(patch);
    let (mut ctl, mut rend) = engine.split(4096);
    ctl.pump(1024); // control side: the pump buffer grows here, never measured
    let mut block = vec![0.0f32; 1024 * 2];
    rend.fill(&mut block[..512 * 2]); // warm-up (the Renderer owns no scratch)
    start_counting();
    for size in [128usize, 333, 512, 1024] {
        ctl.pump(size); // keep the ring fed (control thread's job)
        rend.fill(&mut block[..size * 2]);
    }
    assert_eq!(
        stop_counting(),
        0,
        "Renderer::fill allocated on the audio path"
    );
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
