use super::*;
use crate::dsl::{Adsr, SeqWave};
use crate::song::note;
use crate::units::MeterPoint;

fn amp() -> Adsr {
    Adsr {
        a: 0.005,
        d: 0.1,
        s: 0.8,
        r: 0.2,
        punch: 0.0,
    }
}

fn demo_song() -> Song {
    let mut song = Song::new("demo", 120.0);
    song.add_track("bass", SeqWave::Bass, amp());
    song.add_track("keys", SeqWave::Epiano, amp());
    song.add_pattern("riff", 1, vec![note(0, 4, "C2"), note(8, 4, "G2")]);
    song.add_pattern("stab", 1, vec![note(4, 2, "C4")]);
    song.arrange("bass", "riff", 0);
    song.arrange("keys", "stab", 0);
    song
}

#[test]
fn voice_params_reach_every_seq_knob() {
    // Every VoiceParams field is named like its seq knob; a set knob must
    // land on the compiled seq node with its value, so a knob added to
    // the catalog can never be silently dropped by the compiler.
    let voice = crate::catalog::VoiceParams {
        duty: Some(0.31),
        fm_ratio: Some(2.5),
        fm_index: Some(7.0),
        fm_strike: Some(0.4),
        pluck_decay: Some(0.95),
        pluck_body: Some(0.2),
        pluck_pick: Some(0.3),
        pluck_tone: Some(-0.4),
        piano_hammer: Some(1.3),
        piano_strike: Some(0.2),
        piano_inharm: Some(1.5),
        piano_detune: Some(3.0),
        piano_decay: Some(0.8),
        kit: Some(crate::dsl::KitStyle::Eight08),
        bass_cutoff: Some(300.0),
        bass_env: Some(600.0),
        bass_env_vel: Some(900.0),
        bass_decay: Some(0.2),
        bass_click: Some(50.0),
        bass_body: Some(0.6),
        bass_sub: Some(0.5),
        bass_sub_ratio: Some(0.5),
        bass_drive: Some(0.3),
        bass_body_decay: Some(1.5),
    };
    let mut song = Song::new("v", 100.0);
    song.add_track("t", SeqWave::Fm, amp());
    song.tracks[0].voice = voice;
    song.tracks[0].notes.push(note(0, 2, "C4"));
    let doc = song.to_doc().unwrap();
    let Node::Tracks { tracks, .. } = &doc.root else {
        panic!("a song compiles to a mixer");
    };
    let seq = serde_json::to_value(&tracks[0].node).unwrap();
    let params = serde_json::to_value(voice).unwrap();
    for (key, value) in params.as_object().unwrap() {
        assert_eq!(
            &seq[key], value,
            "voice param {key} must land on the seq node"
        );
    }
}

#[test]
fn compile_collects_every_unknown_reference_in_one_pass() {
    let mut song = Song::new("s", 120.0);
    song.add_track("t", SeqWave::Sine, amp());
    song.arrange("nope", "ghost", 0);
    song.arrange("alsono", "ghost2", 1);
    let err = song.compile(&CompileOptions::default()).unwrap_err();
    let codes: Vec<_> = err.0.iter().map(|d| (d.code, d.path.as_str())).collect();
    assert_eq!(
        codes,
        vec![
            ("T1001", "arrangement[0].track"),
            ("T1002", "arrangement[0].pattern"),
            ("T1001", "arrangement[1].track"),
            ("T1002", "arrangement[1].pattern"),
        ],
        "every bad reference reported, with its exact path"
    );
}

#[test]
fn compile_an_empty_song_is_t1000() {
    let song = Song::new("s", 120.0);
    let err = song.compile(&CompileOptions::default()).unwrap_err();
    assert_eq!(err.0.len(), 1);
    assert_eq!(err.0[0].code, "T1000");
}

