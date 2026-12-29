//! The control side of an RSPduo: the copies of the four port bytes, the settings in force, and the write sequences
//! of the set-up, the start, every change, the stop and the power-down, sent through a [`Wire`].

use crate::error::SdrplayError;
use crate::proto::{
    self, band_of, calibration, clock_fixed_fields, clock_words, dc_word, format, gain_word, lna_table, lo1_code,
    low_if_fits, mode_word, path_bits, synth_words, Band, Dc, IfMode, Mode, Path, Shape, CLOCK_FIRST_FLAG,
    REQ_PORT_A, REQ_PORT_B, REQ_REGISTER, REQ_RESTART, REQ_START, REQ_STOP, PORT_INDEX,
};

/// Where the sequences go: the control requests of the device and the queued reads of its stream.
pub trait Wire {
    /// A vendor OUT request without data.
    ///
    /// # Errors
    ///
    /// The error of the transfer.
    fn out(&mut self, request: u8, value: u16, index: u16) -> Result<(), SdrplayError>;
    /// A vendor OUT request with `data`.
    ///
    /// # Errors
    ///
    /// The error of the transfer.
    fn out_data(&mut self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<(), SdrplayError>;
    /// The tuner reading (request 0x42): a, b, c, d.
    ///
    /// # Errors
    ///
    /// The error of the transfer, or a short reply.
    fn read_tuner(&mut self) -> Result<[u8; 4], SdrplayError>;
    /// Selects alternate setting `alt` of interface 0.
    ///
    /// # Errors
    ///
    /// The error of the transfer.
    fn alt(&mut self, alt: u8) -> Result<(), SdrplayError>;
    /// Waits for the end of a stream after a stop request, then cancels the queued reads and waits for them.
    ///
    /// # Errors
    ///
    /// The error of the cancel.
    fn cancel_reads(&mut self) -> Result<(), SdrplayError>;
    /// Clears the halt of the stream endpoint and queues the reads for packets of `shape`.
    ///
    /// # Errors
    ///
    /// The error of the clear or of the queue.
    fn queue_reads(&mut self, shape: Shape) -> Result<(), SdrplayError>;
}

/// A setting value that the specification does not give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A frequency outside 1 kHz to 2000 MHz.
    Frequency,
    /// A rate outside 2 to 10 MS/s, one that the IF mode does not take, or a rate change in dual mode.
    Rate,
    /// An IF mode change while the device is set up, or a combination of IF mode and bandwidth that the specification does not give.
    IfMode,
    /// A bandwidth that is not one of the eight.
    Bandwidth,
    /// An LNA state outside the table of the band.
    LnaState,
    /// An IF gain reduction above 59 dB.
    Gain,
    /// The high-impedance port on tuner 2.
    HiZ,
    /// The bias tee with tuner 1 alone: it is on the port of tuner 2.
    BiasTee,
    /// The clock output with tuner 2 or in dual mode.
    ClockOut,
    /// The AM notch on tuner 2.
    AmNotch,
    /// A DC calibration value outside its range, or a change of it in dual mode.
    Dc,
    /// A synchronous period above 0x7fffff, or synchronous mode in dual mode.
    Sync,
    /// A change of the tuner mode while set up, or two tuners that do not share their band settings at set-up.
    Mode,
}

impl Refusal {
    /// The refusal as a phrase.
    pub fn text(self) -> &'static str {
        match self {
            Refusal::Frequency => "a frequency outside 1 kHz to 2000 MHz",
            Refusal::Rate => "a rate the mode does not take",
            Refusal::IfMode => "this IF mode with this rate and bandwidth",
            Refusal::Bandwidth => "a bandwidth that is not one of the eight",
            Refusal::LnaState => "an LNA state the band does not have",
            Refusal::Gain => "an IF gain reduction above 59 dB",
            Refusal::HiZ => "the Hi-Z port on tuner B",
            Refusal::BiasTee => "the bias tee with tuner A: it is on the port of tuner B",
            Refusal::ClockOut => "the clock output with this tuner",
            Refusal::AmNotch => "the AM notch on tuner B",
            Refusal::Dc => "this DC calibration value",
            Refusal::Sync => "this synchronous update period",
            Refusal::Mode => "a change of the tuner mode without a new set-up",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text())
    }
}

