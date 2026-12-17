//! Per-note DSP. Each constructor captures its oscillator, filter and random
//! state once. Dispatch happens once per overlapping note per block.
use super::kit::{cowbell_sample, kit_drum};
use super::{Adsr, Envelope, SeqVoice, SeqWave, Val, attack_frames};
use crate::dsl::Shape;
use crate::dsp::{self, Rng};
use crate::render::{osc, poly_blep};
use std::f32::consts::TAU;

pub(super) trait Instrument: Send + Sync {
    fn copy_voice(&self) -> Box<dyn Instrument>;
    fn mix(&mut self, pitch: &mut Val, env: &Envelope, start: usize, out: &mut [f32]);
}

impl Clone for Box<dyn Instrument> {
    fn clone(&self) -> Self {
        self.copy_voice()
    }
}

impl<F> Instrument for F
where
    F: FnMut(usize, f32) -> f32 + Clone + Send + Sync + 'static,
{
    fn copy_voice(&self) -> Box<dyn Instrument> {
        Box::new(self.clone())
    }
    fn mix(&mut self, pitch: &mut Val, env: &Envelope, start: usize, out: &mut [f32]) {
        let Adsr { a, d, s, r, punch } = env.adsr;
        for (i, dest) in (start..).zip(out) {
            let sample = self(i, pitch.eval(i));
            let amp = dsp::adsr_env(i as f32 / env.srf, a, d, s, r, punch, env.release);
            *dest += sample * amp * env.gain;
        }
    }
}

pub(super) fn instrument(
    f: impl FnMut(usize, f32) -> f32 + Clone + Send + Sync + 'static,
) -> Box<dyn Instrument> {
    Box::new(f)
}

/// Random draws are assigned in score order before playback. Each instrument
/// advances its private stream independently of overlaps and callback sizes.
pub(super) fn instrument_for(
    voice: &SeqVoice,
    gain: f32,
    pitch: &Val,
    len: usize,
    frames: usize,
    sr: u32,
    rng: &mut Rng,
) -> Box<dyn Instrument> {
    let srf = sr as f32;
    let first = || pitch.clone().eval(0);
    match voice.wave {
        SeqWave::Square => {
            let mut phase = 0.0f32;
            let mut duty_mod = Val::build(voice.duty, sr, len);
            instrument(move |i, fi| {
                let dt = fi.max(0.0) / srf;
                let duty = duty_mod.eval(i).clamp(0.01, 0.99);
                let mut v = if phase < duty { 1.0 } else { -1.0 };
                v += poly_blep(phase, dt);
                v -= poly_blep((phase - duty + 1.0).fract(), dt);
                let sample = v;
                phase += dt;
                phase -= phase.floor();
                sample
            })
        }
        SeqWave::Triangle => {
            let (mut phase, mut tri) = (0.0f32, 0.0f32);
            instrument(move |_, fi| {
                let dt = fi.max(0.0) / srf;
                let mut sq = if phase < 0.5 { 1.0 } else { -1.0 };
                sq += poly_blep(phase, dt);
                sq -= poly_blep((phase + 0.5).fract(), dt);
                tri = tri * 0.9995 + 4.0 * dt * sq;
                let sample = tri;
                phase += dt;
                phase -= phase.floor();
                sample
            })
        }
        SeqWave::Sawtooth => {
            let mut phase = 0.0f32;
            instrument(move |_, fi| {
                let dt = fi.max(0.0) / srf;
                let sample = (2.0 * phase - 1.0) - poly_blep(phase, dt);
                phase += dt;
                phase -= phase.floor();
                sample
            })
        }
        SeqWave::Sine => {
            let mut phase = 0.0f32;
            instrument(move |_, fi| {
                let sample = osc(Shape::Sine, phase);
                phase += fi.max(0.0) / srf;
                phase -= phase.floor();
                sample
            })
        }
        SeqWave::Noise => {
            let mut noise = rng.take_draws(frames);
            instrument(move |_, _| noise.bi())
        }
        SeqWave::Fm => {
            let fm = *voice.fm;
            let (mut cph, mut mph) = (0.0f32, 0.0f32);
            instrument(move |i, fi| {
                let dt = fi.max(0.0) / srf;
                // Hammer strike: the modulation index (brightness) decays
                // from the attack; louder notes strike brighter.
                let t = i as f32 / srf;
                let idx = fm.fm_index * (0.4 + 0.6 * gain) * dsp::exp(-t / fm.fm_strike.max(1e-3));
                let m = idx * dsp::sin(TAU * mph);
                let sample = dsp::sin(TAU * cph + m);
                cph += dt;
                cph -= cph.floor();
                mph += dt * fm.fm_ratio;
                mph -= mph.floor();
                sample
            })
        }
        SeqWave::Pluck => pluck_note(voice, first(), sr, rng),
        SeqWave::Piano => piano_note(voice, gain, first(), sr, frames, rng),
        SeqWave::Epiano => epiano_note(gain, first(), sr),
        SeqWave::Organ => organ_note(sr),
        SeqWave::Strings => strings_note(sr),
        SeqWave::Brass => brass_note(gain, sr),
        SeqWave::Flute => flute_note(gain, sr, rng.take_draws(frames)),
        SeqWave::Mallet => mallet_note(gain, sr),
        SeqWave::Bell => bell_note(sr),
        SeqWave::Bass => bass_note(voice, gain, sr),
        SeqWave::Kit => kit_drum(first(), sr, frames, rng, voice.kit),
        // Handled wholesale in sampler_seq (shared synthesizer, polyphony).
        SeqWave::Sampler => unreachable!("sampler renders via sampler_seq"),
        SeqWave::Cowbell => instrument(move |i, fi| {
            let t = i as f32 / srf;
            cowbell_sample(fi.max(20.0), t)
        }),
    }
}