#[test]
fn an_overflowing_deserialized_grid_is_a_compile_error() {
    let mut song = demo_song();
    song.beats_per_bar = u32::MAX;
    song.steps_per_beat = u32::MAX;
    let err = song.compile(&CompileOptions::default()).unwrap_err();
    assert!(err.to_string().contains("exceeds the u32 song grid"));
}

#[test]
fn compile_is_deterministic() {
    let a = demo_song().compile(&CompileOptions::default()).unwrap();
    let b = demo_song().compile(&CompileOptions::default()).unwrap();
    assert_eq!(a.hash, b.hash);
    assert_eq!(a.render_mono(), b.render_mono());
}

#[test]
fn the_seed_stamps_the_doc_and_moves_the_hash() {
    let plain = demo_song().compile(&CompileOptions::default()).unwrap();
    assert_eq!(plain.doc.seed, 0);
    let seeded = demo_song()
        .with_seed(7)
        .compile(&CompileOptions::default())
        .unwrap();
    assert_eq!(seeded.doc.seed, 7);
    assert_ne!(plain.hash, seeded.hash, "the seed is part of the artifact");
    // And stays deterministic per seed.
    let again = demo_song()
        .with_seed(7)
        .compile(&CompileOptions::default())
        .unwrap();
    assert_eq!(seeded.hash, again.hash);
}

#[test]
fn mute_and_solo_reach_the_mixer() {
    let mut song = demo_song();
    song.tracks[1].solo = true;
    let program = song.compile(&CompileOptions::default()).unwrap();
    let Node::Tracks { tracks, .. } = &program.doc.root else {
        panic!("tracks root");
    };
    assert!(tracks[0].mute, "the non-solo track is muted");
    assert!(!tracks[1].mute, "the solo track sounds");
    // A muted solo track stays muted.
    let mut song = demo_song();
    song.tracks[1].solo = true;
    song.tracks[1].mute = true;
    let program = song.compile(&CompileOptions::default()).unwrap();
    let Node::Tracks { tracks, .. } = &program.doc.root else {
        panic!("tracks root");
    };
    assert!(tracks[1].mute);
}

#[test]
fn compile_option_sample_rate_stamps_the_program() {
    let program = demo_song()
        .compile(&CompileOptions {
            sample_rate: Some(48_000),
            ..CompileOptions::default()
        })
        .unwrap();
    assert_eq!(program.doc.sample_rate, 48_000);
    assert_eq!(program.doc.sample_rate, 48_000);
}

#[test]
fn a_streamable_tracks_root_compiles_without_warnings() {
    // A plain compiled song is a mixer whose parts all stream
    // (built-in seq waves, no master chain): no TracksRoot warning, and
    // is_streamable follows.
    let program = demo_song().compile(&CompileOptions::default()).unwrap();
    assert!(
        program.is_streamable(),
        "a plain compiled song streams natively now: {:?}",
        program.warnings()
    );
    assert!(program.warnings().is_empty());
}

/// The demo song plus a SoundFont sampler track — the one part-level
/// streaming blocker a song can carry.
fn song_with_sampler_track() -> Song {
    let mut song = demo_song();
    song.add_track("sampled", SeqWave::Sampler, amp());
    song.tracks.last_mut().unwrap().sf2 = "piano.sf2".into();
    song.arrange("sampled", "stab", 0);
    song
}

#[test]
fn a_tracks_root_with_an_unstreamable_part_still_warns() {
    // A sampler track can't stream — the program keeps the warning (and
    // the Player fallback), naming the failing part.
    let song = song_with_sampler_track();
    let program = song.compile(&CompileOptions::default()).unwrap();
    assert!(!program.is_streamable());
    assert!(
        program
            .warnings()
            .iter()
            .any(|d| d.code == "T1506" && d.message.contains("track 'sampled'")),
        "the track blocker is a warning with its context: {:?}",
        program.warnings()
    );
    assert!(
        program
            .warnings()
            .iter()
            .all(|d| d.severity == crate::diag::Severity::Warning),
        "warnings never fail a compile"
    );
}

