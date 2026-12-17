//! Alternative articulations. Stable identifiers leave existing scores intact.
use super::{ExpressionPoint, InstrumentSpec, shaped};
use media_digital_signal_processing::{Biquad, Rng};
use std::f32::consts::TAU;

pub(super) fn finger(s: &InstrumentSpec, sr: f32, n: usize, hz: f32) -> Vec<f32> {
    let mut rng = Rng::new(s.seed);
    let pick = 0.18 + 0.025 * rng.bipolar();
    let mut noise = Biquad::high_pass(1800.0_f32.min(sr * 0.4), 0.72, sr);
    let brightness = 0.24 + 0.43 * s.tone + 0.33 * s.gain;
    (0..n)
        .map(|i| {
            let t = i as f32 / sr;
            let mut y = 0.0;
            for k in 1..=14 {
                let h = k as f32;
                let f = hz * h * (1.0 + 0.00009 * h * h);
                if f > sr * 0.47 {
                    break;
                }
                let damping = 6.3 - 4.8 * s.decay + h * h * (0.38 - 0.3 * brightness);
                y += (TAU * f * t).sin() * (h * pick * TAU).sin() * (-t * damping).exp() / h.powf(1.85 - 0.63 * brightness);
            }
            (0.51 * y + noise.process(rng.bipolar()) * 0.08 * (-t * 260.0).exp()) * shaped(t, s.duration, 0.0014, 0.046)
        })
        .collect()
}

// A forward cursor keeps sampling linear in the number of frames plus targets.
fn gesture(s: &InstrumentSpec, points: &[ExpressionPoint]) -> impl FnMut(f32) -> (f32, f32) {
    let mut start = ExpressionPoint { at: 0.0, note: f32::from(s.note), pressure: 1.0 };
    let mut rest = points;
    move |time| {
        while let Some((end, next)) = rest.split_first() {
            if time < end.at {
                let u = (time - start.at) / (end.at - start.at);
                let note = start.note + (end.note - start.note) * u;
                return (440.0 * ((note - 69.0) / 12.0).exp2(), start.pressure + (end.pressure - start.pressure) * u);
            }
            start = *end;
            rest = next;
        }
        (440.0 * ((start.note - 69.0) / 12.0).exp2(), start.pressure)
    }
}

pub(super) fn glide_bass(s: &InstrumentSpec, sr: f32, n: usize, hz: f32, points: &[ExpressionPoint]) -> Vec<f32> {
    let mut phase = 0.0;
    let mut sample = gesture(s, points);
    (0..n)
        .map(|i| {
            let t = i as f32 / sr;
            let (pitch, pressure) = if points.is_empty() { (hz * (1.0 + 0.095 * (-t * 42.0).exp()), 1.0) } else { sample(t) };
            phase = (phase + TAU * pitch / sr) % TAU;
            let edge = (0.22 + s.tone * 0.54) * (-t * 9.0).exp();
            let y = phase.sin() + (phase * 2.0).sin() * edge + (phase * 3.0).sin() * 0.14;
            (1.28 * y).tanh() * (-t * (1.65 - 1.4 * s.decay)).exp() * shaped(t, s.duration, 0.004, 0.025 + 0.06 * s.decay) * pressure
        })
        .collect()
}

