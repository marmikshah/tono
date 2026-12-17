use super::*;
use crate::dsl::{Adsr, SeqWave};
use crate::song::{CompileOptions, Song, note};

fn amp() -> Adsr {
    Adsr {
        a: 0.005,
        d: 0.1,
        s: 0.8,
        r: 0.2,
        punch: 0.0,
    }
}

fn demo_program() -> Arc<Program> {
    let mut song = Song::new("perf-demo", 120.0);
    song.add_track("bass", SeqWave::Bass, amp());
    song.add_track("keys", SeqWave::Epiano, amp());
    song.add_pattern("riff", 1, vec![note(0, 4, "C2"), note(8, 4, "G2")]);
    song.add_pattern("stab", 1, vec![note(0, 2, "C4"), note(6, 2, "D#4")]);
    song.arrange_repeat("bass", "riff", 0, 4);
    song.arrange_repeat("keys", "stab", 0, 4);
    song.sections.push(crate::song::Section {
        name: "second".into(),
        bar: 2,
        bars: 2,
    });
    Arc::new(song.compile(&CompileOptions::default()).unwrap())
}

fn other_program() -> Arc<Program> {
    let mut song = Song::new("perf-other", 100.0);
    song.add_track("lead", SeqWave::Square, amp());
    song.tracks[0].notes.push(note(0, 16, "A4"));
    Arc::new(song.compile(&CompileOptions::default()).unwrap())
}

fn other_program_at(sample_rate: u32) -> Arc<Program> {
    let mut song = Song::new("perf-other-rate", 100.0);
    song.add_track("lead", SeqWave::Square, amp());
    song.tracks[0].notes.push(note(0, 16, "A4"));
    Arc::new(
        song.compile(&CompileOptions {
            sample_rate: Some(sample_rate),
            ..CompileOptions::default()
        })
        .unwrap(),
    )
}

fn stinger_doc() -> SoundDoc {
    serde_json::from_str(
        r#"{ "name": "blip", "duration": 0.2, "root": { "type": "mul", "inputs": [
            { "type": "sawtooth", "freq": 880 },
            { "type": "env", "a": 0.0, "d": 0.05, "s": 0.0, "r": 0.01 } ] } }"#,
    )
    .unwrap()
}

fn bounce_interleaved(program: &Program) -> Vec<f32> {
    let (l, r) = program.render_stereo();
    let mut out = Vec::with_capacity(l.len() * 2);
    for i in 0..l.len() {
        out.push(l[i]);
        out.push(r[i]);
    }
    out
}

fn fill_all(p: &mut Performance, frames: usize, block: usize) -> Vec<f32> {
    let mut got = Vec::with_capacity(frames * 2);
    while got.len() < frames * 2 {
        let take = block.min(frames - got.len() / 2);
        let mut buf = vec![0.0f32; take * 2];
        p.fill(&mut buf);
        got.extend_from_slice(&buf);
    }
    got
}

fn bits(s: &[f32]) -> Vec<u32> {
    s.iter().map(|x| x.to_bits()).collect()
}

#[test]
fn plays_byte_identical_to_the_bounce() {
    let program = demo_program();
    let expected = bounce_interleaved(&program);
    let mut p = Performance::new(program.clone());
    assert!(program.is_streamable(), "the demo streams natively");
    p.schedule(Command::Play, At::Immediate).unwrap();
    for block in [1usize, 7, 64, 333, 4096] {
        let mut p = Performance::new(program.clone());
        p.schedule(Command::Play, At::Immediate).unwrap();
        let got = fill_all(&mut p, expected.len() / 2, block);
        assert_eq!(bits(&got), bits(&expected), "block size {block} diverged");
    }
}

#[test]
fn a_prepared_position_is_rechecked_against_an_intervening_swap() {
    let target = other_program();
    let mut p = Performance::new(demo_program());
    let stop = PositionChange::Stop;
    let job = p.playback_at(16).preparation(&stop).unwrap();
    let audio = job.run();
    // A different control thread inserts a replacement before the stop.
    p.swap_to(target.clone(), At::Frame(8)).unwrap();
    let new_job = p
        .playback_at(16)
        .prepare_position(&stop, &mut Some((job, audio)))
        .unwrap_err();
    // The replacement has its own restart state and stays streamed.
    let audio = new_job.run();
    assert!(
        p.playback_at(16)
            .prepare_position(&stop, &mut Some((new_job, audio)))
            .is_ok()
    );
    assert!(matches!(
        p.playback_at(16).source,
        playback::SongSource::Stream { .. }
    ));
    assert!(Arc::ptr_eq(&p.playback_at(16).program, &target));
}