/// Karplus-Strong pluck: a noise burst in a delay line tuned to the note's
/// onset pitch. Three RNG-free stages wrap the loop — a tunable
/// damping/brightness filter (`pluck_tone`), a fixed guitar-body mode
/// bank (`pluck_body`), and a pick-attack click (`pluck_pick`) — each
/// an identity op at its default, so the plain pluck is byte-identical
/// and the `period` noise draws are unchanged.
fn pluck_note(voice: &SeqVoice, first: f32, sr: u32, rng: &mut Rng) -> Box<dyn Instrument> {
    let pluck = *voice.pluck;
    let srf = sr as f32;
    // The .max(20.0) guard keeps the clamp ordered at absurd sample rates
    // (sr < 40), so an unvalidated doc can't panic the kernel.
    let period = ((srf / first.clamp(20.0, (srf / 2.0).max(20.0))).round() as usize).max(2);
    let mut string: Vec<f32> = (0..period).map(|_| rng.bi()).collect();
    let mut spos = 0usize;
    let bright = pluck.pluck_tone.max(0.0);
    let damp = (-pluck.pluck_tone).max(0.0);
    // Fixed guitar-body resonators: Helmholtz air, top plate, back.
    let body_r = dsp::exp(crate::dsp::NEG_LN_1000 / (0.25 * srf));
    let body_a2 = -body_r * body_r;
    let body: [(f32, f32); 3] = [(100.0, 1.0), (215.0, 0.8), (400.0, 0.5)].map(|(fr, g)| {
        let w0 = TAU * fr / srf;
        (2.0 * body_r * dsp::cos(w0), g * dsp::sin(w0)) // (a1, b0)
    });
    let (mut by1, mut by2) = ([0.0f32; 3], [0.0f32; 3]);
    let (mut lp, mut hp_in, mut hp_out) = (0.0f32, 0.0f32, 0.0f32);
    instrument(move |i, _| {
        let t = i as f32 / srf;
        let y = string[spos];
        let next = string[(spos + 1) % string.len()];
        // Pick click: the highpassed leading edge of the excitation.
        let pick = if t < 0.008 {
            let hp = 0.9 * (hp_out + y - hp_in);
            hp_in = y;
            hp_out = hp;
            pluck.pluck_pick * hp * (1.0 - t / 0.008)
        } else {
            0.0
        };
        // Body resonance driven by the string output.
        let mut body_sum = 0.0f32;
        for k in 0..3 {
            let (a1, b0) = body[k];
            let yr = b0 * y + a1 * by1[k] + body_a2 * by2[k];
            by2[k] = by1[k];
            by1[k] = yr;
            body_sum += yr;
        }
        let sample = (1.0 - 0.3 * pluck.pluck_body) * y + pluck.pluck_body * 0.6 * body_sum + pick;

        // Loop filter: brightness blend then a darkening one-pole.
        let avg = (0.5 + 0.5 * bright) * y + (0.5 - 0.5 * bright) * next;
        lp += damp * (avg - lp);
        let filt = (1.0 - damp) * avg + damp * lp;
        string[spos] = pluck.pluck_decay * filt;
        spos = (spos + 1) % string.len();
        sample
    })
}

