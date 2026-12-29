//! The receive set-up of the AD9361 / AD9364 on this board: the baseband PLL and the clock chain, the receive RF
//! synthesizer, the gain table and the manual gain, the receive filters and the ADC, the DC calibrations and the
//! tracking, and the enable state machine in FDD with no transmit chain.
//!
//! The register sequences follow the BSD-3-Clause no-OS driver of Analog Devices (THIRD_PARTY.md). The transmit
//! synthesizer, the transmit filters and the transmit quadrature calibration are left out; the transmit synthesizer is
//! held powered down and both transmit chains stay off.

use crate::chip_tables::{FULL_GAIN, GM_SUB_CTRL, GM_SUB_GAIN, SYNTH_FDD_80};
use crate::error::UsrpError;

/// The SPI access to the chip.
pub trait Spi {
    /// Writes `value` to register `reg`.
    ///
    /// # Errors
    ///
    /// The error of the transfer.
    fn write(&mut self, reg: u16, value: u8) -> Result<(), UsrpError>;
    /// Reads register `reg`.
    ///
    /// # Errors
    ///
    /// The error of the transfer.
    fn read(&mut self, reg: u16) -> Result<u8, UsrpError>;
    /// Waits `us` microseconds.
    fn wait_us(&mut self, us: u64);
}

/// The frequency of the clock at XTAL_N.
pub const REF_HZ: u64 = 40_000_000;
/// The reference clock of the baseband PLL: the clock at XTAL_N, not scaled.
const BBPLL_REF_HZ: u64 = REF_HZ;
/// The reference clock of the RF synthesizers: the clock at XTAL_N doubled.
const SYNTH_REF_HZ: u64 = 2 * REF_HZ;
const BBPLL_MODULUS: u64 = 2_088_960;
const RFPLL_MODULUS: u64 = 8_388_593;
const MIN_BBPLL_HZ: u64 = 714_928_500;
const MAX_BBPLL_HZ: u64 = 1_430_143_000;
const MIN_ADC_HZ: u64 = 25_000_000;
const MAX_ADC_HZ: u64 = 640_000_000;
const MAX_DAC_HZ: u64 = MAX_ADC_HZ / 2;
const MAX_BASEBAND_HZ: u64 = 61_440_000;
const MIN_VCO_HZ: u64 = 6_000_000_000;
/// The highest index of the full gain table.
pub const MAX_GAIN_INDEX: u8 = 76;
/// The polls of a calibration or lock bit before it counts as timed out.
const CAL_POLLS: u32 = 2000;

/// The register writes of the receive set-up that depend on the board.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChipConfig {
    /// The chip receive channel, 1 or 2.
    pub channel: u8,
    /// The rate at which the chip delivers samples, in S/s.
    pub master_clock: u32,
    /// The receive LO in Hz.
    pub rx_freq: u64,
    /// The index of the full gain table, 0 to 76.
    pub gain_index: u8,
    /// The RF bandwidth in Hz (twice the baseband bandwidth).
    pub bandwidth: u32,
    /// Chip register 0x004: the receive input and the transmit output select.
    pub input_select: u8,
}

/// The divider rows of the clock chain: ADC to R2, R2 to R1, R1 to CLKRF, with the first column the ADC clock per
/// sample.
const CLOCK_DIVIDERS: [[u32; 4]; 7] = [
    [12, 3, 2, 2],
    [8, 2, 2, 2],
    [6, 3, 1, 2],
    [4, 2, 2, 1],
    [3, 3, 1, 1],
    [2, 2, 1, 1],
    [1, 1, 1, 1],
];

/// The clock chain for one sample rate without the FIR filters: the baseband PLL rate, the ADC clock, the DAC clock
/// and the divider rows of the receive and the transmit side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockChain {
    /// The rate of the baseband PLL.
    pub bbpll: u64,
    /// The ADC clock.
    pub adc: u64,
    /// The DAC clock.
    pub dac: u64,
    /// The divider row of the receive side.
    pub rx_row: usize,
    /// The divider row of the transmit side.
    pub tx_row: usize,
}

impl ClockChain {
    /// The chain for `rate` S/s with the rate governor `gov` (1 is nominal): the first divider row from `gov` whose
    /// ADC clock lies within 25 to 640 MHz, then the highest baseband PLL rate that is the ADC clock times a power of
    /// 2 up to 64 and at most 1430 MHz.
    pub fn of(rate: u64, gov: usize) -> Option<ClockChain> {
        Self::search(rate, gov, true)
    }

