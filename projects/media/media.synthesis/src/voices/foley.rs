//! Layered procedural Foley. Separate deterministic exciters keep air and
//! contact variations independent when a layer is edited.
use crate::{Family, SfxSpec};
use media_digital_signal_processing::{Biquad, Rng};
use std::f32::consts::TAU;

pub(super) fn event(s: &SfxSpec, sr: f32, frames: usize) -> Vec<f32> {
    let mut air = Rng::new(s.seed);
    let mut material = Rng::new(s.seed ^ 0x7da7_15ed);
    let mut dust = Rng::new(s.seed ^ 0xd28e_f6b3);
    let band = |f: f32, q| Biquad::band_pass((f * s.pitch).min(sr * 0.42), q, sr);
    let mut pressure = band(168.0, 0.86);
    let mut rustle = band(1250.0 + 2600.0 * s.brightness, 1.4);
    let mut whistle = band(423.0, 3.4);
    let mut distant = Biquad::low_pass(1100.0_f32.min(sr * 0.43), 0.71, sr);
    let mut surface = 0.0;
    let phase = TAU * dust.unit();
    (0..frames)
        .map(|i| {
            let t = i as f32 / sr;
            let u = t / s.duration;
            let edge = (t / 0.003).min(1.0) * ((s.duration - t) / 0.025).min(1.0);
            let body = pressure.process(air.bipolar());
            let grain = rustle.process(material.bipolar()) * (0.24 + s.brightness);
            let pulse = |centre: f32, width: f32| (-((u - centre) / width).powi(2)).exp();
            let y = match s.family {
                Family::Wing | Family::Flock => {
                    let flutter = (TAU * (9.0 * u + 4.0 * u * u) + phase).sin().abs();
                    let front = body * (pulse(0.37, 0.17) + 0.42 * pulse(0.74, 0.13));
                    let feathers = grain * (0.16 + flutter * 0.38) * (pulse(0.51, 0.21) + 0.37 * pulse(0.84, 0.09));
                    if s.family == Family::Flock {
                        distant.process((front + feathers) * (0.42 + 0.33 * (TAU * 4.7 * u).sin()) + 0.16 * grain * pulse(0.23, 0.13))
                    }
                    else {
                        front * 1.8 + feathers
                    }
                }
                Family::ValleyWind => {
                    let gust = 0.57 + 0.24 * (TAU * t * 0.39 + phase).sin() + 0.13 * (TAU * t * 0.83).sin();
                    let whistle = whistle.process(dust.bipolar()) * gust * gust;
                    (body * 0.7 + whistle * 0.39 + grain * 0.048) * gust * (u * TAU * 0.5).sin().max(0.0).sqrt()
                }
                Family::Stylus => {
                    let hit = (TAU * 122.0 * s.pitch * t).sin() * (-t * 42.0).exp();
                    let skip = (t - 0.036).max(0.0);
                    let rebound = (TAU * 198.0 * s.pitch * skip).sin() * (-skip * 85.0).exp();
                    surface *= 0.87;
                    if dust.unit() < 32.0 / sr {
                        surface = dust.bipolar() * 0.15;
                    }
                    let attack = 0.91 * (-t * 275.0).exp();
                    if let Some(layers) = s.layers {
                        layers.contact * (0.48 * hit + grain * attack)
                            + layers.rebound * (0.15 * rebound)
                            + layers.surface * (grain * 0.027 + surface)
                    }
                    else {
                        0.48 * hit + 0.15 * rebound + grain * (attack + 0.027) + surface
                    }
                }
                _ => unreachable!("only Foley families are routed here"),
            };
            y * edge
        })
        .collect()
}