#[test]
fn a_stream_stops_at_the_exact_program_end_inside_a_block() {
    let mut program = other_program();
    let edited = Arc::make_mut(&mut program);
    // An oscillator would continue past the finite document if the block
    // were handed to the free-running stream in its entirety.
    edited.doc.root = serde_json::from_str(r#"{"type":"sine","freq":440}"#).unwrap();
    edited.hash = edited.computed_hash();
    edited.verify().unwrap();
    let mut p = Performance::new(program);
    let frames = p.transport().length_frames() as usize;
    p.schedule(Command::Play, At::Immediate).unwrap();
    let audio = fill_all(&mut p, frames + 128, frames + 128);
    assert!(audio[..frames * 2].iter().any(|&x| x != 0.0));
    assert!(audio[frames * 2..].iter().all(|&x| x == 0.0));
    assert_eq!(p.transport().state(), TransportState::Stopped);
}

#[test]
fn commands_at_the_exclusive_end_wait_together() {
    let mut p = Performance::new(demo_program());
    p.schedule(Command::Play, At::Immediate).unwrap();
    p.schedule(Command::Pause, At::Frame(17)).unwrap();
    p.schedule(Command::Play, At::Frame(17)).unwrap();
    p.fill(&mut [0.0; 34]);
    p.fill(&mut []);
    assert_eq!(p.queue_depth(), 2);
    assert_eq!(p.transport().state(), TransportState::Playing);
    p.fill(&mut [0.0; 2]);
    assert_eq!(p.metrics().commands_executed, 3);
    assert_eq!(p.transport().position_frames(), 18);
}

#[test]
fn scheduled_gain_lands_on_the_exact_frame() {
    let program = demo_program();
    let expected = bounce_interleaved(&program);
    let at = 10_000usize;
    let mut p = Performance::new(program);
    p.schedule(Command::Play, At::Immediate).unwrap();
    p.schedule(Command::SetGain(0.0), At::Frame(at as u64))
        .unwrap();
    let got = fill_all(&mut p, expected.len() / 2, 512);
    // Before the command: byte-identical to the bounce.
    assert_eq!(bits(&got[..at * 2]), bits(&expected[..at * 2]));
    // Well after it (past the ramp and its block-boundary wind-down):
    // silence.
    let tail_rms: f32 = {
        let start = (at + 1_024) * 2;
        let sum: f32 = got[start..].iter().map(|x| x * x).sum();
        (sum / (got.len() - start) as f32).sqrt()
    };
    assert_eq!(tail_rms, 0.0, "gain 0 after the ramp");
    assert_eq!(p.metrics().commands_executed, 2);
}

#[test]
fn seek_and_loop_reproduce_the_bounce_region() {
    let program = demo_program();
    let expected = bounce_interleaved(&program);
    // Seek to bar 2 (beat 8, 4 s at 120 BPM — wait: 8 beats × 0.5 s = 4 s;
    // the demo is longer than that? length is 4 bars + tail).
    let bar2 = {
        let t = Transport::for_program(&program);
        t.frame_at_bar(2) as usize
    };
    let mut p = Performance::new(program.clone());
    p.schedule(Command::SeekBar(2), At::Immediate).unwrap();
    p.schedule(Command::Play, At::Immediate).unwrap();
    let got = fill_all(&mut p, 8_000, 512);
    assert_eq!(bits(&got), bits(&expected[bar2 * 2..(bar2 + 8_000) * 2]));
    // Loop bars 1..2: the wrapped second pass repeats the region.
    let mut p = Performance::new(program);
    p.schedule(Command::SetLoopBars(1, 2), At::Immediate)
        .unwrap();
    p.schedule(Command::SeekBar(1), At::Immediate).unwrap();
    p.schedule(Command::Play, At::Immediate).unwrap();
    let bar1 = {
        let t = Transport::for_program(p.program());
        t.frame_at_bar(1) as usize
    };
    let span = bar2 - bar1;
    let got = fill_all(&mut p, span + 2_000, 256);
    assert_eq!(
        bits(&got[..2_000 * 2]),
        bits(&expected[bar1 * 2..(bar1 + 2_000) * 2]),
        "first pass"
    );
    assert_eq!(
        bits(&got[span * 2..(span + 2_000) * 2]),
        bits(&expected[bar1 * 2..(bar1 + 2_000) * 2]),
        "the wrapped pass repeats the loop region exactly"
    );
}

#[test]
fn section_transition_lands_on_the_section_bar() {
    let program = demo_program();
    let expected = bounce_interleaved(&program);
    let bar2 = {
        let t = Transport::for_program(&program);
        t.frame_at_bar(2) as usize
    };
    let mut p = Performance::new(program);
    p.schedule(Command::Play, At::Immediate).unwrap();
    p.transition_to_section("second", At::Frame(5_000)).unwrap();
    let got = fill_all(&mut p, 12_000, 512);
    assert_eq!(
        bits(&got[5_000 * 2..7_000 * 2]),
        bits(&expected[bar2 * 2..(bar2 + 2_000) * 2]),
        "post-transition audio is the section's first bar"
    );
    // An unknown section is a structured error, not a silence.
    let mut p = Performance::new(demo_program());
    assert!(p.transition_to_section("nope", At::Immediate).is_err());

    let mut p = Performance::new(other_program());
    p.swap_to(demo_program(), At::Frame(100)).unwrap();
    assert!(p.transition_to_section("second", At::Frame(99)).is_err());
    p.transition_to_section("second", At::Frame(100)).unwrap();
    fill_all(&mut p, 101, 101);
    assert_eq!(p.transport().position_frames(), bar2 as u64 + 1);
}

#[test]
fn master_gain_scales_swap_tails_and_stingers() {
    let program = other_program();
    let target = demo_program();
    let mix = |gain| {
        let mut p = Performance::new(program.clone());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.schedule(Command::SetGain(gain), At::Immediate).unwrap();
        fill_all(&mut p, GAIN_RAMP_FRAMES as usize + 1, 17);
        p.swap_to(target.clone(), At::Immediate).unwrap();
        p.stinger(&stinger_doc(), 1.0, At::Immediate).unwrap();
        fill_all(&mut p, SWAP_FADE_FRAMES as usize + 64, 17)
    };
    let reference = mix(1.0);
    assert!(reference.iter().any(|&sample| sample != 0.0));
    for gain in [0.0, 0.25] {
        let expected: Vec<_> = reference.iter().map(|sample| sample * gain).collect();
        assert_eq!(mix(gain), expected);
    }
}

#[test]
fn nonfinite_gain_controls_do_not_poison_a_running_ramp() {
    let program = demo_program();
    let play = |invalid: bool| {
        let mut p = Performance::new(program.clone());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.schedule(Command::SetGain(0.25), At::Frame(32)).unwrap();
        if invalid {
            for (i, value) in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY]
                .into_iter()
                .enumerate()
            {
                p.schedule(Command::SetGain(value), At::Frame(33 + i as u64))
                    .unwrap();
            }
        }
        let audio = fill_all(&mut p, 1024, 37);
        let mut snapshot = p.snapshot();
        snapshot.master_gain = f32::NAN;
        p.apply_snapshot(&snapshot);
        assert_eq!(p.snapshot().master_gain, 0.25);
        audio
    };
    assert_eq!(play(true), play(false));
}