    fn search(rate: u64, mut gov: usize, mut recurse: bool) -> Option<ClockChain> {
        if gov == 1 && rate * 8 < MIN_ADC_HZ {
            recurse = false;
            gov = 0;
        }
        if rate > MAX_BASEBAND_HZ || rate == 0 {
            return None;
        }
        let (mut rx_row, mut tx_row) = (-1i64, -1i64);
        let (mut adc, mut dac) = (0, 0);
        for (i, row) in CLOCK_DIVIDERS.iter().enumerate().skip(gov) {
            adc = rate * u64::from(row[0]);
            dac = adc;
            if (MIN_ADC_HZ..=MAX_ADC_HZ).contains(&adc) {
                let i = i as i64;
                rx_row = i;
                if adc <= MAX_DAC_HZ {
                    tx_row = i;
                } else {
                    dac = adc / 2;
                    tx_row = if i == 4 { 7 } else { i + if i == 5 { 1 } else { 2 } };
                }
                break;
            }
        }
        if !(0..=6).contains(&rx_row) || !(0..=6).contains(&tx_row) {
            return if recurse && gov < 7 {
                Self::search(rate, gov + 1, true)
            } else {
                None
            };
        }
        let mut div = 64u64;
        let mut bbpll;
        loop {
            bbpll = adc * div;
            div >>= 1;
            if !(bbpll > MAX_BBPLL_HZ && div >= 2) {
                break;
            }
        }
        let c = ClockChain {
            bbpll,
            adc,
            dac,
            rx_row: rx_row as usize,
            tx_row: tx_row as usize,
        };
        c.valid().then_some(c)
    }

    /// The receive clocks R2, R1 and CLKRF.
    pub fn rx_clocks(&self) -> [u64; 3] {
        let d = CLOCK_DIVIDERS[self.rx_row];
        let r2 = self.adc / u64::from(d[1]);
        let r1 = r2 / u64::from(d[2]);
        [r2, r1, r1 / u64::from(d[3])]
    }

    /// The transmit clocks T2, T1 and CLKTF.
    pub fn tx_clocks(&self) -> [u64; 3] {
        let d = CLOCK_DIVIDERS[self.tx_row];
        let t2 = self.dac / u64::from(d[1]);
        let t1 = t2 / u64::from(d[2]);
        [t2, t1, t1 / u64::from(d[3])]
    }

    /// The rate checks of the half-band filters and the baseband PLL.
    fn valid(&self) -> bool {
        let [r2, r1, rf] = self.rx_clocks();
        let [t2, t1, tf] = self.tx_clocks();
        (MIN_BBPLL_HZ..=MAX_BBPLL_HZ).contains(&self.bbpll)
            && r2 <= 640_000_000
            && r1 <= 320_000_000
            && rf <= 245_760_000
            && t2 <= 320_000_000
            && t1 <= 320_000_000
            && tf <= 160_000_000
            && rf <= MAX_BASEBAND_HZ
    }
}

/// The integer and fractional words of the baseband PLL for `rate` at the reference clock `parent`.
pub fn bbpll_words(rate: u64, parent: u64) -> (u8, u32) {
    let integer = rate / parent;
    let fract = ((rate % parent) * BBPLL_MODULUS + parent / 2) / parent;
    (integer as u8, fract as u32)
}

/// The rate of the baseband PLL with `words` at the reference clock `parent`.
fn bbpll_rate((integer, fract): (u8, u32), parent: u64) -> u64 {
    parent * u64::from(fract) / BBPLL_MODULUS + parent * u64::from(integer)
}

/// The synthesizer words for an LO of `freq` Hz at the reference clock `parent`: the integer word, the fractional word,
/// the VCO divider and the VCO frequency.
pub fn rfpll_words(freq: u64, parent: u64) -> (u32, u32, u8, u64) {
    let mut vco = freq;
    let mut div = -1i32;
    while vco <= MIN_VCO_HZ {
        vco <<= 1;
        div += 1;
    }
    let integer = vco / parent;
    let fract = ((vco % parent) * RFPLL_MODULUS + parent / 2) / parent;
    (integer as u32, fract as u32, div.max(0) as u8, vco)
}

/// The band of the gain tables: up to 1300 MHz, to 4000 MHz, to 6000 MHz.
pub fn gain_band(freq: u64) -> usize {
    if freq <= 1_300_000_000 {
        0
    } else if freq <= 4_000_000_000 {
        1
    } else {
        2
    }
}

fn div_round(x: u64, d: u64) -> u64 {
    (x + d / 2) / d
}

fn int_sqrt(x: u64) -> u64 {
    let mut r = (x as f64).sqrt() as u64;
    while r * r > x {
        r -= 1;
    }
    while (r + 1) * (r + 1) <= x {
        r += 1;
    }
    r
}

/// The receive state of the chip that the driver keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    /// The settings in force.
    pub cfg: ChipConfig,
    /// The gain table band loaded.
    band: Option<usize>,
    /// The baseband PLL rate in force.
    bbpll: u64,
    /// The ADC clock in force.
    adc: u64,
    /// The divider of the baseband filter tune.
    rxbbf_div: u64,
}

/// Writes `value` into the bits `mask` of `reg`, keeping the other bits.
fn writef(spi: &mut dyn Spi, reg: u16, mask: u8, value: u8) -> Result<(), UsrpError> {
    let old = spi.read(reg)?;
    let shifted = (value << mask.trailing_zeros()) & mask;
    spi.write(reg, (old & !mask) | shifted)
}

/// Polls the bits `mask` of `reg` until they read `done` (shifted down to bit 0).
fn wait_bits(
    spi: &mut dyn Spi,
    reg: u16,
    mask: u8,
    done: u8,
    wait_us: u64,
    what: &'static str,
) -> Result<(), UsrpError> {
    for i in 0..CAL_POLLS {
        if i > 0 {
            spi.wait_us(wait_us);
        }
        if (spi.read(reg)? & mask) >> mask.trailing_zeros() == done {
            return Ok(());
        }
    }
    Err(UsrpError::ChipTimeout(what))
}

