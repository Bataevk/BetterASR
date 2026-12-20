//! Microphone capture (cpal) and streaming resampling to the 16 kHz the recognizer takes.
#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "sample math: counts, rates and tap indices stay far below 2^24, and the filter sizes are small positive"
)]

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{Arc, Mutex};

/// Sample rate of the recognizer's input.
pub(crate) const SR: u32 = 16_000;

/// Records the default input device, mixed down to mono, while it lives.
pub(crate) struct Recorder {
    _stream: cpal::Stream,
    buf: Arc<Mutex<Vec<f32>>>,
    /// The device's own sample rate.
    pub(crate) rate: u32,
}

impl Recorder {
    pub(crate) fn start() -> Result<Self, String> {
        let dev = cpal::default_host()
            .default_input_device()
            .ok_or("no input device")?;
        let cfg = dev.default_input_config().map_err(|e| e.to_string())?;
        let (rate, channels, format) = (
            cfg.sample_rate(),
            usize::from(cfg.channels()),
            cfg.sample_format(),
        );
        // A second of room: the worker drains it every ~60 ms, so the audio thread never reallocates.
        let buf = Arc::new(Mutex::new(Vec::<f32>::with_capacity(rate as usize)));
        let on_error = |e| crate::log(format!("audio.error: {e}"));
        let stream = match format {
            cpal::SampleFormat::F32 => {
                let b = Arc::clone(&buf);
                dev.build_input_stream::<f32, _, _>(
                    cfg.config(),
                    move |d, _| {
                        b.lock().unwrap().extend(
                            d.chunks(channels)
                                .map(|f| f.iter().sum::<f32>() / f.len() as f32),
                        );
                    },
                    on_error,
                    None,
                )
            }
            cpal::SampleFormat::I16 => {
                let b = Arc::clone(&buf);
                dev.build_input_stream::<i16, _, _>(
                    cfg.config(),
                    move |d, _| {
                        b.lock().unwrap().extend(d.chunks(channels).map(|f| {
                            f.iter().map(|&s| f32::from(s) / 32768.0).sum::<f32>() / f.len() as f32
                        }));
                    },
                    on_error,
                    None,
                )
            }
            other => return Err(format!("unsupported sample format {other:?}")),
        }
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Recorder {
            _stream: stream,
            buf,
            rate,
        })
    }

    /// Moves out what was recorded since the last call.
    pub(crate) fn take(&self) -> Vec<f32> {
        let fresh = Vec::with_capacity(self.rate as usize);
        std::mem::replace(&mut *self.buf.lock().unwrap(), fresh)
    }
}

/// Polyphase windowed-sinc resampler to 16 kHz for any input rate, fed in chunks.
///
/// Output sample `i` sits at input position `i * down / up`; its filter row depends only on the fractional part,
/// of which there are `up` kinds, so all rows are computed once.
pub(crate) struct Resampler {
    up: usize,
    down: usize,
    /// Taps on each side of the output position.
    half: usize,
    /// `up` rows of `2 * half` taps, each row summing to 1.
    taps: Vec<f32>,
    /// Input from absolute sample `base` on (what the next outputs still need).
    buf: Vec<f32>,
    base: usize,
    /// Input samples received in all.
    fed: usize,
    /// Index of the next output sample.
    next: usize,
}

impl Resampler {
    pub(crate) fn new(rate: u32) -> Self {
        let g = gcd(rate, SR);
        let (up, down) = ((SR / g) as usize, (rate / g) as usize);
        let ratio = f64::from(rate) / f64::from(SR);
        let cutoff = 0.5 * ratio.recip().min(1.0) * 0.95; // cycles per input sample: 95 % of the lower Nyquist
        let half = (16.0 * ratio.max(1.0)).ceil() as usize;
        let n = 2 * half;
        let mut taps = Vec::with_capacity(up * n);
        for phase in 0..up {
            let frac = phase as f64 / up as f64;
            let row: Vec<f64> = (0..n)
                .map(|k| {
                    let d = frac + half as f64 - 1.0 - k as f64; // distance from the output position
                    let a = std::f64::consts::TAU * cutoff * d;
                    let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
                    sinc * (0.5 + 0.5 * (std::f64::consts::PI * d / half as f64).cos()) // Hann window
                })
                .collect();
            let sum: f64 = row.iter().sum();
            taps.extend(row.iter().map(|t| (t / sum) as f32));
        }
        Resampler {
            up,
            down,
            half,
            taps,
            buf: Vec::new(),
            base: 0,
            fed: 0,
            next: 0,
        }
    }

