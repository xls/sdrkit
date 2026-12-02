//! Which bands of a wide input hold a burst: the power of each band in short readings, against the band's own noise.
//!
//! Frames of `n` points with a Hann window follow each other without overlap; one FFT per frame serves every band. A reading
//! is the mean power of a band's bins over a whole number of frames. The noise of a band is the lower quartile of its last
//! [`HISTORY`] readings, taken again every [`NOISE_EVERY`] readings: a band that is quiet most of the time reads its noise
//! there. A band is active in a reading whose power is more than `rise` times its noise. Until [`FIRST`] readings are in,
//! every band is active.
//!
//! ```
//! use sdrkit_algo_dsp::bandgate::BandGate;
//! use sdrkit_algo_dsp::Complex32;
//! // Two bands of 1 MHz in an input at 8 MHz, readings of 32 µs, active from 4 dB above the noise.
//! let mut g = BandGate::new(8e6, &[(-2e6, 0.5e6), (2e6, 0.5e6)], 32e-6, 2.5).unwrap();
//! assert_eq!(g.reading(), 256);
//! let mut n = 0;
//! g.process(&vec![Complex32::new(0.0, 0.0); 2560], |_, _, _, _| n += 1);
//! assert_eq!(n, 10);
//! ```

use crate::error::{DspError, Param};
use crate::fft::WindowedFft;
use crate::window::Window;
use num_complex::Complex32;

/// The most bands of a gate.
pub const MAX_BANDS: usize = 64;
/// The readings the noise of a band is taken from.
pub const HISTORY: usize = 256;
/// The readings between two takes of the noise.
pub const NOISE_EVERY: usize = 64;
/// The readings before the first take of the noise.
pub const FIRST: usize = 32;

/// The burst gate of a set of bands (module documentation).
pub struct BandGate {
    n: usize,
    fft: WindowedFft,
    /// The bins of each band as (first, count) in `bins`.
    bands: Vec<(usize, usize)>,
    bins: Vec<usize>,
    carry: Vec<Complex32>,
    frames: usize,
    /// The frames of the reading in progress.
    filled: usize,
    acc: Vec<f32>,
    power: Vec<f32>,
    scale: f32,
    /// `history[band * HISTORY + reading % HISTORY]`.
    history: Vec<f32>,
    noise: Vec<f32>,
    scratch: Vec<f32>,
    readings: u64,
    /// The index of the first sample of the reading in progress.
    t: u64,
    rise: f32,
}

impl std::fmt::Debug for BandGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BandGate({} bands, {} x {} points)", self.bands.len(), self.frames, self.n)
    }
}

impl BandGate {
    /// A gate for input at `rate` Hz and the bands `(centre, half width)` in Hz from the input's centre (1 to
    /// [`MAX_BANDS`]), with readings of about `reading_s` seconds; a band is active above `rise` times its noise. Errors for
    /// a band outside the input, a half width or a reading that is not positive, or a `rise` not above 1.
    pub fn new(rate: f64, bands: &[(f64, f64)], reading_s: f64, rise: f64) -> Result<Self, DspError> {
        if !(rate > 0.0 && rate.is_finite()) {
            return Param::InputRate.positive(rate);
        }
        if bands.is_empty() || bands.len() > MAX_BANDS {
            return Param::Bands.range(1.0, MAX_BANDS as f64, bands.len() as f64);
        }
        if !(reading_s > 0.0 && reading_s.is_finite()) {
            return Param::Span.positive(reading_s);
        }
        if !(rise > 1.0 && rise.is_finite()) {
            return Param::Margin.at_least(1.0, rise);
        }
        let mut narrow = f64::INFINITY;
        for &(centre, half) in bands {
            if !(half > 0.0 && half.is_finite()) {
                return Param::Bandwidth.positive(half);
            }
            if centre.is_nan() || centre.abs() > rate / 2.0 {
                return Param::OffsetHz.range(-rate / 2.0, rate / 2.0, centre);
            }
            narrow = narrow.min(half);
        }
        // Bins of at most 0.8 of the narrowest half width: a band holds its centre bin and one each side at least.
        let n = ((rate / (0.8 * narrow)).ceil() as usize).next_power_of_two().clamp(16, 4096);
        let frames = ((reading_s * rate / n as f64).round() as usize).max(1);
        let fft = WindowedFft::new(n, n, Window::Hann)?;
        let bin_hz = rate / n as f64;
        let mut bins = Vec::new();
        let mut list = Vec::with_capacity(bands.len());
        for &(centre, half) in bands {
            let first = bins.len();
            let lo = ((centre - half) / bin_hz - 1e-9).ceil() as i64;
            let hi = ((centre + half) / bin_hz + 1e-9).floor() as i64;
            for k in lo..=hi.max(lo) {
                bins.push(k.rem_euclid(n as i64) as usize);
            }
            list.push((first, bins.len() - first));
        }
        // A band of `c` bins holds `c / n` of the power of white noise: the reading is the mean power per sample in the band.
        let w2: f64 = fft.window().iter().map(|&w| f64::from(w) * f64::from(w)).sum();
        Ok(BandGate {
            n,
            fft,
            carry: Vec::with_capacity(n),
            frames,
            filled: 0,
            acc: vec![0.0; list.len()],
            power: vec![0.0; list.len()],
            scale: (1.0 / (frames as f64 * n as f64 * w2)) as f32,
            history: vec![0.0; list.len() * HISTORY],
            noise: vec![0.0; list.len()],
            scratch: vec![0.0; HISTORY],
            readings: 0,
            t: 0,
            rise: rise as f32,
            bands: list,
            bins,
        })
    }