/// Starts the calibrations `mask` in register 0x016 and waits until they clear.
fn run_calibration(spi: &mut dyn Spi, mask: u8, what: &'static str) -> Result<(), UsrpError> {
    spi.write(0x016, mask)?;
    wait_bits(spi, 0x016, mask, 0, 1200, what)
}

const ENSM_ALERT: u8 = 0x5;

impl Chip {
    /// Programs the chip from reset for receive with `cfg` and leaves it in the FDD state with no transmit chain on.
    ///
    /// # Errors
    ///
    /// [`UsrpError::ChipId`] for a chip that is no AD9361/AD9364, [`UsrpError::ChipTimeout`] for a calibration or lock
    /// that does not come, [`UsrpError::Refused`] for a master clock the clock chain cannot make, or a transfer error.
    pub fn init(spi: &mut dyn Spi, cfg: ChipConfig) -> Result<Chip, UsrpError> {
        let chain = ClockChain::of(u64::from(cfg.master_clock), 1).ok_or(UsrpError::Refused("master clock"))?;
        let id = spi.read(0x037)?;
        if id & 0xF8 != 0x08 {
            return Err(UsrpError::ChipId(id));
        }
        let mut chip = Chip {
            cfg,
            band: None,
            bbpll: 0,
            adc: 0,
            rxbbf_div: 1,
        };
        spi.write(0x3DF, 0x01)?;
        spi.write(0x2A6, 0x0E)?;
        spi.write(0x2A8, 0x0E)?;
        writef(spi, 0x2AB, 0x02, 1)?;
        writef(spi, 0x2AC, 0x10, 1)?;
        writef(spi, 0x2AC, 0x03, 3)?;
        writef(spi, 0x2AC, 0x60, 3)?;
        // Digital power, clocks, the baseband PLL, and the external clock on XTAL_N.
        spi.write(0x009, 0x17)?;
        writef(spi, 0x045, 0x03, 0)?;
        spi.write(0x042, 0x12)?;
        spi.write(0x043, 0x34)?;
        chip.clock_chain(spi, &chain)?;
        // Both transmit channels off, the receive channel of the board on.
        writef(spi, 0x002, 0xC0, 0)?;
        writef(spi, 0x003, 0xC0, cfg.channel)?;
        spi.write(0x004, cfg.input_select)?;
        // The parallel port of the board.
        spi.write(0x010, 0xC8)?;
        spi.write(0x011, 0x00)?;
        spi.write(0x012, 0x02)?;
        spi.write(0x006, 0x0F)?;
        spi.write(0x007, 0x0F)?;
        spi.write(0x035, 0x01)?;
        spi.write(0x036, 0xFF)?;
        spi.write(0x03A, (REF_HZ / 1_000_000 - 1) as u8)?;
        writef(spi, 0x026, 0x20, 0)?;
        writef(spi, 0x026, 0x40, 0)?;
        spi.write(0x12C, 0)?;
        spi.write(0x12D, 0)?;
        // The reference clock of the receive synthesizer: the clock doubled (scaler code 3).
        writef(spi, 0x2AB, 0x01, 1)?;
        writef(spi, 0x2AC, 0x80, 1)?;
        chip.rx_cp_calibration(spi)?;
        chip.rx_synth(spi, cfg.rx_freq)?;
        chip.load_gain_table(spi, cfg.rx_freq)?;
        chip.mixer_subtable(spi)?;
        // Manual gain on both receivers, no control inputs, no digital gain.
        spi.write(0x0FA, 0xE0)?;
        writef(spi, 0x0FB, 0x07, 0)?;
        chip.filters(spi, cfg.bandwidth)?;
        spi.write(0x193, 0x3F)?;
        spi.write(0x190, 0x0F)?;
        spi.write(0x194, 0x01)?;
        run_calibration(spi, 0x01, "the baseband DC calibration")?;
        chip.rf_dc_calibration(spi, cfg.rx_freq)?;
        chip.tracking(spi, true)?;
        spi.write(0x012, 0x02)?;
        // FDD, both synthesizers in dual mode, the transmit synthesizer powered down.
        spi.write(0x013, 0x01)?;
        let keep = spi.read(0x015)? & 0x63;
        // The ready mask of the transmit synthesizer lets the state machine enter FDD without that synthesizer.
        spi.write(0x015, keep | 0x04 | 0x20 | 0x01)?;
        chip.tx_attenuation_max(spi)?;
        spi.read(0x017)?;
        spi.write(0x014, 0x29)?;
        chip.set_gain(spi, cfg.gain_index)?;
        Ok(chip)
    }