    /// Resamples `input`, appending to `out` every output sample whose taps are all known.
    pub(crate) fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        self.fed += input.len();
        let fed = self.fed;
        self.run(out, |_, centre, half| centre + half < fed);
    }

    /// End of input: the last outputs, with silence after the end.
    pub(crate) fn finish(&mut self, out: &mut Vec<f32>) {
        let total = self.fed * self.up / self.down;
        self.run(out, |i, _, _| i < total);
    }

    fn run(&mut self, out: &mut Vec<f32>, ready: impl Fn(usize, usize, usize) -> bool) {
        if self.up == self.down {
            out.extend_from_slice(&self.buf);
            self.base += self.buf.len();
            self.buf.clear();
            return;
        }
        let n = 2 * self.half;
        loop {
            let pos = self.next * self.down;
            let (centre, phase) = (pos / self.up, pos % self.up);
            if !ready(self.next, centre, self.half) {
                break;
            }
            let row = &self.taps[phase * n..][..n];
            let first = (centre + 1).checked_sub(self.half); // None: the window starts before the audio
            let value = match first {
                Some(f) if f >= self.base && f - self.base + n <= self.buf.len() => row
                    .iter()
                    .zip(&self.buf[f - self.base..][..n])
                    .map(|(t, x)| t * x)
                    .sum(),
                _ => {
                    // the edges: samples before the start or after the end count as silence
                    let lo = centre.cast_signed() + 1 - self.half.cast_signed();
                    (0..n)
                        .map(|k| {
                            let j = lo + k.cast_signed() - self.base.cast_signed();
                            usize::try_from(j)
                                .ok()
                                .and_then(|j| self.buf.get(j))
                                .map_or(0.0, |x| x * row[k])
                        })
                        .sum()
                }
            };
            out.push(value);
            self.next += 1;
        }
        // drop input no later output needs
        let keep_from = ((self.next * self.down / self.up) + 1).saturating_sub(self.half);
        if keep_from > self.base {
            let drop = (keep_from - self.base).min(self.buf.len());
            self.buf.drain(..drop);
            self.base += drop;
        }
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Duration of `samples` at 16 kHz, in seconds.
pub(crate) fn seconds(samples: usize) -> f64 {
    samples as f64 / f64::from(SR)
}

/// Resamples a whole recording.
pub(crate) fn resample(x: &[f32], rate: u32) -> Vec<f32> {
    let mut r = Resampler::new(rate);
    let mut out = Vec::with_capacity(x.len() * SR as usize / rate as usize + 1);
    r.push(x, &mut out);
    r.finish(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, hz: f64, secs: f64) -> Vec<f32> {
        (0..(f64::from(rate) * secs) as usize)
            .map(|i| (std::f64::consts::TAU * hz * i as f64 / f64::from(rate)).sin() as f32)
            .collect()
    }

    #[test]
    fn keeps_length_and_tone() {
        for rate in [16_000, 22_050, 24_000, 44_100, 48_000] {
            let x = tone(rate, 440.0, 1.0);
            let y = resample(&x, rate);
            assert_eq!(y.len(), 16_000, "rate {rate}");
            let want = tone(SR, 440.0, 1.0);
            let err = y[200..15_800]
                .iter()
                .zip(&want[200..15_800])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(err < 0.01, "rate {rate}: max error {err}");
        }
    }

    #[test]
    fn chunked_equals_whole() {
        let x = tone(44_100, 1000.0, 0.5);
        let whole = resample(&x, 44_100);
        let mut r = Resampler::new(44_100);
        let mut out = Vec::new();
        for c in x.chunks(777) {
            r.push(c, &mut out);
        }
        r.finish(&mut out);
        assert_eq!(out, whole);
    }

    #[test]
    fn removes_frequencies_above_8k() {
        let y = resample(&tone(48_000, 12_000.0, 0.5), 48_000);
        let peak = y[200..7_800].iter().map(|v| v.abs()).fold(0.0, f32::max);
        assert!(peak < 0.01, "12 kHz leaked through: {peak}");
    }
}