/// Inharmonic additive grand . A real piano string is stiff,
/// so its partials stretch sharp: fₖ = k·f₀·√(1 + B·k²). Each partial
/// owns its decay (highs die first — the bright attack mellowing to a
/// warm sustain), a hammer-strike spectrum (a 1/k tilt with a notch at
/// the ~1/8 strike point, opened by velocity), over a detuned unison
/// pair whose slow beating is the shimmer. Bass rings for seconds,
/// treble dies fast.
fn piano_note(
    voice: &SeqVoice,
    gain: f32,
    first: f32,
    sr: u32,
    frames: usize,
    rng: &mut Rng,
) -> Box<dyn Instrument> {
    let srf = sr as f32;
    #[derive(Clone)]
    struct Partial {
        step: f32, // inharmonic frequency ratio to the fundamental
        amp: f32,  // hammer-spectrum amplitude
        env: f32,  // current decay level
        dmul: f32, // per-sample decay multiplier
        phase: [f32; 2],
    }
    // Five tone knobs (defaults reproduce the concert grand bit-for-bit).
    // piano_inharm is validated positive; the .max(0.0) keeps an unvalidated
    // negative/NaN from inverting the clamp bounds and panicking the kernel.
    let attack = attack_frames(frames, sr, 0.006);
    let mut rng = rng.take_draws(attack);
    let inharm = voice.piano.piano_inharm.max(0.0);
    let f0 = first.max(20.0);
    let b_inharm = (7.0e-5 * inharm * (f0 / 55.0)).clamp(5.0e-5 * inharm, 1.2e-3 * inharm);
    let base_decay = (10.0 * voice.piano.piano_decay / (1.0 + f0 / 110.0)).clamp(0.45, 9.0);
    let strike = voice.piano.piano_strike.clamp(0.01, 0.5); // hammer position along the string
    let bright = 0.45 + 0.55 * gain; // velocity opens the high partials
    let hammer = voice.piano.piano_hammer.max(1e-3); // hardness: flattens the tilt
    let detune = 1.0 + (1.000_6_f32 - 1.0) * voice.piano.piano_detune; // unison spread
    let string_det = [1.0 / detune, detune];

    let mut partials: Vec<Partial> = Vec::new();
    let mut k = 1usize;
    while k <= 18 {
        let kf = k as f32;
        let ratio = kf * (1.0 + b_inharm * kf * kf).sqrt();
        if ratio * f0 > 0.45 * srf {
            break; // keep every partial below Nyquist
        }
        let notch = dsp::sin(std::f32::consts::PI * kf * strike).abs();
        let amp = notch / kf * dsp::powf(bright, (kf - 1.0) * 0.18 / hammer);
        let decay = (base_decay / (1.0 + 0.55 * (kf - 1.0))).max(0.05);
        partials.push(Partial {
            step: ratio,
            amp,
            env: 1.0,
            dmul: dsp::one_pole(decay, srf),
            // Spread start phases (golden ratio) so the onset isn't a
            // hard in-phase transient — deterministic, no RNG draw.
            phase: [(kf * 0.618_034).fract(), (kf * 0.381_966).fract()],
        });
        k += 1;
    }
    // Target a per-note peak near 0.5 (as the FM model had): two strings
    // over the summed partial amplitude.
    let norm = 0.5 / (2.0 * partials.iter().map(|p| p.amp).sum::<f32>().max(1e-6));

    instrument(move |i, fi| {
        let dt = fi.max(0.0) / srf;
        let t = i as f32 / srf;
        let mut s = 0.0;
        for p in partials.iter_mut() {
            let inc = dt * p.step;
            let a = p.amp * p.env;
            for (ph, &det) in p.phase.iter_mut().zip(string_det.iter()) {
                s += a * dsp::sin(TAU * *ph);
                *ph += inc * det;
                *ph -= ph.floor();
            }
            p.env *= p.dmul;
        }
        // Felt-hammer thump: a few ms of soft noise on the attack.
        let thump = if i < attack {
            rng.bi() * 0.3 * (1.0 - t / 0.006)
        } else {
            0.0
        };
        s * norm + thump
    })
}