    /// The baseband PLL and the dividers of the clock chain, both FIR filters bypassed.
    fn clock_chain(&mut self, spi: &mut dyn Spi, c: &ClockChain) -> Result<(), UsrpError> {
        let words = bbpll_words(c.bbpll, BBPLL_REF_HZ);
        let tmp = (c.bbpll >> 7) * 150 / ((BBPLL_REF_HZ >> 7) * 32);
        let icp = (div_round(tmp, 25) as i64 - 1).clamp(1, 63) as u8;
        spi.write(0x046, icp)?;
        for (reg, v) in [(0x04A, 0x35), (0x049, 0x5B), (0x048, 0xE8)] {
            spi.write(reg, v)?;
        }
        spi.write(0x04B, 0xE0)?;
        spi.write(0x04E, 0x10)?;
        spi.write(0x044, words.0)?;
        spi.write(0x043, words.1 as u8)?;
        spi.write(0x042, (words.1 >> 8) as u8)?;
        spi.write(0x041, (words.1 >> 16) as u8)?;
        spi.write(0x03F, 0x05)?;
        spi.write(0x03F, 0x01)?;
        spi.write(0x04C, 0x86)?;
        spi.write(0x04D, 0x01)?;
        spi.write(0x04D, 0x05)?;
        wait_bits(spi, 0x05E, 0x80, 1, 120, "the baseband PLL lock")?;
        self.bbpll = bbpll_rate(words, BBPLL_REF_HZ);
        self.adc = self.bbpll / (c.bbpll / c.adc);
        let rx = CLOCK_DIVIDERS[c.rx_row];
        let tx = CLOCK_DIVIDERS[c.tx_row];
        let adc_div = (c.bbpll / c.adc).trailing_zeros() as u8;
        writef(spi, 0x00A, 0x07, adc_div)?;
        writef(spi, 0x00A, 0x08, (c.adc / c.dac) as u8 - 1)?;
        writef(spi, 0x003, 0x30, rx[1] as u8 - 1)?;
        writef(spi, 0x002, 0x30, tx[1] as u8 - 1)?;
        writef(spi, 0x003, 0x08, rx[2] as u8 - 1)?;
        writef(spi, 0x002, 0x08, tx[2] as u8 - 1)?;
        writef(spi, 0x003, 0x04, rx[3] as u8 - 1)?;
        writef(spi, 0x002, 0x04, tx[3] as u8 - 1)?;
        writef(spi, 0x003, 0x03, 0)?;
        writef(spi, 0x002, 0x03, 0)?;
        writef(spi, 0x003, 0x03, 0)?;
        writef(spi, 0x002, 0x03, 0)
    }

    /// The charge pump calibration of the receive synthesizer, with the state machine forced to alert in FDD.
    fn rx_cp_calibration(&mut self, spi: &mut dyn Spi) -> Result<(), UsrpError> {
        for (reg, v) in [
            (0x24B, 0x17),
            (0x24D, 0x00),
            (0x261, 0x00),
            (0x248, 0x0B),
            (0x246, 0x02),
            (0x23B, 0x80),
        ] {
            spi.write(reg, v)?;
        }
        spi.write(0x23D, 0x10)?;
        spi.write(0x249, 0x8E)?;
        spi.write(0x015, 0x04)?;
        spi.write(0x014, 0x05)?;
        spi.write(0x013, 0x01)?;
        spi.write(0x23D, 0x14)?;
        wait_bits(spi, 0x244, 0x80, 1, 120, "the receive charge pump calibration")
    }

    /// Tunes the receive synthesizer to `freq`: the VCO settings of its row, the words, the divider, the lock.
    fn rx_synth(&mut self, spi: &mut dyn Spi, freq: u64) -> Result<(), UsrpError> {
        let (integer, fract, div, vco) = rfpll_words(freq, SYNTH_REF_HZ);
        let mhz = vco / 1_000_000;
        let row = SYNTH_FDD_80
            .iter()
            .position(|r| u64::from(r[0]) <= mhz)
            .unwrap_or(SYNTH_FDD_80.len() - 1);
        let r = SYNTH_FDD_80[row].map(|v| v as u8);
        spi.write(0x23A, (r[1] & 0x0F) | 0x40)?;
        writef(spi, 0x239, 0x0F, r[2])?;
        spi.write(0x242, (r[3] & 0x07) | ((r[4] & 0x03) << 3))?;
        spi.write(0x238, (r[5] & 0x0F) << 3)?;
        spi.write(0x251, r[6] & 0x0F)?;
        spi.write(0x245, 0x00)?;
        spi.write(0x250, 0x70)?;
        writef(spi, 0x23B, 0x3F, r[7])?;
        spi.write(0x23E, ((r[8] & 0x0F) << 4) | (r[9] & 0x0F))?;
        spi.write(0x23F, ((r[10] & 0x0F) << 4) | (r[11] & 0x0F))?;
        spi.write(0x240, r[12] & 0x0F)?;
        let keep = spi.read(0x232)? & !0x07;
        spi.write(0x235, ((fract >> 16) & 0x7F) as u8)?;
        spi.write(0x234, (fract >> 8) as u8)?;
        spi.write(0x233, fract as u8)?;
        spi.write(0x232, ((integer >> 8) & 0x07) as u8 | keep)?;
        spi.write(0x231, integer as u8)?;
        writef(spi, 0x005, 0x0F, div)?;
        wait_bits(spi, 0x247, 0x02, 1, 120, "the receive synthesizer lock")?;
        self.cfg.rx_freq = freq;
        Ok(())
    }