/// The settings of one tuner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TunerSettings {
    /// The asked frequency in Hz.
    pub freq_hz: u64,
    /// The high-impedance port (tuner 1, below 60 MHz).
    pub hi_z: bool,
    /// The IF bandwidth in Hz, one of [`proto::BANDWIDTHS_HZ`].
    pub bandwidth_hz: u32,
    /// The LNA state.
    pub lna_state: u8,
    /// The IF gain reduction in dB, 0 to 59.
    pub gr: u8,
    /// The broadcast FM notch.
    pub fm_notch: bool,
    /// The DAB notch.
    pub dab_notch: bool,
    /// The AM notch (tuner 1).
    pub am_notch: bool,
}

impl Default for TunerSettings {
    /// 100 MHz, 50 ohm port, 1.536 MHz, LNA state 0, 40 dB, no notch.
    fn default() -> Self {
        TunerSettings {
            freq_hz: 100_000_000,
            hi_z: false,
            bandwidth_hz: 1_536_000,
            lna_state: 0,
            gr: 40,
            fm_notch: false,
            dab_notch: false,
            am_notch: false,
        }
    }
}

/// The settings of a session.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The tuner mode.
    pub mode: Mode,
    /// The IF mode.
    pub if_mode: IfMode,
    /// The device rate in S/s.
    pub rate_hz: f64,
    /// The frequency correction in ppm.
    pub ppm: f64,
    /// Tuner 1, then tuner 2.
    pub tuners: [TunerSettings; 2],
    /// The DC calibration.
    pub dc: Dc,
    /// The bias tee on the port of tuner 2.
    pub bias_tee: bool,
    /// The clock output connector.
    pub clock_out: bool,
    /// The synchronous update period in samples; 0 is off.
    pub sync_period: u32,
}

impl Default for Settings {
    /// Tuner 1 alone, zero IF, 2 MS/s, no correction, the default tuner settings.
    fn default() -> Self {
        Settings {
            mode: Mode::Tuner1,
            if_mode: IfMode::Zero,
            rate_hz: 2e6,
            ppm: 0.0,
            tuners: [TunerSettings::default(); 2],
            dc: Dc::default(),
            bias_tee: false,
            clock_out: false,
            sync_period: 0,
        }
    }
}

impl Settings {
    /// The tuners in use: 0 is tuner 1, 1 is tuner 2.
    pub fn active(&self) -> &'static [usize] {
        match self.mode {
            Mode::Tuner1 => &[0],
            Mode::Tuner2 => &[1],
            Mode::Dual => &[0, 1],
        }
    }

    /// Checks every value against what the specification gives.
    ///
    /// # Errors
    ///
    /// The first [`Refusal`].
    pub fn validate(&self) -> Result<(), Refusal> {
        let dual = self.mode == Mode::Dual;
        let (_, shape) = format(self.mode, self.if_mode, self.rate_hz).ok_or(Refusal::Rate)?;
        let _ = shape;
        for &t in self.active() {
            let ts = &self.tuners[t];
            let band = band_of(ts.freq_hz).ok_or(Refusal::Frequency)?;
            if proto::bandwidth_code(ts.bandwidth_hz).is_none() {
                return Err(Refusal::Bandwidth);
            }
            if !low_if_fits(self.if_mode, self.rate_hz, ts.bandwidth_hz, dual) {
                return Err(Refusal::IfMode);
            }
            if t == 1 && ts.hi_z {
                return Err(Refusal::HiZ);
            }
            if t == 1 && ts.am_notch {
                return Err(Refusal::AmNotch);
            }
            if usize::from(ts.lna_state) >= lna_table(band.path, hi_z_of(t, ts, band)).len() {
                return Err(Refusal::LnaState);
            }
            if ts.gr > proto::MAX_GR {
                return Err(Refusal::Gain);
            }
        }
        if self.bias_tee && self.mode == Mode::Tuner1 {
            return Err(Refusal::BiasTee);
        }
        if self.clock_out && self.mode != Mode::Tuner1 {
            return Err(Refusal::ClockOut);
        }
        let dc = self.dc;
        if dc.mode > 5 || !(1..=63).contains(&dc.track) || !(1..=2048).contains(&dc.refresh) {
            return Err(Refusal::Dc);
        }
        if self.sync_period > 0x7f_ffff || (dual && self.sync_period > 0) {
            return Err(Refusal::Sync);
        }
        Ok(())
    }
}