/// Rhodes-style e-piano: a soft FM body (1:1) under a metal tine (14:1)
/// that pings on the attack. Velocity opens the tine.
fn epiano_note(gain: f32, first: f32, sr: u32) -> Box<dyn Instrument> {
    let srf = sr as f32;
    let decay = (5.0 / (1.0 + first.max(20.0) / 250.0)).clamp(0.3, 4.0);
    let (mut cph, mut mph, mut tph) = (0.0f32, 0.0f32, 0.0f32);
    instrument(move |i, fi| {
        let dt = fi.max(0.0) / srf;
        let t = i as f32 / srf;
        let body_idx = (0.5 + 1.0 * gain) * dsp::exp(-t / 0.5);
        let tine_idx = (0.8 + 1.4 * gain) * dsp::exp(-t / 0.035);
        let body = dsp::sin(TAU * cph + body_idx * dsp::sin(TAU * mph));
        let tine = dsp::sin(TAU * cph + tine_idx * dsp::sin(TAU * tph));
        cph += dt;
        cph -= cph.floor();
        mph += dt;
        mph -= mph.floor();
        tph += dt * 14.0;
        tph -= tph.floor();
        (0.75 * body + 0.25 * tine) * dsp::exp(-t / decay)
    })
}

/// Tonewheel organ: drawbars over half the fundamental (so the 16′ bar is
/// an integer partial and every phase wraps cleanly): 16′ 8′ 4′ 2⅔′ 2′,
/// plus the classic percussion ping on the attack.
fn organ_note(sr: u32) -> Box<dyn Instrument> {
    let srf = sr as f32;
    const BARS: [(f32, f32); 5] = [
        (1.0, 0.45),
        (2.0, 1.0),
        (4.0, 0.45),
        (6.0, 0.3),
        (8.0, 0.22),
    ];
    let norm = 1.0 / BARS.iter().map(|(_, g)| g).sum::<f32>();
    let mut phase = 0.0f32; // at f/2
    instrument(move |i, fi| {
        let t = i as f32 / srf;
        let mut s = 0.0;
        for (k, g) in BARS {
            s += g * dsp::sin(TAU * phase * k);
        }
        // Percussion: a 3rd-harmonic ping that fades in 200 ms.
        s += 0.5 * dsp::exp(-t / 0.2) * dsp::sin(TAU * phase * 6.0);
        let sample = s * norm;
        phase += fi.max(0.0) / 2.0 / srf;
        // Wrap on the full drawbar cycle to keep precision.
        phase -= phase.floor();
        sample
    })
}