#[test]
fn runtime_target_rejects_streaming_blockers() {
    let song = song_with_sampler_track();
    let err = song
        .compile(&CompileOptions {
            target: CompileTarget::Runtime,
            ..CompileOptions::default()
        })
        .unwrap_err();
    assert!(err.has_errors());
    assert!(
        err.0
            .iter()
            .any(|d| d.code == "T1506" && d.severity == crate::diag::Severity::Error)
    );
}

#[test]
fn an_invalid_resolved_doc_is_t2000() {
    // A sampler track without a SoundFont path resolves but fails
    // document validation at compile.
    let mut song = Song::new("s", 120.0);
    song.add_track("keys", SeqWave::Sampler, amp());
    song.tracks[0].notes.push(note(0, 4, "C4"));
    let err = song.compile(&CompileOptions::default()).unwrap_err();
    assert_eq!(err.0.len(), 1);
    assert_eq!(err.0[0].code, "T2000");
    assert_eq!(err.0[0].path, "doc");
}

#[test]
fn meta_preserves_the_musical_facts() {
    let program = demo_song().compile(&CompileOptions::default()).unwrap();
    assert_eq!(program.doc.name, "demo");
    assert_eq!(program.meta.tempo_bpm, 120.0);
    assert_eq!(program.meta.length_bars, 1);
    assert_eq!(program.meta.tracks.len(), 2);
    assert_eq!(program.meta.tracks[0].name, "bass");
    assert_eq!(program.meta.tracks[0].notes, 2);
    assert_eq!(
        program.estimates.frames,
        (program.doc.duration * program.doc.sample_rate as f32).round() as u64
    );
}

#[test]
fn estimates_count_events_and_peak_voices() {
    let mut song = Song::new("s", 120.0);
    song.add_track("chords", SeqWave::Organ, amp());
    // Three overlapping notes (a chord) plus a later single.
    song.tracks[0].notes.push(note(0, 8, "C4"));
    song.tracks[0].notes.push(note(0, 8, "E4"));
    song.tracks[0].notes.push(note(0, 8, "G4"));
    song.tracks[0].notes.push(note(8, 4, "A4"));
    let program = song.compile(&CompileOptions::default()).unwrap();
    assert_eq!(program.estimates.events, 4);
    assert_eq!(program.estimates.peak_voices, 3, "the chord is 3 voices");
}

#[test]
fn program_renders_stereo_matching_the_doc() {
    let program = demo_song().compile(&CompileOptions::default()).unwrap();
    let (l, r) = program.render_stereo();
    let product = crate::render::render_product(&program.doc);
    let (el, er) = product.stereo.unwrap();
    assert_eq!(l, el);
    assert_eq!(r, er);
}

#[test]
fn tempo_map_walk_is_segment_exact() {
    // 120 BPM for 4 beats, then 240: beat 8 lands at 2.0 + 1.0 = 3.0 s.
    let map = vec![
        crate::dsl::TempoPoint {
            at: Beat::zero(),
            bpm: 120.0,
        },
        crate::dsl::TempoPoint {
            at: Beat::from_int(4),
            bpm: 240.0,
        },
    ];
    assert_eq!(crate::dsl::tempo_map_seconds_at(&map, 0.0), 0.0);
    assert_eq!(crate::dsl::tempo_map_seconds_at(&map, 4.0), 2.0);
    assert_eq!(crate::dsl::tempo_map_seconds_at(&map, 8.0), 3.0);
    assert_eq!(crate::dsl::tempo_map_bpm_at(&map, 3.999), 120.0);
    assert_eq!(crate::dsl::tempo_map_bpm_at(&map, 4.0), 240.0);
}

fn tempo_mapped_song() -> Song {
    let mut song = demo_song();
    song.tempo_map = vec![
        crate::dsl::TempoPoint {
            at: Beat::zero(),
            bpm: 120.0,
        },
        crate::dsl::TempoPoint {
            at: Beat::from_int(4),
            bpm: 240.0,
        },
    ];
    song
}