#[test]
fn an_incomplete_stinger_frame_does_not_keep_the_voice_alive() {
    let mut p = Performance::new(demo_program());
    let samples: Arc<[f32]> = Arc::from([0.2, 0.4, 0.9]);
    p.schedule(
        Command::Stinger {
            samples: samples.clone(),
            gain: 1.0,
        },
        At::Immediate,
    )
    .unwrap();
    let mut block = [f32::NAN; 5];
    assert_eq!(p.fill(&mut block), 2);
    assert_eq!(block, [0.2, 0.4, 0.0, 0.0, 0.0]);
    assert_eq!(Arc::strong_count(&samples), 1);
}

#[test]
fn stinger_fires_on_the_exact_beat() {
    let program = demo_program();
    let stinger = stinger_doc();
    // Beat 4 at 120 BPM = 2 s = frame 88 200 at 44 100.
    let at = {
        let t = Transport::for_program(&program);
        t.frame_at_beat(4.0) as usize
    };
    let mut p = Performance::new(program.clone());
    p.schedule(Command::Play, At::Immediate).unwrap();
    p.stinger(&stinger, 1.0, At::Beat(4.0)).unwrap();
    let got = fill_all(&mut p, at + 4_000, 512);
    // The stinger's first sample lands exactly on the beat (the blip's
    // env has a 0 attack, so the onset is immediate and large).
    let before = &got[(at - 8) * 2..at * 2];
    let after = &got[at * 2..(at + 64) * 2];
    let bmax = before.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    let amax = after.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    assert!(amax > bmax, "the stinger onset lands on the beat");
    // The onset lands within the beat's first frames (the blip's env has
    // a 0 attack, so sample 0 is 0 and the saw is audible immediately).
    let mix_window = &got[at * 2..(at + 64) * 2];
    let bounce = bounce_interleaved(&program);
    let diverges = mix_window
        .iter()
        .zip(&bounce[at * 2..(at + 64) * 2])
        .any(|(a, b)| (a - b).abs() > 1e-6);
    assert!(diverges, "the mix at the beat carries the stinger");
    assert_eq!(p.metrics().stingers_fired, 1);
}