    /// The input samples of one reading.
    pub fn reading(&self) -> usize {
        self.frames * self.n
    }

    /// The points of one frame.
    pub fn frame(&self) -> usize {
        self.n
    }

    /// The number of bands.
    pub fn len(&self) -> usize {
        self.bands.len()
    }

    /// Whether the gate has no band (never).
    pub fn is_empty(&self) -> bool {
        self.bands.is_empty()
    }

    /// The noise of `band` as last taken (mean power per sample inside the band); `None` before the first take.
    pub fn noise(&self, band: usize) -> Option<f32> {
        (self.readings >= FIRST as u64).then(|| self.noise.get(band).copied()).flatten()
    }

    /// Forgets the input and the noise (the sample count starts again from 0).
    pub fn reset(&mut self) {
        self.carry.clear();
        self.filled = 0;
        self.acc.fill(0.0);
        self.noise.fill(0.0);
        self.readings = 0;
        self.t = 0;
    }

    /// Feeds input. For each reading that ends in it, calls `on_reading` with the index of the reading's first sample, the
    /// active bands (bit `b` for band `b`), the power of each band (mean power per sample inside the band) and the noise of
    /// each band (0 before the first take). Allocates nothing.
    pub fn process(&mut self, x: &[Complex32], mut on_reading: impl FnMut(u64, u64, &[f32], &[f32])) {
        let n = self.n;
        let mut rest = x;
        if !self.carry.is_empty() {
            let take = (n - self.carry.len()).min(rest.len());
            self.carry.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.carry.len() < n {
                return;
            }
            let carry = std::mem::take(&mut self.carry);
            self.take_frame(&carry, &mut on_reading);
            self.carry = carry;
            self.carry.clear();
        }
        let mut frames = rest.chunks_exact(n);
        for f in &mut frames {
            self.take_frame(f, &mut on_reading);
        }
        self.carry.extend_from_slice(frames.remainder());
    }