    /// Loads the full gain table of the band of `freq` into both receivers, unless it is loaded.
    fn load_gain_table(&mut self, spi: &mut dyn Spi, freq: u64) -> Result<bool, UsrpError> {
        let band = gain_band(freq);
        if self.band == Some(band) {
            return Ok(false);
        }
        writef(spi, 0x0FB, 0x08, 1)?;
        spi.write(0x0FD, MAX_GAIN_INDEX)?;
        spi.write(0x137, 0x1A)?;
        for (i, row) in FULL_GAIN[band].iter().enumerate() {
            spi.write(0x133, row[2])?;
            spi.write(0x132, row[1])?;
            spi.write(0x131, row[0])?;
            spi.write(0x130, i as u8)?;
            spi.write(0x137, 0x1E)?;
        }
        spi.write(0x137, 0x1A)?;
        spi.write(0x134, 0)?;
        spi.write(0x134, 0)?;
        spi.write(0x137, 0x00)?;
        self.band = Some(band);
        Ok(true)
    }

    /// Loads the mixer GM sub-table.
    fn mixer_subtable(&mut self, spi: &mut dyn Spi) -> Result<(), UsrpError> {
        spi.write(0x13F, 0x02)?;
        for (i, (&gain, &ctrl)) in GM_SUB_GAIN.iter().zip(GM_SUB_CTRL.iter()).enumerate() {
            spi.write(0x138, (15 - i) as u8)?;
            spi.write(0x13A, 0)?;
            spi.write(0x139, gain)?;
            spi.write(0x13B, ctrl)?;
            spi.write(0x13F, 0x06)?;
            spi.write(0x13C, 0)?;
            spi.write(0x13C, 0)?;
        }
        spi.write(0x13F, 0x02)?;
        spi.write(0x13C, 0)?;
        spi.write(0x13C, 0)?;
        spi.write(0x13F, 0x00)
    }

    /// The receive baseband filter tune, the TIA and the ADC for an RF bandwidth of `bandwidth`.
    fn filters(&mut self, spi: &mut dyn Spi, bandwidth: u32) -> Result<(), UsrpError> {
        let bb = u64::from(bandwidth / 2);
        self.bb_filter_calibration(spi, bb)?;
        self.tia_calibration(spi, bb)?;
        self.adc_setup(spi)?;
        self.cfg.bandwidth = bandwidth;
        Ok(())
    }

    fn bb_filter_calibration(&mut self, spi: &mut dyn Spi, bb: u64) -> Result<(), UsrpError> {
        let bb = bb.clamp(200_000, 28_000_000);
        let target = 126_906 * (bb / 10_000);
        self.rxbbf_div = self.bbpll.div_ceil(target).min(511);
        spi.write(0x1F8, self.rxbbf_div as u8)?;
        writef(spi, 0x1F9, 0x01, (self.rxbbf_div >> 8) as u8)?;
        spi.write(0x1FB, (bb / 1_000_000) as u8)?;
        spi.write(0x1FC, div_round((bb % 1_000_000) * 128, 1_000_000).min(127) as u8)?;
        spi.write(0x1D5, 0x3F)?;
        spi.write(0x1C0, 0x03)?;
        spi.write(0x1E2, 0x02)?;
        spi.write(0x1E3, 0x02)?;
        let r = run_calibration(spi, 0x80, "the receive baseband filter calibration");
        spi.write(0x1E2, 0x03)?;
        spi.write(0x1E3, 0x03)?;
        r
    }

    fn tia_calibration(&mut self, spi: &mut dyn Spi, bb: u64) -> Result<(), UsrpError> {
        let c3_msb = u64::from(spi.read(0x1EB)?);
        let c3_lsb = u64::from(spi.read(0x1EC)?);
        let r2346 = u64::from(spi.read(0x1E6)? & 0x07);
        let bb = bb.clamp(200_000, 20_000_000);
        let cbbf = (c3_msb * 160 + c3_lsb * 10 + 140) as u32;
        let ctia = (u64::from(cbbf.wrapping_mul(18_300 * r2346 as u32)) * 560 / 3_500_000) as u32;
        let r1db = if bb <= 3_000_000 {
            0xE0
        } else if bb <= 10_000_000 {
            0x60
        } else {
            0x20
        };
        let (c_lsb, c_msb) = if ctia > 2920 {
            (0x40, (ctia.wrapping_sub(400).wrapping_add(160) / 320).min(127) as u8)
        } else {
            (
                (ctia.wrapping_sub(400).wrapping_add(20) / 40).wrapping_add(0x40) as u8,
                0,
            )
        };
        spi.write(0x1DB, r1db)?;
        spi.write(0x1DC, c_lsb)?;
        spi.write(0x1DD, c_msb)?;
        spi.write(0x1DE, c_lsb)?;
        spi.write(0x1DF, c_msb)
    }

    /// The 40 ADC words of registers 0x200 to 0x227 for the baseband filter and the ADC clock.
    fn adc_setup(&mut self, spi: &mut dyn Spi) -> Result<(), UsrpError> {
        let c3_msb = u64::from(spi.read(0x1EB)?);
        let c3_lsb = u64::from(spi.read(0x1EC)?);
        let r2346 = u64::from(spi.read(0x1E6)?);
        let data = adc_words(self.bbpll, self.adc, self.rxbbf_div, c3_msb, c3_lsb, r2346);
        for (i, d) in data.iter().enumerate() {
            spi.write(0x200 + i as u16, *d)?;
        }
        Ok(())
    }