#[test]
fn swapping_a_signal_onto_itself_does_not_double_its_level() {
    let program = other_program();
    let reference = bounce_interleaved(&program);
    let n = SWAP_FADE_FRAMES as usize + 17;
    assert!(reference[..2 * n].iter().any(|x| x.abs() > 0.01));
    for state in [None, Some(Command::Play), Some(Command::Pause)] {
        let mut p = Performance::new(program.clone());
        if let Some(command) = state {
            p.schedule(command, At::Immediate).unwrap();
        }
        p.swap_to(program.clone(), At::Immediate).unwrap();
        let actual = fill_all(&mut p, n, 137);
        for (i, (a, b)) in actual.iter().zip(&reference).enumerate() {
            assert!((a - b).abs() <= f32::EPSILON, "sample {i}: {a} vs {b}");
        }
    }
}

#[test]
fn swapping_a_paused_program_cannot_restart_its_tail() {
    let target = other_program();
    let mut p = Performance::new(demo_program());
    p.schedule(Command::Play, At::Immediate).unwrap();
    p.schedule(Command::Pause, At::Frame(300)).unwrap();
    p.swap_to(target.clone(), At::Frame(420)).unwrap();
    let actual = fill_all(&mut p, 1700, 313);
    let reference = bounce_interleaved(&target);
    assert_eq!(bits(&actual[840..]), bits(&reference[..actual.len() - 840]));
}

#[test]
fn swap_crossfades_deterministically() {
    let run = || {
        let mut p = Performance::new(demo_program());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.swap_to(other_program(), At::Frame(20_000)).unwrap();
        fill_all(&mut p, 60_000, 512)
    };
    let a = run();
    let b = run();
    assert_eq!(bits(&a), bits(&b), "the swap is deterministic");
    // Click-free: no outlier discontinuity at the swap point (the
    // crossfade blends the two programs).
    let window = &a[19_000 * 2..21_500 * 2];
    let max_step = window
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0f32, f32::max);
    assert!(max_step < 1.5, "no click at the swap ({max_step})");
    assert_eq!(Performance::new(demo_program()).metrics().swaps, 0);
}

#[test]
fn capture_and_replay_reproduces_the_take() {
    let program = demo_program();
    let scripted = |p: &mut Performance| {
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.schedule(Command::SetGain(0.5), At::Frame(8_000)).unwrap();
        p.schedule(Command::SeekBar(1), At::Frame(12_000)).unwrap();
        p.schedule(Command::SetGain(1.0), At::Frame(16_000))
            .unwrap();
    };
    let mut p = Performance::new(program.clone());
    p.start_capture();
    scripted(&mut p);
    let captured = p.stop_capture();
    assert_eq!(captured.len(), 4);
    let take_a = fill_all(&mut p, 40_000, 512);

    let mut q = Performance::new(program);
    q.replay(&captured);
    let take_b = fill_all(&mut q, 40_000, 512);
    assert_eq!(bits(&take_a), bits(&take_b), "replay reproduces the take");
}