    fn take_frame(&mut self, f: &[Complex32], on_reading: &mut impl FnMut(u64, u64, &[f32], &[f32])) {
        let p = self.fft.run_power(f);
        for (a, &(first, count)) in self.acc.iter_mut().zip(&self.bands) {
            *a += self.bins[first..first + count].iter().map(|&k| p[k]).sum::<f32>();
        }
        self.filled += 1;
        if self.filled < self.frames {
            return;
        }
        self.filled = 0;
        let slot = (self.readings % HISTORY as u64) as usize;
        for (b, a) in self.acc.iter_mut().enumerate() {
            self.power[b] = *a * self.scale;
            self.history[b * HISTORY + slot] = self.power[b];
            *a = 0.0;
        }
        self.readings += 1;
        let r = self.readings as usize;
        if self.readings == FIRST as u64 || (self.readings > FIRST as u64 && r.is_multiple_of(NOISE_EVERY)) {
            let held = r.min(HISTORY);
            for (b, noise) in self.noise.iter_mut().enumerate() {
                let s = &mut self.scratch[..held];
                s.copy_from_slice(&self.history[b * HISTORY..b * HISTORY + held]);
                let (_, q, _) = s.select_nth_unstable_by(held / 4, f32::total_cmp);
                *noise = *q;
            }
        }
        let mut active = 0u64;
        if self.readings < FIRST as u64 {
            active = u64::MAX >> (64 - self.bands.len());
        } else {
            for (b, (&p, &noise)) in self.power.iter().zip(&self.noise).enumerate() {
                if p > self.rise * noise {
                    active |= 1 << b;
                }
            }
        }
        on_reading(self.t, active, &self.power, &self.noise);
        self.t += (self.frames * self.n) as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    fn noise(n: usize, sigma: f64, seed: u64) -> Vec<Complex32> {
        let mut r = Rng(seed);
        (0..n)
            .map(|_| Complex32::new((sigma * r.gauss()) as f32, (sigma * r.gauss()) as f32))
            .collect()
    }

    /// Noise of power 2 sigma^2 with a tone burst of amplitude `amp` at `f` Hz over `from..to`.
    fn scene(rate: f64, n: usize, f: f64, amp: f64, from: usize, to: usize) -> Vec<Complex32> {
        let mut x = noise(n, 0.05, 9);
        let tone = ctone(n, f / rate, amp);
        for i in from..to {
            x[i] += tone[i];
        }
        x
    }

    #[test]
    fn a_burst_makes_its_band_active_and_no_other() {
        let rate = 20e6;
        let bands: Vec<(f64, f64)> = (-4..=4).map(|k| (f64::from(k) * 2e6, 0.5e6)).collect();
        let mut g = BandGate::new(rate, &bands, 32e-6, 2.5).unwrap();
        assert_eq!((g.frame(), g.reading(), g.len()), (64, 640, 9));
        // A burst of 100 µs, 6 dB above the noise inside its band of 1 MHz (noise there: 0.005 / 20), 200 kHz off band 6.
        let amp = (4.0 * 0.005 / 20.0f64).sqrt();
        let (from, to) = (100_000, 102_000);
        let x = scene(rate, 200_000, 4.2e6, amp, from, to);
        let mut seen = Vec::new();
        for piece in x.chunks(4099) {
            g.process(piece, |t, active, power, noise| {
                assert_eq!((power.len(), noise.len()), (9, 9));
                seen.push((t, active));
            });
        }
        assert_eq!(seen.len(), 200_000 / 640);
        let reading = g.reading() as u64;
        for (i, &(t, active)) in seen.iter().enumerate() {
            assert_eq!(t, i as u64 * reading);
            if i < FIRST - 1 {
                assert_eq!(active, 0x1FF, "{i}");
            } else if t >= from as u64 && t + reading <= to as u64 {
                assert_eq!(active, 1 << 6, "{i}");
            } else if t + reading <= from as u64 || t >= to as u64 {
                assert_eq!(active, 0, "{i}");
            }
        }
        // The noise of a band: its share of the input's noise (3 or 4 bins of 64 here), the quartile a little under.
        for b in 0..9 {
            let got = f64::from(g.noise(b).unwrap());
            assert!(got > 0.7 * 0.005 * 3.0 / 64.0 && got < 1.05 * 0.005 * 4.0 / 64.0, "{b}: {got}");
        }
    }

    #[test]
    fn noise_alone_is_active_in_almost_no_reading() {
        let mut g = BandGate::new(8e6, &[(-2e6, 0.5e6), (0.0, 0.5e6), (2e6, 0.5e6)], 32e-6, 2.5).unwrap();
        let x = noise(2_000_000, 0.1, 3);
        let (mut n, mut active_n) = (0, 0);
        g.process(&x, |_, active, _, _| {
            n += 1;
            if n >= FIRST && active != 0 {
                active_n += 1;
            }
        });
        assert_eq!(n, 2_000_000 / 256);
        assert!(active_n <= 2, "{active_n}");
    }

    #[test]
    fn pieces_of_any_length_give_the_same_readings() {
        let x = scene(12.5e6, 60_000, -2e6, 0.05, 30_000, 31_000);
        let run = |piece: usize| {
            let mut g = BandGate::new(12.5e6, &[(-2e6, 0.5e6), (1e6, 1e6)], 32e-6, 2.0).unwrap();
            let mut out = Vec::new();
            for p in x.chunks(piece) {
                g.process(p, |t, a, power, noise| out.push((t, a, power.to_vec(), noise.to_vec())));
            }
            out
        };
        let whole = run(60_000);
        assert!(whole.len() > 100);
        for piece in [1, 7, 31, 32, 1000] {
            assert_eq!(run(piece), whole, "{piece}");
        }
        let mut g = BandGate::new(12.5e6, &[(0.0, 1e6)], 32e-6, 2.0).unwrap();
        g.process(&x, |_, _, _, _| {});
        g.reset();
        let mut first = None;
        g.process(&x, |t, _, _, _| {
            first.get_or_insert(t);
        });
        assert_eq!(first, Some(0));
    }

    #[test]
    fn bad_parameters_are_errors() {
        assert!(BandGate::new(0.0, &[(0.0, 1e5)], 1e-5, 2.0).is_err());
        assert!(BandGate::new(1e6, &[], 1e-5, 2.0).is_err());
        assert!(BandGate::new(1e6, &[(0.0, 1e5); 65], 1e-5, 2.0).is_err());
        assert!(BandGate::new(1e6, &[(0.6e6, 1e5)], 1e-5, 2.0).is_err());
        assert!(BandGate::new(1e6, &[(0.0, 0.0)], 1e-5, 2.0).is_err());
        assert!(BandGate::new(1e6, &[(0.0, 1e5)], 0.0, 2.0).is_err());
        assert!(BandGate::new(1e6, &[(0.0, 1e5)], 1e-5, 1.0).is_err());
    }
}