/// String ensemble: three saws detuned ±8 cents, phase-spread, swelling
/// in like a bow stroke, mellowed by a one-pole lowpass.
fn strings_note(sr: u32) -> Box<dyn Instrument> {
    let srf = sr as f32;
    let detunes = [0.995_39f32, 1.0, 1.004_63]; // ∓8 cents
    let mut phases = [0.0f32, 0.33, 0.67];
    let lp_a = 1.0 - dsp::exp(-TAU * 3_000.0 / srf);
    let mut lp = 0.0f32;
    instrument(move |i, fi| {
        let t = i as f32 / srf;
        let mut s = 0.0;
        for (p, det) in phases.iter_mut().zip(detunes) {
            let dt = fi.max(0.0) * det / srf;
            s += (2.0 * *p - 1.0) - poly_blep(*p, dt);
            *p += dt;
            *p -= p.floor();
        }
        lp += lp_a * (s / 3.0 - lp);
        let swell = 1.0 - dsp::exp(-t / 0.12);
        lp * swell
    })
}

/// Brass: two band-limited saws detuned ±0.4% through a one-pole lowpass
/// whose cutoff swells from ~800 Hz toward ~2.2 kHz over the first ~70 ms —
/// the lip-reed "blat" of a horn attack. Velocity opens the filter further.
fn brass_note(gain: f32, sr: u32) -> Box<dyn Instrument> {
    let srf = sr as f32;
    let detunes = [0.996f32, 1.004];
    let mut phases = [0.0f32, 0.5]; // phase-spread so the onset isn't a click
    let mut lp = 0.0f32;
    instrument(move |i, fi| {
        let t = i as f32 / srf;
        let mut s = 0.0;
        for (p, det) in phases.iter_mut().zip(detunes) {
            let dt = fi.max(0.0) * det / srf;
            s += (2.0 * *p - 1.0) - poly_blep(*p, dt);
            *p += dt;
            *p -= p.floor();
        }
        // The blat: cutoff opens over ~70 ms; velocity pushes it brighter.
        let cutoff = 800.0 + (1_400.0 + 1_200.0 * gain) * (1.0 - dsp::exp(-t / 0.07));
        let a = 1.0 - dsp::exp(-TAU * cutoff.min(0.45 * srf) / srf);
        lp += a * (s * 0.5 - lp);
        lp
    })
}

/// Concert flute: a sine with a ~5.5 Hz vibrato that fades in over ~150 ms
/// (a player settling into the note), over breath — white noise through a
/// gentle one-pole lowpass, louder with velocity. One RNG draw per sample,
/// in sample order, so chunking can't change the output.
fn flute_note(gain: f32, sr: u32, mut rng: Rng) -> Box<dyn Instrument> {
    let srf = sr as f32;
    let lp_a = 1.0 - dsp::exp(-TAU * 1_200.0 / srf);
    let (mut phase, mut vib, mut lp) = (0.0f32, 0.0f32, 0.0f32);
    instrument(move |i, fi| {
        let t = i as f32 / srf;
        // Vibrato swells in after the attack, to ±0.6% of pitch.
        let depth = 0.006 * (1.0 - dsp::exp(-t / 0.15));
        let fmod = 1.0 + depth * dsp::sin(TAU * vib);
        vib += 5.5 / srf;
        vib -= vib.floor();
        phase += fi.max(0.0) * fmod / srf;
        phase -= phase.floor();
        // Breath: one draw per sample, lowpassed to an airy hiss.
        lp += lp_a * (rng.bi() - lp);
        0.9 * dsp::sin(TAU * phase) + (0.02 + 0.03 * gain) * lp
    })
}

/// Marimba-like mallet: a sine fundamental with two fast-decaying strike
/// partials (ratios ~3.9 and ~9.2 — the wooden bar modes) that die in tens
/// of milliseconds. Velocity brightens the strike. Woodier and
/// shorter-lived than the e-piano.
fn mallet_note(gain: f32, sr: u32) -> Box<dyn Instrument> {
    let srf = sr as f32;
    let bright = 0.4 + 0.6 * gain;
    let mut ph = [0.0f32; 3];
    instrument(move |i, fi| {
        let dt = fi.max(0.0) / srf;
        let t = i as f32 / srf;
        let s = dsp::sin(TAU * ph[0])
            + bright * 0.5 * dsp::exp(-t / 0.03) * dsp::sin(TAU * ph[1])
            + bright * 0.25 * dsp::exp(-t / 0.01) * dsp::sin(TAU * ph[2]);
        let sample = 0.7 * s;
        ph[0] += dt;
        ph[1] += dt * 3.9;
        ph[2] += dt * 9.2;
        for p in ph.iter_mut() {
            *p -= p.floor();
        }
        sample
    })
}