#[test]
fn captured_stinger_replays_on_a_fresh_performance() {
    let program = demo_program();
    let mut p = Performance::new(program.clone());
    p.start_capture();
    p.schedule(Command::Play, At::Immediate).unwrap();
    p.stinger(&stinger_doc(), 0.75, At::Frame(1_000)).unwrap();
    let captured = p.stop_capture();
    let take_a = fill_all(&mut p, 12_000, 333);

    let mut q = Performance::new(program);
    q.replay(&captured);
    let take_b = fill_all(&mut q, 12_000, 512);
    assert_eq!(bits(&take_a), bits(&take_b));
    assert_eq!(q.metrics().stingers_fired, 1);
}

#[test]
fn musical_deadlines_are_relative_to_the_current_transport() {
    let mut p = Performance::new(demo_program());
    p.schedule(Command::Play, At::Immediate).unwrap();
    fill_all(&mut p, 1_000, 512);
    p.schedule(Command::Pause, At::Immediate).unwrap();
    fill_all(&mut p, 5_000, 512);
    assert_eq!(p.clock(), 6_000);
    assert_eq!(p.transport().position_frames(), 1_000);

    let next_beat = p.transport().frame_at_beat(1.0);
    p.schedule(Command::SetGain(0.5), At::NextBeat).unwrap();
    let queued = p.queue.last().unwrap();
    assert_eq!(queued.at, 6_000 + next_beat - 1_000);
}

#[test]
fn swap_rejects_a_different_sample_rate_in_core() {
    let mut p = Performance::new(demo_program());
    let err = p
        .swap_to(other_program_at(48_000), At::Immediate)
        .unwrap_err();
    assert!(matches!(err, PerformanceError::BadProgram(_)));
    assert_eq!(p.program().doc.sample_rate, 44_100);
}

#[test]
fn scheduling_and_replay_validate_swaps_before_admission() {
    let original = demo_program();
    let mut p = Performance::new(original.clone());
    p.start_capture();
    let mut edited = other_program();
    Arc::make_mut(&mut edited).hash ^= 1;
    let invalid = [other_program_at(48_000), edited];
    for target in &invalid {
        assert!(matches!(
            p.schedule(Command::Swap(target.clone()), At::Immediate),
            Err(PerformanceError::BadProgram(_))
        ));
    }
    assert_eq!(p.queue_depth(), 0);
    let commands = [
        Command::Swap(invalid[0].clone()),
        Command::Swap(invalid[1].clone()),
        Command::Play,
    ];
    let replay: Vec<_> = commands
        .into_iter()
        .enumerate()
        .map(|(i, command)| TimestampedCommand {
            at_frame: 0,
            seq: i as u64,
            command,
        })
        .collect();
    p.replay(&replay);
    assert!(p.stop_capture().is_empty());
    assert_eq!(p.queue_depth(), 1);
    fill_all(&mut p, 8, 8);
    assert!(Arc::ptr_eq(p.program(), &original));
    assert!(p.transport().is_playing());
    let metrics = p.metrics();
    assert_eq!(metrics.commands_dropped, 2);
    assert_eq!(metrics.commands_executed, 1);
    assert_eq!(metrics.queue_depth_max, 1);
}

#[test]
fn a_queued_loop_uses_the_program_playing_at_its_frame() {
    let original = demo_program();
    let target = other_program();
    let bar = Transport::for_program(&target).frame_at_bar(1) as usize;
    let expected = bounce_interleaved(&target);
    // A swap can be inserted before an already queued loop. On a tie,
    // only a loop submitted after the swap belongs to the new program.
    for (swap_first, loop_frame, loops) in [(false, 51, true), (true, 50, true), (false, 50, false)]
    {
        let mut p = Performance::new(original.clone());
        p.start_capture();
        let swap = Command::Swap(target.clone());
        if swap_first {
            p.schedule(swap.clone(), At::Frame(50)).unwrap();
        }
        p.schedule(Command::SetLoopBars(0, 1), At::Frame(loop_frame))
            .unwrap();
        if !swap_first {
            p.schedule(swap, At::Frame(50)).unwrap();
        }
        let captured = p.stop_capture();
        let got = fill_all(&mut p, 50 + bar + 128, 333);
        assert_eq!(p.transport().loop_range().is_some(), loops);
        let pos = if loops { 0 } else { bar };
        assert_eq!(
            bits(&got[(50 + bar) * 2..]),
            bits(&expected[pos * 2..(pos + 128) * 2])
        );
        let mut replay = Performance::new(original.clone());
        replay.replay(&captured);
        assert_eq!(bits(&fill_all(&mut replay, got.len() / 2, 512)), bits(&got));
    }
}