/// The high-impedance port is in use for tuner `t` with `ts` in `band`.
fn hi_z_of(t: usize, ts: &TunerSettings, band: &Band) -> bool {
    t == 0 && ts.hi_z && band.path == Path::Am
}

const A12: usize = 0;
const A13: usize = 1;
const B12: usize = 2;
const B13: usize = 3;

/// The control state of one device.
#[derive(Clone, Debug)]
pub struct Control {
    s: Settings,
    ports: [u8; 4],
    first_flag: bool,
    sync: bool,
    lo1: [u32; 2],
    band_known: [bool; 2],
    format: u32,
    shape: Shape,
    set_up: bool,
    streaming: bool,
}

impl Control {
    /// A device to set up with `settings`.
    ///
    /// # Errors
    ///
    /// [`SdrplayError::Refused`] for a value that the specification does not give, and for two tuners that do not share
    /// their frequency, bandwidth and port at set-up.
    pub fn new(settings: Settings) -> Result<Control, SdrplayError> {
        settings.validate().map_err(SdrplayError::Refused)?;
        if settings.mode == Mode::Dual {
            let [a, b] = settings.tuners;
            if (a.freq_hz, a.bandwidth_hz, a.hi_z) != (b.freq_hz, b.bandwidth_hz, b.hi_z) {
                return Err(SdrplayError::Refused(Refusal::Mode));
            }
        }
        let (format, shape) = format(settings.mode, settings.if_mode, settings.rate_hz)
            .ok_or(SdrplayError::Refused(Refusal::Rate))?;
        Ok(Control {
            s: settings,
            ports: [0xff; 4],
            first_flag: false,
            sync: false,
            lo1: [0; 2],
            band_known: [false; 2],
            format,
            shape,
            set_up: false,
            streaming: false,
        })
    }

    /// The settings in force.
    pub fn settings(&self) -> &Settings {
        &self.s
    }

    /// The copies of A12, A13, B12 and B13.
    pub fn ports(&self) -> [u8; 4] {
        self.ports
    }

    /// The shape of the stream in force.
    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// The set-up was sent.
    pub fn is_set_up(&self) -> bool {
        self.set_up
    }

    /// The stream was started and not stopped.
    pub fn is_streaming(&self) -> bool {
        self.streaming
    }

    fn reg(w: &mut dyn Wire, reg: u8, word: u32) -> Result<(), SdrplayError> {
        let (v, i) = proto::register(reg, word);
        w.out(REQ_REGISTER, v, i)
    }

    /// A tuner word that takes effect at once.
    fn tuner_word(w: &mut dyn Wire, word: u32) -> Result<(), SdrplayError> {
        Self::reg(w, proto::REG_TUNER, word)
    }

    /// A gain or synthesiser word: at the next synchronous boundary in synchronous mode.
    fn synced_word(&self, w: &mut dyn Wire, word: u32) -> Result<(), SdrplayError> {
        let reg = if self.sync { proto::REG_TUNER_SYNC } else { proto::REG_TUNER };
        Self::reg(w, reg, word)
    }

    /// Writes the copy of port byte `p` (A12, A13, B12 or B13).
    fn put(&self, w: &mut dyn Wire, p: usize) -> Result<(), SdrplayError> {
        let (req, reg) = match p {
            A12 => (REQ_PORT_A, 0x12),
            A13 => (REQ_PORT_A, 0x13),
            B12 => (REQ_PORT_B, 0x12),
            _ => (REQ_PORT_B, 0x13),
        };
        w.out(req, proto::port(reg, self.ports[p]), PORT_INDEX)
    }

    /// Sets bit `bit` of port copy `p` to `one` and writes the byte.
    fn put_bit(&mut self, w: &mut dyn Wire, p: usize, bit: u8, one: bool) -> Result<(), SdrplayError> {
        self.set_bit(p, bit, one);
        self.put(w, p)
    }

