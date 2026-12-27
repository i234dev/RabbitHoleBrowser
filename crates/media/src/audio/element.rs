//! An element reuses its player's one clock, resampler and mixer input.
//! While attached, the only path from that input to the device is through
//! the graph. The optional analyser history is taken before the graph gain.

use super::{AudioSink, SinkState};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

/// Shared by every response of one resource and all of its consumers.
/// No samples are readable until the first response has been checked.
/// A later opaque range or redirect closes access for the entire player.
#[derive(Default)]
pub struct MediaReadAccess(AtomicU8);

impl MediaReadAccess {
    const ALLOWED: u8 = 1;
    const BLOCKED: u8 = 2;

    pub fn response(&self, readable: bool) {
        self.0.fetch_max(if readable { Self::ALLOWED } else { Self::BLOCKED }, Ordering::Release);
    }

    pub fn readable(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::ALLOWED
    }
}

pub(super) struct ElementRoute {
    access: Arc<MediaReadAccess>,
    running: bool,
    pub(super) gain: f32,
    pub(super) monitor: Option<History>,
}

impl ElementRoute {
    pub(super) fn allowed(&self) -> bool {
        self.running && self.access.readable()
    }
}

// Largest Web Audio analyser FFT. Allocate once on the control thread,
// and only for players feeding an analyser.
pub(super) const MAX_SAMPLES: usize = 32768;

pub(super) struct History {
    samples: VecDeque<f32>,
    rate: u32,
    phase: u32,
    previous: f32,
}

impl History {
    fn new(rate: u32) -> Self {
        Self { samples: VecDeque::with_capacity(MAX_SAMPLES), rate, phase: 0, previous: 0.0 }
    }

    fn clear(&mut self) {
        self.samples.clear();
        self.phase = 0;
        self.previous = 0.0;
    }

    fn push(&mut self, value: f32) {
        if self.samples.len() == MAX_SAMPLES { self.samples.pop_front(); }
        self.samples.push_back(value);
    }

    /// The graph's sample rate may differ from the output device's.
    pub(super) fn record(&mut self, value: f32, device_rate: u32) {
        if device_rate == 0 { return; }
        if self.rate == device_rate {
            self.push(value);
        } else {
            self.phase += self.rate;
            while self.phase >= device_rate {
                self.phase -= device_rate;
                let weight = self.phase as f32 / self.rate as f32;
                self.push(value + (self.previous - value) * weight);
            }
        }
        self.previous = value;
    }
}

impl SinkState {
    pub(super) fn element_route(&mut self, access: Arc<MediaReadAccess>, running: bool, gain: f32, monitor_rate: u32) {
        let route = self.element.get_or_insert_with(|| Box::new(ElementRoute {
            access, running, gain: 0.0, monitor: None,
        }));
        route.running = running;
        route.gain = if gain.is_finite() { gain } else { 0.0 };
        if !running || !(8000..=192000).contains(&monitor_rate) {
            route.monitor = None;
        } else if route.monitor.as_ref().is_none_or(|m| m.rate != monitor_rate) {
            route.monitor = Some(History::new(monitor_rate));
        }
    }

    pub(super) fn reset_monitor(&mut self) {
        if let Some(monitor) = self.element.as_mut().and_then(|route| route.monitor.as_mut()) {
            monitor.clear();
        }
    }

    pub(super) fn element_samples(&self, count: usize) -> Option<Vec<f32>> {
        let route = self.element.as_ref()?;
        if !route.allowed() || !self.playing || self.muted || self.volume == 0.0 || count > MAX_SAMPLES {
            return None;
        }
        let history = &route.monitor.as_ref()?.samples;
        let mut out = vec![0.0; count];
        let available = count.min(history.len());
        for (sample, value) in out[count - available..].iter_mut().zip(history.iter().skip(history.len() - available)) {
            *sample = *value;
        }
        Some(out)
    }
}

impl AudioSink {
    pub(crate) fn element_route(&self, access: Arc<MediaReadAccess>, running: bool, gain: f32, monitor_rate: u32) {
        self.st().element_route(access, running, gain, monitor_rate);
    }

    pub(crate) fn element_samples(&self, count: usize) -> Option<Vec<f32>> {
        self.st().element_samples(count)
    }

    pub(crate) fn element_audible(&self) -> bool {
        self.st().element.as_ref().is_none_or(|route| route.allowed() && route.gain != 0.0)
    }
}

/// Blackman window and normalized real-input spectrum for AnalyserNode.
/// Performed on demand on the script thread, never in the mixer callback.
pub fn element_spectrum(samples: &[f32]) -> Vec<f32> {
    let n = samples.len();
    if !(32..=MAX_SAMPLES).contains(&n) || !n.is_power_of_two() { return Vec::new(); }
    let mut bins = vec![(0.0, 0.0); n];
    let turn = std::f64::consts::TAU;
    let shift = usize::BITS - n.trailing_zeros();
    for (i, &sample) in samples.iter().enumerate() {
        let angle = turn * i as f64 / n as f64;
        let window = 0.42 - 0.5 * angle.cos() + 0.08 * (2.0 * angle).cos();
        bins[i.reverse_bits() >> shift].0 = window * f64::from(sample);
    }
    // Radix-2 FFT, in bit-reversed input order.
    let mut size = 2;
    while size <= n {
        let (sin, cos) = (-turn / size as f64).sin_cos();
        for block in bins.chunks_exact_mut(size) {
            let (left, right) = block.split_at_mut(size / 2);
            let (mut re, mut im) = (1.0, 0.0);
            for (a, b) in left.iter_mut().zip(right) {
                let x = re * b.0 - im * b.1;
                let y = im * b.0 + re * b.1;
                *b = (a.0 - x, a.1 - y);
                *a = (a.0 + x, a.1 + y);
                (re, im) = (re * cos - im * sin, re * sin + im * cos);
            }
        }
        size *= 2;
    }
    bins[..n / 2].iter().map(|(re, im)| (re.hypot(*im) / n as f64) as f32).collect()
}
