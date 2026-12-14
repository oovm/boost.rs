//! Streaming stereo effects. One instance owns the history of one bus.

/// Peak follower with an independent attack and release.
#[derive(Clone)]
pub struct Duck {
    attack: f32,
    release: f32,
    envelope: f32,
    depth: f32,
}

impl Duck {
    /// Maximum attenuation is in dB. The detector reaches full depth at -12 dBFS.
    pub fn new(rate: u32, depth_db: f32, attack_ms: f32, release_ms: f32) -> Self {
        let coefficient = |ms: f32| (-1000.0 / (rate as f32 * ms.max(0.1))).exp();
        Self { attack: coefficient(attack_ms), release: coefficient(release_ms), envelope: 0.0, depth: depth_db }
    }

    /// Return one linked stereo gain, preserving the target's pan.
    pub fn gain(&mut self, left: f32, right: f32) -> f32 {
        let target = (left.abs().max(right.abs()) * 4.0).min(1.0);
        let a = if target > self.envelope { self.attack } else { self.release };
        self.envelope = a * self.envelope + (1.0 - a) * target;
        10.0_f32.powf(-self.depth * self.envelope / 20.0)
    }
}

#[derive(Clone)]
struct Tap {
    samples: Vec<f32>,
    index: usize,
    damped: f32,
    decay: f32,
}

impl Tap {
    fn new(rate: u32, delay: f32, tail: f32) -> Self {
        let n = (rate as f32 * delay).round().max(1.0) as usize;
        Self { samples: vec![0.0; n], index: 0, damped: 0.0, decay: 0.001_f32.powf(delay / tail.max(0.05)) }
    }

    fn read(&self) -> f32 {
        self.samples[self.index]
    }

    fn write(&mut self, input: f32, feedback: f32) {
        self.damped += 0.54 * (feedback - self.damped);
        self.samples[self.index] = input + self.decay * self.damped;
        self.index = (self.index + 1) % self.samples.len();
    }
}

/// Four coupled delays with an orthogonal feedback matrix and high-frequency damping.
/// This return contains reflections only. Mix the dry signal exactly once.
#[derive(Clone)]
pub struct Room {
    lines: [Tap; 4],
}

impl Room {
    /// Size controls the first reflection. Tail is the nominal low-frequency RT60.
    pub fn new(rate: u32, size: f32, tail: f32) -> Self {
        let scale = 0.5 + size.clamp(0.0, 1.0);
        Self { lines: [0.0173, 0.0239, 0.0311, 0.0437].map(|time| Tap::new(rate, time * scale, tail)) }
    }

    /// Process one stereo frame. Feeding silence lets the return decay.
    pub fn process(&mut self, l: f32, r: f32) -> [f32; 2] {
        let [a, b, c, d] = self.lines.each_ref().map(Tap::read);
        let mean = (a + b + c + d) * 0.5;
        self.lines[0].write(l, mean - a);
        self.lines[1].write(r, mean - b);
        self.lines[2].write(0.65 * l + 0.35 * r, mean - c);
        self.lines[3].write(0.65 * r + 0.35 * l, mean - d);
        [(a + 0.68 * d - 0.31 * c) * 0.44, (b + 0.68 * c - 0.31 * d) * 0.44]
    }
}
