//! Oscillator kernels shared by the evaluator and the seq synthesis: the
//! basic waveforms and the PolyBLEP residual.

use crate::dsl::Shape;
use crate::dsp;
use std::f32::consts::TAU;

/// PolyBLEP residual for band-limited oscillators: corrects the discontinuity
/// at a phase edge to suppress aliasing. `t` is the phase (0..1), `dt` the
/// per-sample phase increment.
fn poly_blep(mut t: f32, dt: f32) -> f32 {
    if dt <= 0.0 {
        return 0.0;
    }
    if t < dt {
        t /= dt;
        t + t - t * t - 1.0
    } else if t > 1.0 - dt {
        t = (t - 1.0) / dt;
        t * t + t + t + 1.0
    } else {
        0.0
    }
}

/// Unit-amplitude oscillator value in [-1, 1] for a phase in [0, 1).
pub(crate) fn osc(shape: Shape, phase: f32) -> f32 {
    match shape {
        Shape::Sine => dsp::sin(TAU * phase),
        Shape::Square => {
            if phase < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        Shape::Triangle => {
            if phase < 0.5 {
                4.0 * phase - 1.0
            } else {
                3.0 - 4.0 * phase
            }
        }
        Shape::Saw => 2.0 * phase - 1.0,
    }
}

/// Keep the inexpensive edge correction in the bass. Fade to a finite
/// Fourier series over one pitch range, so a glide never switches abruptly.
/// The lower edge bounds this path to at most 24 partials.
fn harmonic_mix(dt: f32) -> f32 {
    smoothstep((dt - 1.0 / 48.0) * 96.0)
}

fn smoothstep(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Rising saw. Generate sin(k θ) by recurrence from a single sin/cos pair.
/// Taper the top tenth of the band as each partial approaches Nyquist.
fn harmonic_saw(phase: f32, dt: f32) -> f32 {
    let theta = TAU * phase;
    let twice_cos = 2.0 * dsp::cos(theta);
    let mut previous = 0.0;
    let mut current = dsp::sin(theta);
    let mut sum = 0.0;
    for k in 1..=24 {
        let k = k as f32;
        let hz = k * dt;
        if hz >= 0.5 {
            break;
        }
        sum += current * smoothstep((0.5 - hz) * 20.0) / k;
        (previous, current) = (current, twice_cos * current - previous);
    }
    -std::f32::consts::FRAC_2_PI * sum
}

pub(crate) fn saw(phase: f32, dt: f32, engine: u32) -> f32 {
    let blep = (2.0 * phase - 1.0) - poly_blep(phase, dt);
    if engine != crate::dsl::HIGH_QUALITY_ENGINE || dt <= 1.0 / 48.0 {
        return blep;
    }
    let mix = harmonic_mix(dt);
    (1.0 - mix) * blep + mix * harmonic_saw(phase, dt)
}

pub(crate) fn pulse(phase: f32, dt: f32, duty: f32, engine: u32) -> f32 {
    square(phase, dt, duty, (phase - duty + 1.0).fract(), engine)
}

/// Preserve the original order of phase arithmetic for unison and triangle.
pub(crate) fn fixed_square(phase: f32, dt: f32, engine: u32) -> f32 {
    square(phase, dt, 0.5, (phase + 0.5).fract(), engine)
}

fn square(phase: f32, dt: f32, duty: f32, edge: f32, engine: u32) -> f32 {
    let mut blep = if phase < duty { 1.0 } else { -1.0 };
    blep += poly_blep(phase, dt);
    blep -= poly_blep(edge, dt);
    if engine != crate::dsl::HIGH_QUALITY_ENGINE || dt <= 1.0 / 48.0 {
        return blep;
    }
    // Two shifted saws give a pulse. Restore its duty-dependent DC component.
    let harmonic = (2.0 * duty - 1.0) + harmonic_saw(phase - duty, dt) - harmonic_saw(phase, dt);
    let mix = harmonic_mix(dt);
    (1.0 - mix) * blep + mix * harmonic
}