    fn set_bit(&mut self, p: usize, bit: u8, one: bool) {
        if one {
            self.ports[p] |= 1 << bit;
        } else {
            self.ports[p] &= !(1 << bit);
        }
    }

    fn band(&self, t: usize) -> &'static Band {
        band_of(self.s.tuners[t].freq_hz).unwrap_or(&proto::BANDS[6])
    }

    fn hi_z(&self, t: usize) -> bool {
        hi_z_of(t, &self.s.tuners[t], self.band(t))
    }

    fn if_offset(&self) -> u64 {
        self.s.if_mode.offset_hz(self.s.mode == Mode::Dual)
    }

    fn synth(&self, t: usize, lo1: u32) -> (u32, u32) {
        let ts = &self.s.tuners[t];
        synth_words(ts.freq_hz, self.band(t), lo1, self.if_offset(), self.s.ppm)
    }

    /// Sends word 3 and word 2 of tuner `t`.
    fn tune_words(&self, w: &mut dyn Wire, t: usize) -> Result<(), SdrplayError> {
        let (w3, w2) = self.synth(t, self.lo1[t]);
        self.synced_word(w, w3)?;
        self.synced_word(w, w2)
    }

    fn mode_word(&self, t: usize, lo1: u32) -> u32 {
        let ts = &self.s.tuners[t];
        let band = self.band(t);
        let bw = proto::bandwidth_code(ts.bandwidth_hz).unwrap_or(3);
        mode_word(lo1_code(lo1), bw, self.s.if_mode.code(), path_bits(band, self.hi_z(t)))
    }

    /// The band write of tuner `t`: mode word, the four ports, word 3, word 2, then the two reset words (only with
    /// `resets`) at a first oscillator of 120 MHz, or the calibration at 144 or 168 MHz.
    fn band_write(&mut self, w: &mut dyn Wire, t: usize, resets: bool) -> Result<(), SdrplayError> {
        let band = self.band(t);
        let lo1 = band.lo1_mhz;
        self.lo1[t] = lo1;
        self.band_known[t] = false;
        Self::tuner_word(w, self.mode_word(t, 120))?;
        if t == 0 {
            self.ports[A12] = (self.ports[A12] & !0x1f) | band.filter;
            let below_2mhz = self.s.tuners[0].freq_hz < 2_000_000;
            self.set_bit(B12, 0, !below_2mhz);
        } else {
            self.ports[A13] = (self.ports[A13] & !0x3e) | (band.filter << 1);
        }
        for p in [A12, A13, B12, B13] {
            self.put(w, p)?;
        }
        self.tune_words(w, t)?;
        if lo1 == 144 || lo1 == 168 {
            Self::tuner_word(w, 0x00001c)?;
            Self::tuner_word(w, 0x000000)?;
            let reply = w.read_tuner()?;
            let (d, e) = calibration(reply).ok_or(SdrplayError::Calibration(reply))?;
            Self::tuner_word(w, self.mode_word(t, lo1))?;
            self.tune_words(w, t)?;
            Self::tuner_word(w, d)?;
            Self::tuner_word(w, e)?;
        } else if resets {
            Self::tuner_word(w, 0x00000d)?;
            Self::tuner_word(w, 0x00000e)?;
        }
        self.band_known[t] = true;
        Ok(())
    }

    /// The gain write of tuner `t`: gain word, then B12, A12, B13 (tuner 1) or B13, A13, B13 (tuner 2).
    fn gain_write(&mut self, w: &mut dyn Wire, t: usize) -> Result<(), SdrplayError> {
        let ts = self.s.tuners[t];
        let band = self.band(t);
        let table = lna_table(band.path, self.hi_z(t));
        let st = table
            .get(usize::from(ts.lna_state))
            .copied()
            .ok_or(SdrplayError::Refused(Refusal::LnaState))?;
        self.synced_word(w, gain_word(ts.gr, st.bits, self.s.dc))?;
        let am = band.path == Path::Am;
        let amp_on = st.amp || (self.s.mode == Mode::Dual && !am);
        let code = band.filter + if !am && !st.amp { 0x02 } else { 0x00 };
        if t == 0 {
            self.put_bit(w, B12, 5, !amp_on)?;
            self.ports[A12] = (self.ports[A12] & !0x1f) | code;
            self.put(w, A12)?;
            self.ports[B13] = (self.ports[B13] & !0x1c) | proto::atten_bits_t1(st.step);
            self.put(w, B13)
        } else {
            self.put_bit(w, B13, 0, !amp_on)?;
            self.ports[A13] = (self.ports[A13] & !0x3e) | (code << 1);
            self.put(w, A13)?;
            self.ports[B13] = (self.ports[B13] & !0xe0) | proto::atten_bits_t2(st.step);
            self.put(w, B13)
        }
    }

    /// In dual mode, points the selector of A13 at tuner `t`, writing A13 only when the selector changes.
    fn select(&mut self, w: &mut dyn Wire, t: usize) -> Result<(), SdrplayError> {
        if self.s.mode != Mode::Dual {
            return Ok(());
        }
        let sel = if t == 0 { 0x40 } else { 0xc0 };
        if self.ports[A13] & 0xc0 != sel {
            self.ports[A13] = (self.ports[A13] & 0x3f) | sel;
            self.put(w, A13)?;
        }
        Ok(())
    }

    fn clock(&self, w: &mut dyn Wire) -> Result<(), SdrplayError> {
        let (fraction, clock) = clock_words(self.s.rate_hz, self.s.ppm);
        let flag = if self.first_flag { CLOCK_FIRST_FLAG } else { 0 };
        Self::reg(w, proto::REG_FRACTION, fraction)?;
        Self::reg(w, proto::REG_CLOCK, clock | flag)
    }

    /// The first set-up, on alternate setting `alt`, then every setting that the set-up does not carry (notches,
    /// bias tee, clock output, synchronous mode).
    ///
    /// # Errors
    ///
    /// The error of a transfer, or [`SdrplayError::Calibration`].
    pub fn setup(&mut self, w: &mut dyn Wire, alt: u8) -> Result<(), SdrplayError> {
        let wanted = self.s.clone();
        let mut base = wanted.clone();
        base.bias_tee = false;
        base.clock_out = false;
        base.sync_period = 0;
        for ts in &mut base.tuners {
            ts.fm_notch = false;
            ts.dab_notch = false;
            ts.am_notch = false;
        }
        self.s = base;
        self.sync = false;
        let selector = match self.s.mode {
            Mode::Tuner1 => 0x7f,
            Mode::Tuner2 => 0xff,
            Mode::Dual => 0xbf,
        };
        Self::reg(w, 0x08, 0x00ea80)?;
        w.out(REQ_PORT_A, proto::port(0x12, 0x9f), PORT_INDEX)?;
        w.out(REQ_PORT_A, proto::port(0x13, 0xff), PORT_INDEX)?;
        w.out(REQ_PORT_A, proto::port(0x13, selector), PORT_INDEX)?;
        w.out(REQ_PORT_A, proto::port(0x00, 0x00), PORT_INDEX)?;
        w.out(REQ_PORT_A, proto::port(0x01, 0x00), PORT_INDEX)?;
        w.out(REQ_PORT_B, proto::port(0x12, 0xff), PORT_INDEX)?;
        w.out(REQ_PORT_B, proto::port(0x13, 0xff), PORT_INDEX)?;
        w.out(REQ_PORT_B, proto::port(0x00, 0x00), PORT_INDEX)?;
        w.out(REQ_PORT_B, proto::port(0x01, 0x00), PORT_INDEX)?;
        self.ports = match self.s.mode {
            Mode::Tuner1 => [0xa0, 0x7f, 0xff, 0xff],
            Mode::Tuner2 => [0x3f, 0xc0, 0xff, 0xff],
            Mode::Dual => [0xa0, 0x80, 0xff, 0xff],
        };
        w.alt(alt)?;
        self.set_up = true;
        Self::reg(w, 0x05, 0x00000c)?;
        Self::tuner_word(w, 0x00000e)?;
        Self::reg(w, 0x00, 0x000200)?;
        Self::reg(w, 0x02, 0x004801)?;
        Self::tuner_word(w, 0x28bb85)?;
        Self::reg(w, proto::REG_FORMAT, self.format)?;
        Self::tuner_word(w, dc_word(self.s.dc))?;
        match self.s.mode {
            Mode::Tuner1 => {
                self.band_write(w, 0, true)?;
                self.gain_write(w, 0)?;
            }
            Mode::Tuner2 => {
                self.band_write(w, 1, true)?;
                self.gain_write(w, 1)?;
            }
            Mode::Dual => {
                let f2 = self.band(1).filter;
                self.ports[A13] = (self.ports[A13] & !0x3e) | (f2 << 1);
                self.band_write(w, 0, true)?;
                self.lo1[1] = self.lo1[0];
                self.band_known[1] = true;
                self.select(w, 0)?;
                self.gain_write(w, 0)?;
                self.select(w, 1)?;
                self.gain_write(w, 1)?;
            }
        }
        self.first_flag = true;
        self.clock(w)?;
        self.apply(w, &wanted)
    }

    /// The start of the stream: queue the reads, then twice stop, wait, cancel, queue again and start.
    ///
    /// # Errors
    ///
    /// The error of a transfer.
    pub fn start(&mut self, w: &mut dyn Wire) -> Result<(), SdrplayError> {
        w.queue_reads(self.shape)?;
        for _ in 0..2 {
            w.out(REQ_STOP, 0, 0)?;
            w.cancel_reads()?;
            w.queue_reads(self.shape)?;
            w.out(REQ_START, 0, 0)?;
        }
        self.streaming = true;
        Ok(())
    }

    /// The stop of the stream: stop request, wait, cancel the reads.
    ///
    /// # Errors
    ///
    /// The error of a transfer.
    pub fn stop(&mut self, w: &mut dyn Wire) -> Result<(), SdrplayError> {
        self.streaming = false;
        w.out(REQ_STOP, 0, 0)?;
        w.cancel_reads()
    }

    /// Releases the outputs and sends the power-down list, ending at the idle alternate setting. The reply of the
    /// tuner reading in the list is not looked at.
    ///
    /// # Errors
    ///
    /// The error of a transfer.
    pub fn power_down(&mut self, w: &mut dyn Wire) -> Result<(), SdrplayError> {
        if self.s.clock_out {
            self.put_bit(w, A12, 5, true)?;
        }
        self.put_bit(w, B12, 1, true)?;
        if self.s.mode == Mode::Dual {
            self.ports[A13] = (self.ports[A13] & 0x3f) | 0x80;
            self.put(w, A13)?;
        }
        if self.s.mode == Mode::Tuner2 {
            self.ports[B13] |= 0x03;
            self.put(w, B13)?;
        } else {
            self.ports[B12] = 0xff;
            self.put(w, B12)?;
        }
        for word in [0x073000, 0x014001, 0x201982, 0x000003, 0x000004, 0x289c05, 0x200016] {
            Self::tuner_word(w, word)?;
        }
        w.out(REQ_PORT_A, proto::port(0x00, 0xdf), PORT_INDEX)?;
        w.out(REQ_PORT_A, proto::port(0x01, 0xff), PORT_INDEX)?;
        w.out(REQ_PORT_B, proto::port(0x00, 0xff), PORT_INDEX)?;
        w.out(REQ_PORT_B, proto::port(0x01, 0xff), PORT_INDEX)?;
        Self::tuner_word(w, 0x00001c)?;
        Self::tuner_word(w, 0x000000)?;
        let _ = w.read_tuner()?;
        for word in [0x00000d, 0x00000e, 0x063000, 0x00800e] {
            Self::tuner_word(w, word)?;
        }
        Self::reg(w, proto::REG_CLOCK, 0x091300)?;
        Self::reg(w, 0x05, 0x000004)?;
        w.alt(proto::ALT_IDLE)?;
        self.set_up = false;
        self.streaming = false;
        Ok(())
    }

    /// Sets the rate to `rate_hz` and sends it, also when it does not change. A change of the format word, of D or
    /// of G stops the stream around the writes and ends with the gain write of the tuner; other changes are live.
    /// The first set-up flag goes off.
    ///
    /// # Errors
    ///
    /// [`SdrplayError::Refused`] in dual mode or for a rate the mode does not take, else the error of a transfer.
    pub fn set_rate(&mut self, w: &mut dyn Wire, rate_hz: f64) -> Result<(), SdrplayError> {
        let mut next = self.s.clone();
        next.rate_hz = rate_hz;
        next.validate().map_err(SdrplayError::Refused)?;
        if self.s.mode == Mode::Dual {
            return Err(SdrplayError::Refused(Refusal::Rate));
        }
        let (fmt, shape) = format(next.mode, next.if_mode, rate_hz).ok_or(SdrplayError::Refused(Refusal::Rate))?;
        let (_, old_clock) = clock_words(self.s.rate_hz, self.s.ppm);
        let (fraction, clock) = clock_words(rate_hz, self.s.ppm);
        let stop = fmt != self.format || clock_fixed_fields(clock) != clock_fixed_fields(old_clock);
        self.s.rate_hz = rate_hz;
        self.first_flag = false;
        if !self.set_up {
            self.format = fmt;
            self.shape = shape;
            return Ok(());
        }
        if stop {
            let streaming = self.streaming;
            if streaming {
                w.out(REQ_STOP, 0, 0)?;
                w.cancel_reads()?;
            }
            Self::reg(w, proto::REG_CLOCK, 0x011300)?;
            Self::reg(w, proto::REG_FORMAT, fmt)?;
            Self::reg(w, proto::REG_FRACTION, fraction)?;
            Self::reg(w, proto::REG_CLOCK, clock)?;
            self.format = fmt;
            self.shape = shape;
            if streaming {
                w.queue_reads(shape)?;
                w.out(REQ_START, 0, 0)?;
            }
            let t = self.s.active()[0];
            self.gain_write(w, t)
        } else {
            self.format = fmt;
            self.shape = shape;
            Self::reg(w, proto::REG_FRACTION, fraction)?;
            Self::reg(w, proto::REG_CLOCK, clock)
        }
    }

    /// Changes the settings in force to `new` and sends what changed. Before the set-up it only stores them.
    ///
    /// # Errors
    ///
    /// [`SdrplayError::Refused`] before any write for a value the device does not take, for a change of the tuner
    /// mode or the IF mode, and for a change in dual mode that has no known sequence; else the error of a transfer.
    pub fn apply(&mut self, w: &mut dyn Wire, new: &Settings) -> Result<(), SdrplayError> {
        new.validate().map_err(SdrplayError::Refused)?;
        if !self.set_up {
            let fresh = Control::new(new.clone())?;
            *self = fresh;
            return Ok(());
        }
        let old = self.s.clone();
        let refuse = |r| Err(SdrplayError::Refused(r));
        if new.mode != old.mode {
            return refuse(Refusal::Mode);
        }
        if new.if_mode != old.if_mode {
            return refuse(Refusal::IfMode);
        }
        if new.mode == Mode::Dual {
            if new.rate_hz != old.rate_hz {
                return refuse(Refusal::Rate);
            }
            if new.dc != old.dc {
                return refuse(Refusal::Dc);
            }
        }
        let ppm_changed = new.ppm != old.ppm;
        self.s.ppm = new.ppm;
        if new.sync_period != old.sync_period {
            self.s.sync_period = new.sync_period;
            if new.sync_period > 0 {
                Self::reg(w, 0x12, 0x800000 + new.sync_period)?;
                Self::reg(w, 0x13, 0)?;
                Self::reg(w, 0x14, 0)?;
                self.sync = true;
            } else {
                self.sync = false;
            }
        }
        let rate_changed = new.rate_hz != old.rate_hz;
        if rate_changed {
            self.set_rate(w, new.rate_hz)?;
        }
        let dc_gain = (new.dc.mode, new.dc.speed_up) != (old.dc.mode, old.dc.speed_up);
        if (new.dc.track, new.dc.refresh) != (old.dc.track, old.dc.refresh) {
            self.s.dc = new.dc;
            Self::tuner_word(w, dc_word(new.dc))?;
        }
        self.s.dc = new.dc;
        for &t in new.active() {
            self.apply_tuner(w, t, &old.tuners[t], &new.tuners[t], ppm_changed, dc_gain)?;
        }
        if ppm_changed && !rate_changed {
            self.clock(w)?;
        }
        if new.bias_tee != self.s.bias_tee {
            self.s.bias_tee = new.bias_tee;
            self.put_bit(w, B12, 1, !new.bias_tee)?;
        }
        if new.clock_out != self.s.clock_out {
            self.s.clock_out = new.clock_out;
            self.put_bit(w, A12, 5, !new.clock_out)?;
        }
        self.s = new.clone();
        Ok(())
    }

    /// Sends the changes of tuner `t` from `o` to `n`.
    fn apply_tuner(
        &mut self,
        w: &mut dyn Wire,
        t: usize,
        o: &TunerSettings,
        n: &TunerSettings,
        ppm_changed: bool,
        dc_gain: bool,
    ) -> Result<(), SdrplayError> {
        let (ob, nb) = match (band_of(o.freq_hz), band_of(n.freq_hz)) {
            (Some(a), Some(b)) => (a, b),
            _ => return Err(SdrplayError::Refused(Refusal::Frequency)),
        };
        let (oz, nz) = (hi_z_of(t, o, ob), hi_z_of(t, n, nb));
        let same_band = self.band_known[t]
            && oz == nz
            && (ob.row == nb.row
                || (ob.path == Path::Mid && nb.path == Path::Mid && ob.filter == nb.filter && ob.lo1_mhz == nb.lo1_mhz));
        let gain_changed = o.lna_state != n.lna_state || o.gr != n.gr || dc_gain;
        let band_changed = !same_band;
        let bw_changed = o.bandwidth_hz != n.bandwidth_hz;
        let notches = (o.fm_notch, o.dab_notch, o.am_notch) != (n.fm_notch, n.dab_notch, n.am_notch);
        let anything =
            band_changed || bw_changed || gain_changed || o.freq_hz != n.freq_hz || ppm_changed || notches;
        if !anything {
            return Ok(());
        }
        self.select(w, t)?;
        self.s.tuners[t] = TunerSettings {
            fm_notch: o.fm_notch,
            dab_notch: o.dab_notch,
            am_notch: o.am_notch,
            ..*n
        };
        let mut words_sent = false;
        let mut gain_sent = false;
        if band_changed {
            self.band_write(w, t, true)?;
            words_sent = true;
            // A band change inside the high-impedance port sends no gain write.
            if !(oz && nz) || gain_changed {
                self.gain_write(w, t)?;
            }
            gain_sent = true;
        } else if bw_changed {
            self.band_write(w, t, false)?;
            self.gain_write(w, t)?;
            words_sent = true;
            gain_sent = true;
        } else if o.freq_hz != n.freq_hz {
            self.tune_words(w, t)?;
            words_sent = true;
        }
        if gain_changed && !gain_sent {
            self.gain_write(w, t)?;
        }
        if ppm_changed && !words_sent {
            self.tune_words(w, t)?;
        }
        let ts = &mut self.s.tuners[t];
        let (fm, dab, am) = (n.fm_notch != ts.fm_notch, n.dab_notch != ts.dab_notch, n.am_notch != ts.am_notch);
        ts.fm_notch = n.fm_notch;
        ts.dab_notch = n.dab_notch;
        ts.am_notch = n.am_notch;
        if am {
            self.put_bit(w, B12, 3, !n.am_notch)?;
        }
        if fm {
            self.put_bit(w, B12, if t == 0 { 4 } else { 7 }, !n.fm_notch)?;
        }
        if dab {
            if t == 0 {
                self.set_bit(B12, 6, !n.dab_notch);
            } else {
                self.set_bit(B13, 1, !n.dab_notch);
            }
            self.put(w, B12)?;
            self.put(w, B13)?;
        }
        Ok(())
    }
}

/// The restart: register 0x08 = 0x000080, then the restart request. The device leaves the bus, so an error of the
/// restart request is not one.
///
/// # Errors
///
/// The error of the register write.
pub fn restart(w: &mut dyn Wire) -> Result<(), SdrplayError> {
    let (v, i) = proto::register(0x08, 0x000080);
    w.out(REQ_REGISTER, v, i)?;
    let _ = w.out(REQ_RESTART, 0x0001, 0x0000);
    Ok(())
}
