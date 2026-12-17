//! Stateful distortion. Keep the revision-5 difference quotient and DC
//! blocker identical. Revision 6 evaluates the curve at twice the sample rate
//! and low-passes before decimation. The explicit pointwise mode bypasses both.

use crate::dsl::{DriveShape, HIGH_QUALITY_ENGINE};
use crate::render::{drive_antideriv, drive_curve};

#[derive(Clone)]
pub(super) struct Drive {
    shape: DriveShape,
    mode: Mode,
    previous: f32,
    integral: f32,
    dc_in: f32,
    dc_out: f32,
}

#[derive(Clone)]
enum Mode {
    Pointwise,
    Antialiased,
    Oversampled { input: [f32; 8], output: [f32; 15] },
}

impl Drive {
    pub(super) fn new(shape: DriveShape, aa: bool, engine: u32) -> Self {
        let mode = match (aa, engine) {
            (false, _) => Mode::Pointwise,
            (true, HIGH_QUALITY_ENGINE) => Mode::Oversampled {
                input: [0.; 8],
                output: [0.; 15],
            },
            _ => Mode::Antialiased,
        };
        Self {
            shape,
            mode,
            previous: 0.0,
            integral: drive_antideriv(0.0, shape),
            dc_in: 0.0,
            dc_out: 0.0,
        }
    }

    pub(super) fn process(&mut self, x: f32) -> f32 {
        let (x, integral, y) = match &mut self.mode {
            Mode::Pointwise => return drive_curve(x, self.shape),
            Mode::Antialiased => {
                let integral = drive_antideriv(x, self.shape);
                let y = average(self.shape, self.previous, x, self.integral, integral, 1e-5);
                (x, integral, y)
            }
            Mode::Oversampled { input, output } => {
                // Input is centred three frames back. The interpolated point
                // falls halfway between the previous and current centres.
                input.copy_within(1.., 0);
                input[7] = x;
                let mid = 2.0 * interpolate(input);
                let x = input[4];
                let half = drive_antideriv(mid, self.shape);
                let integral = drive_antideriv(x, self.shape);
                // With smaller input intervals, subtracting near-equal
                // integrals can lose precision. Fall back to the midpoint.
                let a = average(self.shape, self.previous, mid, self.integral, half, 0.001);
                let b = average(self.shape, mid, x, half, integral, 0.001);
                (x, integral, decimate(output, a, b))
            }
        };
        self.previous = x;
        self.integral = integral;
        let out = y - self.dc_in + 0.9995 * self.dc_out;
        self.dc_in = y;
        self.dc_out = out;
        out
    }
}

/// The mean waveshaper output over a linear input segment (first-order ADAA).
fn average(shape: DriveShape, a: f32, b: f32, fa: f32, fb: f32, epsilon: f32) -> f32 {
    let delta = b - a;
    if delta.abs() > epsilon {
        (fb - fa) / delta
    } else {
        drive_curve(0.5 * (b + a), shape)
    }
}

/// Polyphase half-band FIR. The centre tap is 1/2 and the other even
/// offsets are zero. Odd taps are sinc(n/2) times a Blackman window of
/// radius 8, scaled to sum to 1/2. Use the same taps in both directions.
fn interpolate(h: &[f32; 8]) -> f32 {
    0.298_541_13 * (h[3] + h[4]) - 0.058_824_774 * (h[2] + h[5]) + 0.010_948_41 * (h[1] + h[6])
        - 0.000_664_777_1 * (h[0] + h[7])
}

fn decimate(h: &mut [f32; 15], first: f32, second: f32) -> f32 {
    h.copy_within(2.., 0);
    h[13] = first;
    h[14] = second;
    0.5 * h[7] + interpolate(&std::array::from_fn(|i| h[2 * i]))
}