    fn rf_dc_calibration(&mut self, spi: &mut dyn Spi, freq: u64) -> Result<(), UsrpError> {
        spi.write(0x185, 0x20)?;
        let (count, cfg1, atten) = if freq <= 4_000_000_000 {
            (0x32, 0x24, 5)
        } else {
            (0x28, 0x34, 6)
        };
        spi.write(0x186, count)?;
        spi.write(0x187, cfg1)?;
        spi.write(0x188, atten)?;
        spi.write(0x18B, 0x83)?;
        spi.write(0x189, 0x30)?;
        run_calibration(spi, 0x02, "the RF DC calibration")
    }

    /// The tracking of the baseband DC, the RF DC and the receive quadrature of the channel, on or off.
    fn tracking(&mut self, spi: &mut dyn Spi, on: bool) -> Result<(), UsrpError> {
        spi.write(0x16A, 0x75)?;
        spi.write(0x16B, 0x95)?;
        spi.write(0x18B, if on { 0xAD } else { 0x85 })?;
        writef(spi, 0x16F, 0xE0, 0)?;
        let q = if on { self.cfg.channel & 0x03 } else { 0 };
        spi.write(0x169, 0xCC | q)
    }

    /// Both transmit attenuators at their maximum of 89.75 dB.
    fn tx_attenuation_max(&mut self, spi: &mut dyn Spi) -> Result<(), UsrpError> {
        writef(spi, 0x077, 0x40, 0)?;
        writef(spi, 0x07C, 0x40, 0)?;
        let a = (89_750u32 / 250) as u16;
        for reg in [0x074, 0x076] {
            spi.write(reg, (a >> 8) as u8)?;
            spi.write(reg - 1, a as u8)?;
        }
        writef(spi, 0x07C, 0x40, 1)
    }

    /// Forces the state machine into alert and waits for it.
    fn enter_alert(&mut self, spi: &mut dyn Spi) -> Result<(), UsrpError> {
        let now = spi.read(0x017)? & 0x0F;
        if now == ENSM_ALERT {
            return Ok(());
        }
        let mut v = spi.read(0x014)? & !0x10;
        if now != 0 {
            v &= !0x01;
        }
        v = (v & !0x60) | 0x05;
        spi.write(0x014, 0x05)?;
        spi.write(0x014, v)?;
        wait_bits(spi, 0x017, 0x0F, ENSM_ALERT, 1000, "the alert state")
    }

    /// Takes the state machine from alert back to FDD: the force bits cleared, to alert and force TX on set.
    fn restore_fdd(&mut self, spi: &mut dyn Spi) -> Result<(), UsrpError> {
        let v = (spi.read(0x014)? & !0x64) | 0x01 | 0x20;
        spi.write(0x014, 0x05)?;
        spi.write(0x014, v)
    }

    /// Writes the manual gain index of the channel.
    ///
    /// # Errors
    ///
    /// A transfer error.
    pub fn set_gain(&mut self, spi: &mut dyn Spi, index: u8) -> Result<(), UsrpError> {
        let index = index.min(MAX_GAIN_INDEX);
        let reg = if self.cfg.channel == 2 { 0x10C } else { 0x109 };
        writef(spi, reg, 0x7F, index)?;
        self.cfg.gain_index = index;
        Ok(())
    }

    /// Tunes the receive LO to `freq`, loads the gain table of a new band and writes the gain again.
    ///
    /// # Errors
    ///
    /// [`UsrpError::ChipTimeout`] for a synthesizer that does not lock, or a transfer error.
    pub fn tune(&mut self, spi: &mut dyn Spi, freq: u64) -> Result<(), UsrpError> {
        self.rx_synth(spi, freq)?;
        if self.load_gain_table(spi, freq)? {
            self.set_gain(spi, self.cfg.gain_index)?;
        }
        Ok(())
    }

    /// Writes chip register 0x004 (the input of a new band).
    ///
    /// # Errors
    ///
    /// A transfer error.
    pub fn set_input(&mut self, spi: &mut dyn Spi, value: u8) -> Result<(), UsrpError> {
        if self.cfg.input_select != value {
            spi.write(0x004, value)?;
            self.cfg.input_select = value;
        }
        Ok(())
    }

    /// Sets a new RF bandwidth: the tracking off, alert, the filter calibrations and the ADC, the tracking on, FDD.
    ///
    /// # Errors
    ///
    /// [`UsrpError::ChipTimeout`] or a transfer error.
    pub fn set_bandwidth(&mut self, spi: &mut dyn Spi, bandwidth: u32) -> Result<(), UsrpError> {
        self.tracking(spi, false)?;
        self.enter_alert(spi)?;
        let r = self.filters(spi, bandwidth);
        self.tracking(spi, true)?;
        self.restore_fdd(spi)?;
        r
    }

    /// Sets a new master clock: alert, the clock chain, then the filters for `bandwidth` as [`Chip::set_bandwidth`].
    ///
    /// # Errors
    ///
    /// [`UsrpError::Refused`] for a rate the clock chain cannot make, [`UsrpError::ChipTimeout`] or a transfer error.
    pub fn set_master_clock(&mut self, spi: &mut dyn Spi, master_clock: u32, bandwidth: u32) -> Result<(), UsrpError> {
        let chain = ClockChain::of(u64::from(master_clock), 1).ok_or(UsrpError::Refused("master clock"))?;
        self.enter_alert(spi)?;
        self.clock_chain(spi, &chain)?;
        self.cfg.master_clock = master_clock;
        self.set_bandwidth(spi, bandwidth)
    }