#[test]
fn tempo_map_reaches_the_seq_and_the_meta() {
    let program = tempo_mapped_song()
        .compile(&CompileOptions {
            sample_rate: Some(48_000),
            ..CompileOptions::default()
        })
        .unwrap();
    let Node::Tracks { tracks, .. } = &program.doc.root else {
        panic!("tracks root");
    };
    let Node::Seq { tempo_map, .. } = &tracks[0].node else {
        panic!("seq track");
    };
    assert_eq!(tempo_map.len(), 2, "the seq carries the map");
    assert_eq!(program.meta.tempo_map.len(), 2, "the meta preserves it");
    // The last note ends at beat 3 (step 12 + len 4 at 4 spb): 1.5 s at
    // 120 BPM, + 2 s tail.
    assert!(
        (program.doc.duration - 3.5).abs() < 1e-4,
        "{}",
        program.doc.duration
    );
}

#[test]
fn tempo_map_places_notes_on_exact_frames() {
    // One note at beat 0 and one at beat 8 (step 32): with 120 → 240 at
    // beat 4, the second starts at exactly 3.0 s = frame 144 000 at 48 kHz.
    let json = r#"{ "name": "mapped", "duration": 4.0, "version": 2, "engine": 5,
        "sample_rate": 48000,
        "root": { "type": "seq", "bpm": 120, "wave": "sawtooth",
            "tempo_map": [ { "at": { "num": 0, "den": 1 }, "bpm": 120 },
                           { "at": { "num": 4, "den": 1 }, "bpm": 240 } ],
            "env": { "a": 0.0, "d": 0.0, "s": 1.0, "r": 0.01 },
            "notes": [ { "step": 0, "len": 4, "pitch": "A4" },
                       { "step": 32, "len": 4, "pitch": "A4" } ] } }"#;
    let doc: SoundDoc = serde_json::from_str(json).unwrap();
    doc.validate().unwrap();
    let out = crate::render::render(&doc);
    // The saw starts at −1, so the onset frame is the first nonzero sample.
    let onsets: Vec<usize> = {
        let mut marks = Vec::new();
        let mut silent = true;
        for (i, &s) in out.iter().enumerate() {
            if silent && s != 0.0 {
                marks.push(i);
                silent = false;
            } else if !silent && s == 0.0 {
                silent = true;
            }
        }
        marks
    };
    assert_eq!(onsets.len(), 2, "two notes: {onsets:?}");
    assert_eq!(
        onsets[1] - onsets[0],
        144_000,
        "the note past the tempo change lands exactly 3.0 s later: {onsets:?}"
    );
}

#[test]
fn a_tempo_mapped_seq_streams_byte_identically() {
    let json = r#"{ "name": "mapped", "duration": 1.0, "version": 2, "engine": 5,
        "root": { "type": "seq", "bpm": 120, "wave": "square",
            "tempo_map": [ { "at": { "num": 0, "den": 1 }, "bpm": 120 },
                           { "at": { "num": 2, "den": 1 }, "bpm": 90 } ],
            "env": { "a": 0.005, "d": 0.05, "s": 0.6, "r": 0.05 },
            "notes": [ { "step": 0, "len": 2, "pitch": "C4" },
                       { "step": 6, "len": 2, "pitch": "E4" },
                       { "step": 12, "len": 2, "pitch": "G4" } ] } }"#;
    let doc: SoundDoc = serde_json::from_str(json).unwrap();
    doc.validate().unwrap();
    crate::streaming::tests::assert_byte_identical(&doc);
}

