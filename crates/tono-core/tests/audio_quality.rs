//! Measure oscillator quality independently of the PCM hashes.
//! Run with `cargo test -p tono-core --test audio_quality -- --nocapture`.

use rustfft::{FftPlanner, num_complex::Complex64};
use tono_core::dsl::{DriveShape, HIGH_QUALITY_ENGINE, Node, SoundDoc};
use tono_core::render::render;

const N: usize = 4096;

/// Total off-harmonic energy relative to the fundamental. Coherent bins
/// give exact phase increments without any window leakage.
fn residual(samples: &[f32], bin: usize, stride: usize) -> f64 {
    assert_eq!(samples.len(), N);
    let fft = FftPlanner::<f64>::new().plan_fft_forward(N);
    let mut spectrum: Vec<_> = samples
        .iter()
        .map(|&x| Complex64::new(f64::from(x), 0.0))
        .collect();
    fft.process(&mut spectrum);
    let fundamental = spectrum[bin].norm_sqr() * 2.0;
    let amplitude = 2.0 * spectrum[bin].norm() / N as f64;
    assert!(amplitude > 0.45, "lost fundamental at bin {bin}");
    // Remove only the intended harmonics and their mirrors.
    // DC, Nyquist and all other bins count against the budget.
    for k in (bin..N / 2).step_by(stride) {
        spectrum[k] = Complex64::default();
        spectrum[N - k] = Complex64::default();
    }
    let unwanted: f64 = spectrum.iter().map(|x| x.norm_sqr()).sum();
    10.0 * (unwanted / fundamental).log10()
}

#[test]
fn oscillators_keep_off_harmonic_energy_below_each_revisions_limits() {
    for sr in [44_100, 48_000, 96_000] {
        // Maximum total unwanted power relative to the fundamental in dBc,
        // rounded up with headroom from the engine 5 measurements. The
        // highest tone puts the saw's second harmonic just beyond Nyquist.
        for (bin, saw_limit, square_limit) in [
            (37, -32.0, -35.0),
            (263, -22.0, -27.0),
            (641, -22.0, -34.0),
            (1057, -11.0, -28.0),
        ] {
            let hz = bin as f32 * sr as f32 / N as f32;
            let sine = Node::Sine { freq: hz.into() };
            let saw = Node::Sawtooth { freq: hz.into() };
            let square = Node::Square {
                freq: hz.into(),
                duty: 0.5.into(),
            };
            for (name, node, stride, limit) in [
                ("sine", sine, N, -120.0),
                ("saw", saw, bin, saw_limit),
                ("square", square, 2 * bin, square_limit),
            ] {
                let mut doc = SoundDoc::new(name, node);
                doc.sample_rate = sr;
                doc.duration = 0.125;
                doc.validate().unwrap();
                let dbc = residual(&render(&doc)[..N], bin, stride);
                eprintln!("{sr} Hz, {name} at {hz:.2} Hz, residual {dbc:.2} dBc");
                assert!(
                    dbc <= limit,
                    "{name} at {hz} Hz, {dbc:.2} dBc exceeds {limit} dBc"
                );

                if bin >= 263 && name != "sine" {
                    doc.engine = HIGH_QUALITY_ENGINE;
                    let high = residual(&render(&doc)[..N], bin, stride);
                    eprintln!("engine 6, {name} bin {bin}, residual {high:.2} dBc");
                    assert!(high < -95.0, "{name} at {hz} Hz, {high:.2} dBc");
                }
            }
        }
    }
}

#[test]
fn oversampling_reduces_drive_aliases() {
    for bin in [137, 263, 401, 641, 911] {
        for shape in [DriveShape::Hard, DriveShape::Tanh, DriveShape::Fold] {
            let hz = bin as f32 * 48_000.0 / N as f32;
            let mut doc = SoundDoc::new(
                "drive",
                Node::Chain {
                    stages: vec![
                        Node::Sine { freq: hz.into() },
                        Node::Drive {
                            amount: if matches!(shape, DriveShape::Fold) {
                                1.5
                            } else {
                                5.0
                            }
                            .into(),
                            shape,
                            aa: None,
                        },
                    ],
                },
            );
            doc.sample_rate = 48000;
            doc.duration = 0.6;
            doc.validate().unwrap();
            // Run the DC blocker to steady state before measuring.
            let measure = |doc: &SoundDoc| residual(&render(doc)[5 * N..6 * N], bin, 2 * bin);
            let base = measure(&doc);
            doc.engine = HIGH_QUALITY_ENGINE;
            let high = measure(&doc);
            eprintln!("{shape:?}, bin {bin}, {base:.2} -> {high:.2} dBc");
            assert!(
                high < base - 3.0,
                "{shape:?}, bin {bin}, {base:.2} vs {high:.2} dBc"
            );
        }
    }
}