    /// Turns the loopback of the data port on or off (register 0x3F5).
    ///
    /// # Errors
    ///
    /// A transfer error.
    pub fn data_loopback(&mut self, spi: &mut dyn Spi, on: bool) -> Result<(), UsrpError> {
        spi.write(0x3F5, u8::from(on))
    }
}

/// The ADC words for the baseband PLL rate `bbpll`, the ADC clock `adc`, the filter tune divider `div` and the
/// filter registers 0x1EB, 0x1EC and 0x1E6.
pub fn adc_words(bbpll: u64, adc: u64, div: u64, c3_msb: u64, c3_lsb: u64, r2346: u64) -> [u8; 40] {
    let bb = (bbpll * 10_000 / (126_906 * div.max(1))).clamp(200_000, 28_000_000);
    let scale_snr: u64 = if adc < 80_000_000 { 1000 } else { 1585 };
    let c = 160 * c3_msb + 10 * c3_lsb + 140;
    let base = (160_975 * r2346 * c).wrapping_mul(bb);
    let invrc = if bb >= 18_000_000 {
        base.wrapping_mul(1000 + 10 * (bb - 18_000_000) / 1_000_000) / 1000
    } else {
        base
    } / 1_000_000_000;
    let sqrt_inv = int_sqrt(u64::from(invrc as u32));
    let maxsnr = 640 / 160;
    let scaled_adc = div_round(adc, 640);
    let inv_scaled = div_round(640_000_000, div_round(adc, 1000));
    let tmp_1e3 = div_round(980_000 + 20 * 1000u64.max(div_round(inv_scaled, maxsnr)), 1000);
    let sqrt_term = int_sqrt(scaled_adc);
    let min_sqrt = 1000u64.min(int_sqrt(maxsnr * scaled_adc));
    let invrc = invrc.max(1);
    let mut d = [0u8; 40];
    d[3] = 0x24;
    d[4] = 0x24;
    d[7] = ((8 * scale_snr * sqrt_inv * min_sqrt).wrapping_sub(50_000_000) / 100_000_000).min(124) as u8;
    d[8] = (((invrc >> 1) + 20 * inv_scaled * u64::from(d[7]) / 80 * 1000) / invrc).min(255) as u8;
    d[10] = ((77 * sqrt_inv * min_sqrt).wrapping_sub(500_000) / 1_000_000).min(127) as u8;
    d[9] = (800 * u64::from(d[10]) / 1000).min(127) as u8;
    d[11] = (((invrc >> 1) + 20 * inv_scaled * u64::from(d[10]) * 1000) / (invrc * 77)).min(255) as u8;
    d[12] = (((80 * sqrt_inv * min_sqrt) as u32).wrapping_sub(500_000) / 1_000_000).min(127) as u8;
    let t13 = (inv_scaled * u64::from(d[12]) * (1000 * 20 / 80)).wrapping_sub(3 * (invrc >> 1));
    d[13] = (t13 / invrc).min(255) as u8;
    d[14] = (21 * (inv_scaled / 10_000)) as u8;
    d[15] = ((500 + 1025 * u64::from(d[7])) / 1000).min(127) as u8;
    d[16] = (u64::from(d[15]) * tmp_1e3 / 1000).min(127) as u8;
    d[17] = d[15];
    d[18] = ((500 + 975 * u64::from(d[10])) / 1000).min(127) as u8;
    d[19] = (u64::from(d[18]) * tmp_1e3 / 1000).min(127) as u8;
    d[20] = d[18];
    d[21] = ((500 + 975 * u64::from(d[12])) / 1000).min(127) as u8;
    d[22] = (u64::from(d[21]) * tmp_1e3 / 1000).min(127) as u8;
    d[23] = d[21];
    d[24] = 0x2E;
    d[25] = (128 + 63_000u64.min(div_round(63 * scaled_adc, 1000)) / 1000) as u8;
    d[26] = (63 * scaled_adc / 1_000_000 * (920 + 80 * inv_scaled / 1000) / 1000).min(63) as u8;
    d[27] = (32 * sqrt_term / 1000).min(63) as u8;
    d[28] = d[25];
    d[29] = d[26];
    d[30] = d[27];
    d[31] = d[25];
    d[32] = d[26];
    d[33] = (63 * sqrt_term / 1000).min(63) as u8;
    d[34] = (64 * sqrt_term / 1000).min(127) as u8;
    d[35] = 0x40;
    d[36] = 0x40;
    d[37] = 0x2C;
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A register file that reads back what was written; calibration bits read as done and locks as locked.
    #[derive(Default)]
    pub(crate) struct Model {
        pub regs: HashMap<u16, u8>,
        pub log: Vec<(char, u16, u8)>,
    }

    impl Spi for Model {
        fn write(&mut self, reg: u16, value: u8) -> Result<(), UsrpError> {
            self.log.push(('w', reg, value));
            self.regs.insert(reg, value);
            Ok(())
        }
        fn read(&mut self, reg: u16) -> Result<u8, UsrpError> {
            let v = crate::tests::build::model_read(&self.regs, reg);
            self.log.push(('r', reg, v));
            Ok(v)
        }
        fn wait_us(&mut self, _: u64) {}
    }

    fn cfg() -> ChipConfig {
        ChipConfig {
            channel: 1,
            master_clock: 16_000_000,
            rx_freq: 100_000_000,
            gain_index: 0,
            bandwidth: 16_000_000,
            input_select: 0x70,
        }
    }

    #[test]
    fn the_clock_chain_of_16_mhz_and_61_44_mhz() {
        let c = ClockChain::of(16_000_000, 1).unwrap();
        assert_eq!((c.adc, c.bbpll, c.rx_row, c.tx_row), (128_000_000, 1_024_000_000, 1, 1));
        let c = ClockChain::of(61_440_000, 1).unwrap();
        assert_eq!(
            (c.adc, c.dac, c.bbpll, c.rx_row, c.tx_row),
            (491_520_000, 245_760_000, 983_040_000, 1, 3)
        );
        let c = ClockChain::of(2_083_334, 1).unwrap();
        assert_eq!((c.adc, c.rx_row), (25_000_008, 0));
        assert_eq!(ClockChain::of(2_000_000, 1), None);
    }

    #[test]
    fn the_pll_words_of_known_rates() {
        // 1024 MHz from 40 MHz: integer 25, fraction 0.6 of the modulus.
        assert_eq!(bbpll_words(1_024_000_000, 40_000_000), (25, 1_253_376));
        // 100 MHz: the VCO at 6.4 GHz (divider word 5), 80 MHz reference clock: integer 80, no fraction.
        assert_eq!(rfpll_words(100_000_000, 80_000_000), (80, 0, 5, 6_400_000_000));
        // 2.4 GHz: the VCO at 9.6 GHz (divider word 1).
        assert_eq!(rfpll_words(2_400_000_000, 80_000_000), (120, 0, 1, 9_600_000_000));
        assert_eq!(gain_band(1_300_000_000), 0);
        assert_eq!(gain_band(1_300_000_001), 1);
    }

    #[test]
    fn the_bring_up_writes_the_board_settings_and_never_a_transmit_chain() {
        let mut m = Model::default();
        let chip = Chip::init(&mut m, cfg()).unwrap();
        let w = |reg: u16| {
            m.log
                .iter()
                .filter(|e| e.0 == 'w' && e.1 == reg)
                .map(|e| e.2)
                .collect::<Vec<_>>()
        };
        assert_eq!(w(0x009), [0x17]);
        assert_eq!(w(0x010), [0xC8]);
        assert_eq!(w(0x011), [0x00]);
        assert_eq!(w(0x012), [0x02, 0x02]);
        assert_eq!(w(0x006), [0x0F]);
        assert_eq!(w(0x007), [0x0F]);
        assert_eq!(w(0x035), [0x01]);
        assert_eq!(w(0x036), [0xFF]);
        assert_eq!(w(0x004), [0x70]);
        assert_eq!(w(0x014).last(), Some(&0x29));
        assert!(w(0x002).iter().all(|v| v & 0xC0 == 0), "a transmit chain was enabled");
        assert_eq!(m.regs[&0x003] & 0xC0, 0x40);
        assert_eq!(
            m.regs[&0x015] & 0x20,
            0x20,
            "the transmit synthesizer is not powered down"
        );
        assert_eq!(m.regs[&0x109] & 0x7F, 0);
        // The VCO row of 6400 MHz and the words of 100 MHz.
        assert_eq!(m.regs[&0x231], 80);
        assert_eq!(m.regs[&0x005] & 0x0F, 5);
        // 77 gain table rows.
        assert_eq!(w(0x130).len(), 77);
        assert_eq!(chip.cfg.rx_freq, 100_000_000);
    }

    #[test]
    fn a_retune_across_bands_loads_the_table_and_writes_the_gain_again() {
        let mut m = Model::default();
        let mut chip = Chip::init(
            &mut m,
            ChipConfig {
                gain_index: 40,
                ..cfg()
            },
        )
        .unwrap();
        m.log.clear();
        chip.tune(&mut m, 200_000_000).unwrap();
        assert!(
            m.log.iter().all(|e| e.1 != 0x130),
            "the same band loaded its table again"
        );
        chip.tune(&mut m, 2_400_000_000).unwrap();
        assert_eq!(m.log.iter().filter(|e| e.0 == 'w' && e.1 == 0x130).count(), 77);
        assert_eq!(m.regs[&0x109] & 0x7F, 40);
    }

    #[test]
    fn a_bandwidth_or_clock_change_returns_to_fdd() {
        let mut m = Model::default();
        let mut chip = Chip::init(&mut m, cfg()).unwrap();
        chip.set_bandwidth(&mut m, 5_000_000).unwrap();
        assert_eq!(m.regs[&0x014], 0x29);
        chip.set_master_clock(&mut m, 32_000_000, 20_000_000).unwrap();
        assert_eq!(m.regs[&0x014], 0x29);
        assert_eq!(chip.cfg.master_clock, 32_000_000);
    }

    #[test]
    fn the_adc_words_stay_in_their_ranges() {
        let d = adc_words(1_024_000_000, 128_000_000, 10, 0, 0, 7);
        assert_eq!(
            (d[3], d[4], d[24], d[35], d[36], d[37]),
            (0x24, 0x24, 0x2E, 0x40, 0x40, 0x2C)
        );
        assert!(d[7] <= 124 && d[10] <= 127 && d[26] <= 63);
    }
}