#[test]
fn meter_map_and_pickup_place_bars_exactly() {
    // 6/8: bar 1 starts at beat 3 (step 12 at 4 spb).
    let mut song = Song::new("waltzish", 120.0);
    song.meter_map = vec![MeterPoint {
        bar: 0,
        numerator: 6,
        denominator: 8,
    }];
    song.add_track("t", SeqWave::Sine, amp());
    song.add_pattern("p", 1, vec![note(0, 1, "C4")]);
    song.arrange("t", "p", 1);
    assert_eq!(song.beat_at_bar(1), Beat::from_int(3));
    assert_eq!(song.beat_at_bar(2), Beat::from_int(6));
    let program = song.compile(&CompileOptions::default()).unwrap();
    let Node::Tracks { tracks, .. } = &program.doc.root else {
        panic!("tracks");
    };
    let Node::Seq { notes, .. } = &tracks[0].node else {
        panic!("seq");
    };
    assert_eq!(notes[0].step, 12, "bar 1 of 6/8 is step 12");
    // A one-beat pickup shifts bar 1 to step 4.
    song.pickup = Some(Beat::from_int(1));
    let program = song.compile(&CompileOptions::default()).unwrap();
    let Node::Tracks { tracks, .. } = &program.doc.root else {
        panic!("tracks");
    };
    let Node::Seq { notes, .. } = &tracks[0].node else {
        panic!("seq");
    };
    assert_eq!(notes[0].step, 4, "bar 1 follows the one-beat pickup");
}

#[test]
fn off_grid_placements_are_t1005() {
    let mut song = Song::new("s", 120.0);
    song.pickup = Some(Beat::new(1, 3)); // a third of a beat at 4 spb
    song.add_track("t", SeqWave::Sine, amp());
    song.add_pattern("p", 1, vec![note(0, 1, "C4")]);
    song.arrange("t", "p", 1);
    let err = song.compile(&CompileOptions::default()).unwrap_err();
    assert!(
        err.0
            .iter()
            .any(|d| d.code == "T1005" && d.path == "arrangement[0].bar"),
        "{:?}",
        err.0
    );
}

#[test]
fn map_and_section_violations_have_their_codes() {
    let mut song = demo_song();
    song.tempo_map = vec![crate::dsl::TempoPoint {
        at: Beat::from_int(2),
        bpm: 140.0,
    }];
    let err = song.compile(&CompileOptions::default()).unwrap_err();
    assert!(err.0.iter().any(|d| d.code == "T1003"), "{:?}", err.0);

    let mut song = demo_song();
    song.meter_map = vec![MeterPoint {
        bar: 0,
        numerator: 3,
        denominator: 5,
    }];
    let err = song.compile(&CompileOptions::default()).unwrap_err();
    assert!(err.0.iter().any(|d| d.code == "T1004"), "{:?}", err.0);

    let mut song = demo_song();
    song.sections.push(crate::song::Section {
        name: String::new(),
        bar: 0,
        bars: 4,
    });
    let err = song.compile(&CompileOptions::default()).unwrap_err();
    assert!(err.0.iter().any(|d| d.code == "T1006"), "{:?}", err.0);
}

#[test]
fn sections_and_markers_reach_the_meta_sorted() {
    let mut song = demo_song();
    song.sections.push(crate::song::Section {
        name: "chorus".into(),
        bar: 4,
        bars: 4,
    });
    song.sections.push(crate::song::Section {
        name: "verse".into(),
        bar: 0,
        bars: 4,
    });
    song.markers.push(crate::song::Marker {
        name: "drop".into(),
        at: Beat::from_int(16),
    });
    let program = song.compile(&CompileOptions::default()).unwrap();
    assert_eq!(program.meta.sections[0].name, "verse");
    assert_eq!(program.meta.sections[1].name, "chorus");
    assert_eq!(program.meta.markers[0].name, "drop");
    // And they survive the bundle round-trip.
    let loaded = crate::program::Program::from_json(&program.to_json()).unwrap();
    assert_eq!(loaded.meta.sections.len(), 2);
}