#[test]
fn a_prepared_stinger_rechecks_capacity_after_other_submissions() {
    let mut p = Performance::new(other_program());
    let deadline = p.command_deadline(&At::NextBeat).unwrap();
    let command = Command::render_stinger(&stinger_doc(), p.sample_rate, 0.5);
    for _ in 0..COMMAND_QUEUE_CAP {
        p.schedule(Command::Play, At::Frame(deadline)).unwrap();
    }
    assert_eq!(
        p.schedule(command, At::Frame(deadline)),
        Err(PerformanceError::QueueFull)
    );
    assert_eq!(
        p.command_deadline(&At::NextBeat),
        Err(PerformanceError::QueueFull)
    );
    assert_eq!(p.metrics().commands_dropped, 2);
    assert_eq!(p.queue_depth(), COMMAND_QUEUE_CAP);
}

#[test]
fn a_full_queue_rejects_and_counts() {
    let mut p = Performance::new(demo_program());
    for i in 0..COMMAND_QUEUE_CAP {
        p.schedule(Command::SetGain(0.5), At::Frame(1_000_000 + i as u64))
            .unwrap();
    }
    let err = p.schedule(Command::Play, At::Immediate).unwrap_err();
    assert_eq!(err, PerformanceError::QueueFull);
    assert_eq!(p.metrics().commands_dropped, 1);
    assert_eq!(p.queue_depth(), COMMAND_QUEUE_CAP);
}

#[test]
fn snapshot_restores_the_control_state() {
    let mut p = Performance::new(demo_program());
    p.schedule(Command::Play, At::Immediate).unwrap();
    fill_all(&mut p, 10_000, 512);
    let snap = p.snapshot();
    let take_a = fill_all(&mut p, 4_000, 512);
    p.apply_snapshot(&snap);
    let take_b = fill_all(&mut p, 4_000, 512);
    assert_eq!(
        bits(&take_a),
        bits(&take_b),
        "the snapshot replays the position"
    );

    let mut stopped = Performance::new(demo_program());
    stopped.active.transport.seek_frame(12_345);
    let snap = stopped.snapshot();
    stopped.apply_snapshot(&snap);
    assert_eq!(stopped.transport().state(), TransportState::Stopped);
    assert_eq!(stopped.transport().position_frames(), 12_345);
}

#[test]
fn gain_ride_and_swap_fade_are_block_size_invariant() {
    // The ramp and crossfade advance per frame, so any blocking yields
    // the same bytes (the threaded soak hammers this across threads).
    let run_gain = |block: usize| {
        let mut p = Performance::new(demo_program());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.schedule(Command::SetGain(0.5), At::Frame(1_000)).unwrap();
        p.schedule(Command::SetGain(1.0), At::Frame(1_500)).unwrap();
        fill_all(&mut p, 8_000, block)
    };
    for block in [1usize, 7, 333, 512, 4096] {
        assert_eq!(
            bits(&run_gain(block)),
            bits(&run_gain(512)),
            "gain ride diverged at block size {block}"
        );
    }
    let run_swap = |block: usize| {
        let mut p = Performance::new(demo_program());
        p.schedule(Command::Play, At::Immediate).unwrap();
        p.swap_to(other_program(), At::Frame(1_000)).unwrap();
        fill_all(&mut p, 8_000, block)
    };
    for block in [1usize, 7, 333, 512, 4096] {
        assert_eq!(
            bits(&run_swap(block)),
            bits(&run_swap(512)),
            "swap crossfade diverged at block size {block}"
        );
    }
}