/// Struck bell: additive inharmonic partials (1, 2.02, 2.74, 4.07, 5.43 —
/// the hum/prime/tierce stack of a real bell), each with its own decay so
/// the highs die first and the hum rings on, plus a 0.1% detuned twin of
/// the fundamental whose slow beating is the shimmer.
fn bell_note(sr: u32) -> Box<dyn Instrument> {
    let srf = sr as f32;
    // (ratio, gain, decay secs).
    const PARTIALS: [(f32, f32, f32); 5] = [
        (1.0, 1.0, 3.0),
        (2.02, 0.6, 1.5),
        (2.74, 0.4, 0.8),
        (4.07, 0.3, 0.4),
        (5.43, 0.2, 0.25),
    ];
    let mut phases = [0.0f32; 6]; // 5 partials + the detuned twin
    let norm = 1.0 / (1.0 + PARTIALS.iter().map(|(_, g, _)| g).sum::<f32>());
    instrument(move |i, fi| {
        let dt = fi.max(0.0) / srf;
        let t = i as f32 / srf;
        let mut s = 0.0;
        for (j, &(ratio, g, decay)) in PARTIALS.iter().enumerate() {
            s += g * dsp::exp(-t / decay.max(1e-3)) * dsp::sin(TAU * phases[j]);
            phases[j] += dt * ratio;
            phases[j] -= phases[j].floor();
        }
        // 0.1% detuned twin of the fundamental: the slow-beat shimmer.
        s += dsp::exp(-t / 3.0) * dsp::sin(TAU * phases[5]);
        phases[5] += dt * 1.001;
        phases[5] -= phases[5].floor();
        s * norm
    })
}

/// Fingered/synth bass: a saw through a velocity-swept one-pole lowpass over
/// a sine sub. Every constant is a `bass_*` knob; the defaults reproduce the
/// original fingered bass bit-for-bit (and draw no RNG, so it streams
/// byte-identically). `bass_click` adds a deterministic pick tick,
/// `bass_drive` a tanh grit, `bass_sub_ratio` an octave-down sub.
fn bass_note(voice: &SeqVoice, gain: f32, sr: u32) -> Box<dyn Instrument> {
    let bass = *voice.bass;
    let srf = sr as f32;
    const BASS_CLICK_TAU: f32 = 0.008;
    let decay = bass.bass_decay.max(1e-3);
    let body_decay = bass.bass_body_decay.max(1e-3);
    let drive = bass.bass_drive.clamp(0.0, 1.0);
    let mut phase = 0.0f32;
    let mut sub_phase = 0.0f32;
    let mut lp = 0.0f32;
    instrument(move |i, fi| {
        let dt = fi.max(0.0) / srf;
        let t = i as f32 / srf;
        let saw = (2.0 * phase - 1.0) - poly_blep(phase, dt);
        let cutoff = bass.bass_cutoff
            + (bass.bass_env + bass.bass_env_vel * gain) * dsp::exp(-t / decay)
            + bass.bass_click * dsp::exp(-t / BASS_CLICK_TAU);
        let a = 1.0 - dsp::exp(-TAU * cutoff / srf);
        lp += a * (saw - lp);
        let body = lp + drive * (dsp::tanh(lp * (1.0 + 2.0 * drive)) - lp);
        let sub = dsp::sin(TAU * sub_phase);
        let sample = (bass.bass_body * body + bass.bass_sub * sub) * dsp::exp(-t / body_decay);
        phase += dt;
        phase -= phase.floor();
        sub_phase += dt * bass.bass_sub_ratio;
        sub_phase -= sub_phase.floor();
        sample
    })
}