#[test]
fn length_bars_respects_the_meter_map() {
    // 6/8 (3 beats a bar): a note ending at beat 6 closes bar 2.
    let mut song = Song::new("s", 120.0);
    song.meter_map = vec![MeterPoint {
        bar: 0,
        numerator: 6,
        denominator: 8,
    }];
    song.add_track("t", SeqWave::Sine, amp());
    song.tracks[0].notes.push(note(0, 24, "C4")); // 24 steps = 6 beats
    assert_eq!(song.length_bars(), 2);
    // In 4/4 the same note reaches only bar 2's start too (6 beats = 1.5 bars → 2).
    song.meter_map.clear();
    assert_eq!(song.length_bars(), 2);
}

#[test]
fn automation_compiles_beats_to_seconds() {
    let mut song = Song::new("s", 120.0);
    song.add_track("t", SeqWave::Sine, amp());
    song.tracks[0].notes.push(note(0, 4, "C4"));
    song.tracks[0].automation.push(crate::song::SongLane {
        target: crate::dsl::AutoTarget::Gain,
        curve: crate::dsl::AutoCurve::Step,
        points: vec![
            crate::song::SongPoint { at: 0.0, v: 0.2 },
            crate::song::SongPoint { at: 2.0, v: 0.8 },
        ],
    });
    let program = song.compile(&CompileOptions::default()).unwrap();
    let Node::Tracks { tracks, .. } = &program.doc.root else {
        panic!("tracks root");
    };
    assert_eq!(tracks[0].automation.len(), 1);
    assert_eq!(tracks[0].automation[0].curve, crate::dsl::AutoCurve::Step);
    assert_eq!(
        tracks[0].automation[0].points[1].t, 1.0,
        "beat 2 at 120 BPM is 1.0 s"
    );

    // Through a tempo map: 120 → 60 at beat 2, so beat 4 is 1 + 2 = 3 s.
    song.tempo_map = vec![
        crate::dsl::TempoPoint {
            at: Beat::zero(),
            bpm: 120.0,
        },
        crate::dsl::TempoPoint {
            at: Beat::from_int(2),
            bpm: 60.0,
        },
    ];
    song.tracks[0].automation[0].points[1].at = 4.0;
    let program = song.compile(&CompileOptions::default()).unwrap();
    let Node::Tracks { tracks, .. } = &program.doc.root else {
        panic!("tracks root");
    };
    assert_eq!(
        tracks[0].automation[0].points[1].t, 3.0,
        "the lane crosses the tempo map segment-wise"
    );
}

#[test]
fn buses_and_sends_pass_through_to_the_document() {
    let mut song = demo_song();
    song.buses.push(crate::dsl::Bus {
        id: "verb".into(),
        gain: 0.8,
        effects: vec![Node::Reverb {
            room: 0.6,
            mix: 0.4,
        }],
    });
    song.tracks[1].bus = Some("verb".into());
    song.tracks[0].sends.push(crate::dsl::Send {
        bus: "verb".into(),
        amount: 0.3,
    });
    let program = song.compile(&CompileOptions::default()).unwrap();
    let Node::Tracks { tracks, buses, .. } = &program.doc.root else {
        panic!("tracks root");
    };
    assert_eq!(buses.len(), 1);
    assert_eq!(buses[0].id, "verb");
    assert_eq!(tracks[1].bus.as_deref(), Some("verb"));
    assert_eq!(tracks[0].sends.len(), 1);
    assert_eq!(tracks[0].sends[0].bus, "verb");
    assert!(program.doc.validate().is_ok(), "the wired mix validates");
    // And the mix renders (the send leaves a reverb tail).
    assert!(!program.render_mono().is_empty());
}

#[test]
fn engine_pin_survives_compilation_and_program_loading() {
    let mut song = demo_song();
    let options = CompileOptions::default();
    let regular = song.compile(&options).unwrap();
    song.engine = crate::dsl::HIGH_QUALITY_ENGINE;
    let quality = song.compile(&options).unwrap();
    assert_ne!(regular.hash, quality.hash);
    let loaded = Program::from_json(&quality.to_json()).unwrap();
    assert_eq!(loaded.doc.engine, crate::dsl::HIGH_QUALITY_ENGINE);
    assert_eq!(loaded.hash, quality.hash);
}