pub(super) fn bowed(s: &InstrumentSpec, sr: f32, n: usize, hz: f32, points: &[ExpressionPoint]) -> Vec<f32> {
    let mut sample = gesture(s, points);
    let mut rng = Rng::new(s.seed);
    let rate = 4.65 + 0.42 * rng.bipolar();
    let mut phases = [0.0, rng.bipolar(), rng.bipolar()];
    let mut hair = Biquad::band_pass((hz * 8.0).min(2100.0).min(sr * 0.4), 0.75, sr);
    let attack = (0.24 - 0.16 * s.gain).min(s.duration * 0.31);
    (0..n)
        .map(|i| {
            let t = i as f32 / sr;
            let progress = t / s.duration;
            let (hz, pressure) = if points.is_empty() { (hz, 0.52 + 0.48 * (progress * 2.15).sin()) } else { sample(t) };
            let vibrato = 0.0032 * (t * 2.8).min(1.0);
            let mut body = 0.0;
            for (j, p) in phases.iter_mut().enumerate() {
                let drift = (j as f32 - 1.0) * 0.0026;
                let bend = vibrato * (TAU * (rate + drift * 100.0) * t + j as f32).sin();
                *p = (*p + TAU * hz / sr * (1.0 + bend + drift)) % TAU;
                let bright = pressure * (0.29 + s.tone * 0.5 + s.gain * 0.2);
                for k in 1..=9 {
                    if hz * k as f32 > sr * 0.47 {
                        break;
                    }
                    let amp = if k == 1 { 1.0 } else { bright * 1.37 / k as f32 };
                    body += (*p * k as f32).sin() * amp;
                }
            }
            let breath = hair.process(rng.bipolar()) * (0.025 + 0.12 * (-t * 17.0).exp());
            let env = shaped(t, s.duration, attack, (0.12 + s.decay * 0.32).min(s.duration * 0.35));
            (body * 0.18 + breath) * env * pressure
        })
        .collect()
}

pub(super) fn bronze(s: &InstrumentSpec, sr: f32, n: usize, hz: f32) -> Vec<f32> {
    // Hum, prime, minor third, fifth, nominal and short crown modes.
    let modes = [
        (0.5, 0.18, 1.1),
        (1.0, 0.43, 1.0),
        (1.192, 0.106, 1.6),
        (1.506, 0.086, 1.9),
        (2.008, 0.21, 2.9),
        (2.73, 0.11, 4.6),
        (4.18, 0.075, 7.3),
        (5.43, 0.057, 10.6),
    ];
    let mut rng = Rng::new(s.seed);
    let split = 0.65 + 0.15 * rng.bipolar();
    (0..n)
        .map(|i| {
            let t = i as f32 / sr;
            let mut y = 0.0;
            for (ratio, amp, damping) in modes {
                if ratio * hz >= sr * 0.47 {
                    continue;
                }
                let a = if ratio > 1.6 { amp * (0.25 + s.tone + s.gain) } else { amp };
                y += (TAU * ratio * hz * t).sin() * a * (-t * damping / (0.45 + s.decay * 1.4)).exp();
            }
            y * (0.88 + 0.12 * (TAU * split * t).cos()) * shaped(t, s.duration, 0.003, 0.16)
        })
        .collect()
}

pub(super) fn membrane(s: &InstrumentSpec, sr: f32, n: usize) -> Vec<f32> {
    let mut noise = Rng::new(s.seed);
    let mut felt = Biquad::band_pass((1400.0 + 3100.0 * s.tone).min(sr * 0.4), 0.92, sr);
    let mut phase = 0.0;
    (0..n)
        .map(|i| {
            let t = i as f32 / sr;
            phase += TAU / sr * (48.0 + 94.0 * (-t * 35.0).exp() + 136.0 * (-t * 175.0).exp());
            let strike = felt.process(noise.bipolar()) * (-t * 225.0).exp() * (0.15 + s.tone);
            let body = (phase.sin() + 0.24 * (phase * 2.0).sin() * (-t * 20.0).exp()) * (-t * (15.0 - 10.0 * s.decay)).exp();
            (1.65 * body + strike).tanh() * shaped(t, s.duration, 0.0006, 0.031)
        })
        .collect()
}

#[test]
fn connected_stroke_does_not_restart_at_a_redundant_target() {
    use super::{Instrument, render_stroke};
    let s = InstrumentSpec::new(Instrument::BowedSection, 55);
    let point = ExpressionPoint { at: 0.0, note: 55.0, pressure: 0.75 };
    let held = render_stroke(&s, &[point], 48000.0).unwrap();
    assert!(held.iter().any(|frame| frame[0].abs() > 0.1));
    assert_eq!(held, render_stroke(&s, &[point, ExpressionPoint { at: 0.3, ..point }], 48000.0).unwrap());
    assert!(render_stroke(&s, &[point, point], 48000.0).is_err());
}
