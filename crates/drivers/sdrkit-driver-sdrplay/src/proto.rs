//! The USB protocol of the RSPduo as pure functions: identity, requests, the band table, the tuner words, the gain
//! tables, the sample clock and the format words. Nothing here does I/O.

/// The vendor id of the device.
pub const VENDOR_ID: u16 = 0x1df7;
/// The product id of the RSPduo, with and without firmware.
pub const PRODUCT_RSPDUO: u16 = 0x3020;
/// The device version of a device without firmware.
pub const RELEASE_COLD: u16 = 0x0200;
/// The device version of a device with its firmware loaded.
pub const RELEASE_READY: u16 = 0x0208;
/// The interface that carries every request and the stream.
pub const INTERFACE: u8 = 0;
/// The stream endpoint.
pub const EP_STREAM: u8 = 0x81;
/// The idle alternate setting.
pub const ALT_IDLE: u8 = 0;
/// The isochronous alternate setting with three packets per microframe.
pub const ALT_ISO: u8 = 1;
/// The bulk alternate setting.
pub const ALT_BULK: u8 = 3;

/// Restart: the device leaves the bus and enumerates again.
pub const REQ_RESTART: u8 = 0x40;
/// Write a 24-bit word to a register.
pub const REQ_REGISTER: u8 = 0x41;
/// Read the tuner reading (4 bytes).
pub const REQ_READ_TUNER: u8 = 0x42;
/// Start the stream.
pub const REQ_START: u8 = 0x43;
/// Write a firmware chunk.
pub const REQ_FIRMWARE: u8 = 0x44;
/// Stop the stream.
pub const REQ_STOP: u8 = 0x45;
/// Write port expander A.
pub const REQ_PORT_A: u8 = 0x4a;
/// Write port expander B.
pub const REQ_PORT_B: u8 = 0x4b;
/// The wIndex of every port expander write.
pub const PORT_INDEX: u16 = 0x0040;

/// The register that sends a tuner word at once.
pub const REG_TUNER: u8 = 0x09;
/// The register that sends a tuner word at the next synchronous boundary.
pub const REG_TUNER_SYNC: u8 = 0x29;
/// The clock fraction register.
pub const REG_FRACTION: u8 = 0x04;
/// The clock control register.
pub const REG_CLOCK: u8 = 0x03;
/// The sample format register.
pub const REG_FORMAT: u8 = 0x07;

/// The firmware chunk size.
pub const FIRMWARE_CHUNK: usize = 4096;
/// The size of the firmware image.
pub const FIRMWARE_SIZE: usize = 6115;
/// The SHA-256 of the firmware image.
pub const FIRMWARE_SHA256: [u8; 32] = [
    0xf2, 0xa9, 0x45, 0x1a, 0xcd, 0x81, 0xfd, 0x8f, 0x09, 0xc5, 0xa0, 0xe5, 0x06, 0x33, 0x5d, 0x5d, 0x1e, 0xc9,
    0xab, 0x2c, 0x4e, 0xd5, 0x3d, 0xd9, 0x8d, 0xe5, 0xcf, 0xff, 0x2a, 0x24, 0x93, 0x87,
];

/// The lowest frequency the device tunes.
pub const MIN_FREQ_HZ: u64 = 1_000;
/// The highest frequency the device tunes, included.
pub const MAX_FREQ_HZ: u64 = 2_000_000_000;
/// The lowest device rate.
pub const MIN_RATE_HZ: f64 = 2e6;
/// The highest device rate, included.
pub const MAX_RATE_HZ: f64 = 10e6;
/// The highest IF gain reduction.
pub const MAX_GR: u8 = 59;

/// The setup of a vendor OUT request that writes `word` to register `reg`: (wValue, wIndex).
pub const fn register(reg: u8, word: u32) -> (u16, u16) {
    let w0 = (word & 0xff) as u16;
    ((w0 << 8) | reg as u16, ((word >> 8) & 0xffff) as u16)
}

/// The wValue of a port expander write of `data` to register `reg`.
pub const fn port(reg: u8, data: u8) -> u16 {
    ((reg as u16) << 8) | data as u16
}

/// The front-end path of a band row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    /// Below 60 MHz.
    Am,
    /// 60 to 250 MHz.
    Vhf,
    /// 250 to 420 MHz.
    Mid,
    /// 420 to 1000 MHz.
    Uhf,
    /// 1000 to 2000 MHz.
    L,
}

/// How the synthesiser frequency follows from the wanted frequency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mix {
    /// f + LO1 + IF.
    Above,
    /// f + IF.
    Direct,
    /// f - LO1 + IF.
    Below,
}

/// One row of the band table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Band {
    /// The row number, 1 to 15.
    pub row: u8,
    /// The lowest frequency, included.
    pub from_hz: u64,
    /// The highest frequency, excluded (2000 MHz is included in row 15).
    pub to_hz: u64,
    /// The path bits of the mode word.
    pub path_bits: u32,
    /// The filter code of the ports.
    pub filter: u8,
    /// The synthesiser unit U in Hz.
    pub unit_hz: u64,
    /// The first oscillator the device picks, in MHz; 0 for a path without one.
    pub lo1_mhz: u32,
    /// The mixing rule.
    pub mix: Mix,
    /// The path.
    pub path: Path,
}

#[allow(clippy::too_many_arguments)]
const fn band(
    row: u8,
    from_hz: u64,
    to_hz: u64,
    path_bits: u32,
    filter: u8,
    unit_mhz: u64,
    lo1_mhz: u32,
    mix: Mix,
    path: Path,
) -> Band {
    Band {
        row,
        from_hz,
        to_hz,
        path_bits,
        filter,
        unit_hz: unit_mhz * 1_000_000,
        lo1_mhz,
        mix,
        path,
    }
}

const K: u64 = 1_000;
const M: u64 = 1_000_000;

/// The band table: 15 rows the device treats separately.
pub const BANDS: [Band; 15] = [
    band(1, K, 500 * K, 0xe10, 0x00, 6, 120, Mix::Above, Path::Am),
    band(2, 500 * K, 2 * M, 0xe10, 0x00, 6, 120, Mix::Above, Path::Am),
    band(3, 2 * M, 12 * M, 0xe10, 0x02, 6, 120, Mix::Above, Path::Am),
    band(4, 12 * M, 30 * M, 0xe10, 0x01, 6, 120, Mix::Above, Path::Am),
    band(5, 30 * M, 50 * M, 0xe10, 0x03, 6, 120, Mix::Above, Path::Am),
    band(6, 50 * M, 60 * M, 0xe10, 0x03, 6, 120, Mix::Above, Path::Am),
    band(7, 60 * M, 120 * M, 0x420, 0x04, 3, 0, Mix::Direct, Path::Vhf),
    band(8, 120 * M, 250 * M, 0x440, 0x14, 6, 0, Mix::Direct, Path::Vhf),
    band(9, 250 * M, 300 * M, 0xe10, 0x10, 6, 120, Mix::Below, Path::Mid),
    band(10, 300 * M, 375 * M, 0xe10, 0x08, 6, 120, Mix::Below, Path::Mid),
    band(11, 375 * M, 380 * M, 0xe10, 0x08, 6, 144, Mix::Below, Path::Mid),
    band(12, 380 * M, 395 * M, 0xe10, 0x18, 6, 144, Mix::Below, Path::Mid),
    band(13, 395 * M, 420 * M, 0xe10, 0x18, 6, 168, Mix::Below, Path::Mid),
    band(14, 420 * M, 1000 * M, 0x480, 0x04, 24, 0, Mix::Direct, Path::Uhf),
    band(15, 1000 * M, 2000 * M, 0x500, 0x14, 48, 0, Mix::Direct, Path::L),
];

/// The band row of `freq_hz`, or `None` outside 1 kHz to 2000 MHz.
pub fn band_of(freq_hz: u64) -> Option<&'static Band> {
    if freq_hz == MAX_FREQ_HZ {
        return BANDS.last();
    }
    BANDS
        .iter()
        .find(|b| (b.from_hz..b.to_hz).contains(&freq_hz))
}

/// The path bits of `band` with the high-impedance port: bit 11 clear in the AM path.
pub fn path_bits(band: &Band, hi_z: bool) -> u32 {
    if hi_z && band.path == Path::Am {
        band.path_bits & !0x800
    } else {
        band.path_bits
    }
}

/// The IF mode of a tuner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfMode {
    /// Zero IF: I/Q pairs.
    Zero,
    /// Low IF 450 kHz, at 2 MS/s.
    Low450,
    /// Low IF 1.62 MHz (offset 1.58 MHz), at 6 MS/s.
    Low1620,
    /// Low IF 2.048 MHz, at 8.192 MS/s with one tuner or 8 MS/s with two.
    Low2048,
}

impl IfMode {
    /// The IF code of the mode word.
    pub fn code(self) -> u32 {
        match self {
            IfMode::Zero => 3,
            IfMode::Low450 => 2,
            IfMode::Low1620 => 1,
            IfMode::Low2048 => 0,
        }
    }

    /// The synthesiser offset in Hz; `dual` for the two-tuner mode.
    pub fn offset_hz(self, dual: bool) -> u64 {
        match self {
            IfMode::Zero => 0,
            IfMode::Low450 => 450_000,
            IfMode::Low1620 => 1_580_000,
            IfMode::Low2048 if dual => 2_000_000,
            IfMode::Low2048 => 2_048_000,
        }
    }
}

/// The IF bandwidths of the device in Hz, by code.
pub const BANDWIDTHS_HZ: [u32; 8] = [
    200_000, 300_000, 600_000, 1_536_000, 5_000_000, 6_000_000, 7_000_000, 8_000_000,
];

/// The code of bandwidth `hz`, if it is one of [`BANDWIDTHS_HZ`].
pub fn bandwidth_code(hz: u32) -> Option<u32> {
    BANDWIDTHS_HZ.iter().position(|&b| b == hz).map(|i| i as u32)
}

/// The first-oscillator code of the mode word for `lo1_mhz` (0 for a path without one).
pub fn lo1_code(lo1_mhz: u32) -> u32 {
    match lo1_mhz {
        144 => 1,
        168 => 0,
        _ => 2,
    }
}

/// The mode word (tuner word address 0).
pub fn mode_word(lo1_code: u32, bandwidth_code: u32, if_code: u32, path_bits: u32) -> u32 {
    lo1_code * 0x20000 + bandwidth_code * 0x4000 + if_code * 0x1000 + path_bits
}

/// The synthesiser words (word 3 fine, word 2 coarse) for asked frequency `freq_hz` in `band` with first oscillator
/// `lo1_mhz`, IF offset `if_hz` and correction `ppm`.
pub fn synth_words(freq_hz: u64, band: &Band, lo1_mhz: u32, if_hz: u64, ppm: f64) -> (u32, u32) {
    let p = (ppm * 1000.0).round() as i128;
    let f_uhz = i128::from(freq_hz) * (1_000_000_000 - p) / 1000;
    let lo1 = i128::from(lo1_mhz) * 1_000_000;
    let offset = match band.mix {
        Mix::Above => lo1,
        Mix::Direct => 0,
        Mix::Below => -lo1,
    } + i128::from(if_hz);
    let s_uhz = f_uhz + offset * 1_000_000;
    let num = s_uhz * 12_288_000;
    let den = i128::from(band.unit_hz) * 1_000_000;
    let n = if p == 0 { (num - 1).div_euclid(den) } else { num.div_euclid(den) };
    let n = n.max(0) as u64;
    let coarse = n / 4096;
    let fine = n % 4096;
    let whole = coarse / 3000;
    let part = coarse % 3000;
    let word3 = (fine as u32) * 0x10 + 0x3;
    let word2 = (whole as u32) * 0x10000 + (part as u32) * 0x10 + 0x2;
    (word3, word2)
}

/// What one LNA state sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LnaStep {
    /// The LNA bits of the gain word.
    pub bits: u32,
    /// The attenuator step, 0 to 3.
    pub step: u8,
    /// The amplifier is on (single-tuner mode).
    pub amp: bool,
    /// The attenuation in dB.
    pub db: u8,
}

const fn s(bits: u32, step: u8, amp: bool, db: u8) -> LnaStep {
    LnaStep { bits, step, amp, db }
}

/// The LNA states of the AM path on the 50 ohm port.
pub const LNA_AM: [LnaStep; 7] = [
    s(0x0000, 0, false, 0),
    s(0x0000, 1, false, 6),
    s(0x0000, 2, false, 12),
    s(0x0000, 3, false, 18),
    s(0x1000, 3, false, 37),
    s(0x0c00, 3, false, 42),
    s(0x1c00, 3, false, 61),
];

/// The LNA states of the AM path on the high-impedance port.
pub const LNA_HI_Z: [LnaStep; 5] = [
    s(0x0000, 0, false, 0),
    s(0x0400, 0, false, 6),
    s(0x0800, 0, false, 12),
    s(0x0c00, 0, false, 18),
    s(0x1c00, 0, false, 37),
];

/// The LNA states of the VHF path.
pub const LNA_VHF: [LnaStep; 10] = [
    s(0x0000, 0, true, 0),
    s(0x0000, 1, true, 6),
    s(0x0000, 2, true, 12),
    s(0x0000, 3, true, 18),
    s(0x0000, 0, false, 20),
    s(0x0000, 1, false, 26),
    s(0x0000, 2, false, 32),
    s(0x0000, 3, false, 38),
    s(0x1000, 3, false, 57),
    s(0x2000, 3, false, 62),
];

/// The LNA states of the 250 to 420 MHz path.
pub const LNA_MID: [LnaStep; 10] = [
    s(0x0000, 0, true, 0),
    s(0x0000, 1, true, 6),
    s(0x0000, 2, true, 12),
    s(0x0000, 3, true, 18),
    s(0x0000, 0, false, 20),
    s(0x0000, 1, false, 26),
    s(0x0000, 2, false, 32),
    s(0x0000, 3, false, 38),
    s(0x1000, 3, false, 57),
    s(0x0c00, 3, false, 62),
];

/// The LNA states of the UHF path.
pub const LNA_UHF: [LnaStep; 10] = [
    s(0x0000, 0, true, 0),
    s(0x2000, 0, true, 7),
    s(0x2000, 1, true, 13),
    s(0x2000, 2, true, 19),
    s(0x0000, 0, false, 20),
    s(0x2000, 0, false, 27),
    s(0x2000, 1, false, 33),
    s(0x2000, 2, false, 39),
    s(0x2000, 3, false, 45),
    s(0x3000, 3, false, 64),
];

/// The LNA states of the L path.
pub const LNA_L: [LnaStep; 9] = [
    s(0x0000, 0, true, 0),
    s(0x0000, 1, true, 6),
    s(0x0000, 2, true, 12),
    s(0x0000, 0, false, 20),
    s(0x0000, 1, false, 26),
    s(0x0000, 2, false, 32),
    s(0x0000, 3, false, 38),
    s(0x2000, 3, false, 43),
    s(0x3000, 3, false, 62),
];

/// The LNA states of `path`, with the high-impedance port where `hi_z` (AM path only).
pub fn lna_table(path: Path, hi_z: bool) -> &'static [LnaStep] {
    match path {
        Path::Am if hi_z => &LNA_HI_Z,
        Path::Am => &LNA_AM,
        Path::Vhf => &LNA_VHF,
        Path::Mid => &LNA_MID,
        Path::Uhf => &LNA_UHF,
        Path::L => &LNA_L,
    }
}

/// The DC calibration settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dc {
    /// The DC calibration mode, 0 to 5.
    pub mode: u8,
    /// The DC speed-up.
    pub speed_up: bool,
    /// The track time, 1 to 63.
    pub track: u8,
    /// The refresh rate, 1 to 2048.
    pub refresh: u16,
}

impl Default for Dc {
    /// Mode 3, no speed-up, track 1, refresh 2048.
    fn default() -> Self {
        Dc {
            mode: 3,
            speed_up: false,
            track: 1,
            refresh: 2048,
        }
    }
}

/// The gain word (tuner word address 1).
pub fn gain_word(gr: u8, lna_bits: u32, dc: Dc) -> u32 {
    u32::from(dc.speed_up) * 0x20000 + u32::from(dc.mode) * 0x4000 + lna_bits + u32::from(gr) * 0x10 + 0x1
}

/// The DC calibration word (tuner word address 6).
pub fn dc_word(dc: Dc) -> u32 {
    0x200000 + u32::from(dc.refresh % 2048) * 0x400 + u32::from(dc.track) * 0x10 + 0x6
}

/// The attenuator step bits of tuner 1 (B13 bits 2 to 4), in place.
pub fn atten_bits_t1(step: u8) -> u8 {
    match step {
        0 => 0x1c,
        k => 0x1c & !(0x04 << (k - 1)),
    }
}

/// The attenuator step bits of tuner 2 (B13 bits 5 to 7), in place.
pub fn atten_bits_t2(step: u8) -> u8 {
    atten_bits_t1(step) << 3
}

/// The calibration words D and E from the tuner reading `reply` (a, b, c, d), or `None` for a reply outside the rule.
pub fn calibration(reply: [u8; 4]) -> Option<(u32, u32)> {
    let [a, b, c, d] = reply;
    let word_d = (2 * u32::from(a) + 1) * 0x10 + 0xd;
    let m = match b >> 6 {
        0b10 => 0x300 + u32::from(b % 64),
        0b01 => 0x280 + u32::from(b % 64),
        _ => return None,
    };
    if c & 0x03 != 0x01 {
        return None;
    }
    let h = match d {
        0x0c => 0x00,
        0x0d => 0x40,
        0x0e => 0x60,
        _ => return None,
    };
    let top = h | u32::from(c / 4);
    Some((word_d, top * 0x10000 + m * 0x10 + 0xe))
}

/// How the device packs the values of a stream packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packing {
    /// 14 bits in 16-bit words: 504 values.
    Bits14,
    /// 12 bits: 672 values.
    Bits12,
    /// 10 bits with shift codes: 768 values.
    Bits10,
    /// 8 bits: 1008 values.
    Bits8,
}

impl Packing {
    /// The values in one packet.
    pub fn values(self) -> usize {
        match self {
            Packing::Bits14 => 504,
            Packing::Bits12 => 672,
            Packing::Bits10 => 768,
            Packing::Bits8 => 1008,
        }
    }

    /// The full-scale magnitude of a value.
    pub fn full_scale(self) -> i32 {
        match self {
            Packing::Bits14 => 8192,
            Packing::Bits12 | Packing::Bits10 => 2048,
            Packing::Bits8 => 128,
        }
    }

    /// The left shift that brings a value to the 16-bit full scale.
    pub fn shift(self) -> u32 {
        match self {
            Packing::Bits14 => 2,
            Packing::Bits12 | Packing::Bits10 => 4,
            Packing::Bits8 => 8,
        }
    }
}

/// What the values of a stream are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// I, Q, I, Q of one tuner.
    Iq,
    /// Real values of one tuner at low IF.
    Real,
    /// Real values of tuner 1, tuner 2, tuner 1, ...
    Dual,
}

/// The stream of one format: its packing, its value order and the counter step per packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    /// The packing.
    pub packing: Packing,
    /// The order of the values.
    pub layout: Layout,
}

impl Shape {
    /// The counter step per packet: value pairs at zero IF and in dual mode, values at low IF.
    pub fn step(self) -> u32 {
        let v = self.packing.values() as u32;
        match self.layout {
            Layout::Iq | Layout::Dual => v / 2,
            Layout::Real => v,
        }
    }
}

/// The tuner mode of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Tuner 1 (tuner A) alone.
    Tuner1,
    /// Tuner 2 (tuner B) alone.
    Tuner2,
    /// Both tuners.
    Dual,
}

/// The format word of register 0x07 and the shape of the stream at rate `rate_hz`, or `None` for a combination
/// that the specification does not give.
pub fn format(mode: Mode, if_mode: IfMode, rate_hz: f64) -> Option<(u32, Shape)> {
    let shape = |packing, layout| Shape { packing, layout };
    if !(MIN_RATE_HZ..=MAX_RATE_HZ).contains(&rate_hz) {
        return None;
    }
    if mode == Mode::Dual {
        return match (if_mode, rate_hz) {
            (IfMode::Low1620, 6e6) => Some((0x094, shape(Packing::Bits14, Layout::Dual))),
            (IfMode::Low2048, 8e6) => Some((0x085, shape(Packing::Bits12, Layout::Dual))),
            _ => None,
        };
    }
    let r = rate_hz;
    if if_mode != IfMode::Zero {
        let word = if r < 2.02e6 { 0x414 } else { 0x494 };
        return Some((word, shape(Packing::Bits14, Layout::Real)));
    }
    let (word, packing) = if r < 2.02e6 {
        (0x014, Packing::Bits14)
    } else if r < 2.69e6 {
        (0x005, Packing::Bits12)
    } else if r < 6.048e6 {
        (0x094, Packing::Bits14)
    } else if r < 8.03e6 {
        (0x085, Packing::Bits12)
    } else if r < 9.216e6 {
        (0x0a5, Packing::Bits10)
    } else {
        (0xc94, Packing::Bits8)
    };
    Some((word, shape(packing, Layout::Iq)))
}

/// Whether low IF mode `if_mode` takes `rate_hz` and bandwidth `bw_hz` (one tuner, or `dual`).
pub fn low_if_fits(if_mode: IfMode, rate_hz: f64, bw_hz: u32, dual: bool) -> bool {
    match if_mode {
        IfMode::Zero => true,
        IfMode::Low450 => !dual && rate_hz == 2e6 && bw_hz <= 600_000,
        IfMode::Low1620 => rate_hz == 6e6 && bw_hz <= 1_536_000,
        IfMode::Low2048 if dual => rate_hz == 8e6 && bw_hz <= 1_536_000,
        IfMode::Low2048 => rate_hz == 8.192e6 && bw_hz <= 1_536_000,
    }
}

/// The divider D of the sample clock.
pub fn divider(rate_hz: f64) -> u32 {
    match rate_hz {
        r if r < 2.5e6 => 16,
        r if r < 2.87e6 => 14,
        r if r < 3.41e6 => 12,
        r if r < 4.13e6 => 10,
        r if r < 5.33e6 => 8,
        r if r < 7.55e6 => 6,
        _ => 4,
    }
}

/// The filter code G of the sample clock.
pub fn clock_filter(rate_hz: f64) -> u32 {
    match rate_hz {
        r if r < 5.81e6 => 0,
        r if r < 6.89e6 => 1,
        r if r < 8.09e6 => 2,
        _ => 3,
    }
}

/// The clock words at `rate_hz` with correction `ppm`: (register 0x04 fraction, register 0x03 clock word without
/// the first set-up flag).
pub fn clock_words(rate_hz: f64, ppm: f64) -> (u32, u32) {
    let p = (ppm * 1000.0).round();
    let d = divider(rate_hz);
    let g = clock_filter(rate_hz);
    let m = rate_hz * (1e9 - p) / 1e9 * f64::from(d) / 4e6;
    let q = (m * f64::from(1u32 << 21)).round() as u64;
    let k = (q >> 20) as u32;
    let fraction = (q & 0xf_ffff) as u32;
    let clock = 0x010003 + g * 0x4000 + k * 0x80 + (d / 2 - 1) * 0x4;
    (fraction, clock)
}

/// The first set-up flag of the clock word.
pub const CLOCK_FIRST_FLAG: u32 = 0x1000;

/// The fields of the clock word that a live rate change cannot change: D, G and the fixed bits.
pub fn clock_fixed_fields(clock: u32) -> u32 {
    clock & 0xc07f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_firmware_hash_matches_its_text() {
        let text = "f2a9451acd81fd8f09c5a0e506335d5d1ec9ab2c4ed53dd98de5cfff2a249387";
        let hex: String = FIRMWARE_SHA256.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, text);
    }

    #[test]
    fn worked_synthesiser_values() {
        let w = |f: u64, ifm: IfMode| {
            let b = band_of(f).unwrap();
            synth_words(f, b, b.lo1_mhz, ifm.offset_hz(false), 0.0)
        };
        assert_eq!(w(100_900_000, IfMode::Zero), (0x00fff3, 0x2176b2));
        assert_eq!(w(100_000_000, IfMode::Low1620), (0x00fff3, 0x21a132));
        assert_eq!(w(1_000_000, IfMode::Zero), (0x00fff3, 0x141f32));
        assert_eq!(w(250_000_000, IfMode::Zero), (0x00fff3, 0x157cf2));
        assert_eq!(w(420_000_000, IfMode::Zero), (0x00fff3, 0x115db2));
        assert_eq!(w(1_000_000_000, IfMode::Zero), (0x00fff3, 0x149c32));
        assert_eq!(w(100_000_123, IfMode::Zero), (0x001f73, 0x213e82));
    }

    #[test]
    fn clock_table() {
        let rows: [(f64, u32, u32); 12] = [
            (2e6, 0x000000, 0x01081f),
            (2.048e6, 0x0624dd, 0x01081f),
            (2.4e6, 0x033333, 0x01099f),
            (3e6, 0x000000, 0x010917),
            (4e6, 0x000000, 0x010a13),
            (5e6, 0x000000, 0x010a0f),
            (6e6, 0x000000, 0x01490b),
            (7e6, 0x000000, 0x018a8b),
            (8e6, 0x000000, 0x018807),
            (8.192e6, 0x0624dd, 0x01c807),
            (9e6, 0x000000, 0x01c907),
            (10e6, 0x000000, 0x01ca07),
        ];
        for (r, frac, clock) in rows {
            assert_eq!(clock_words(r, 0.0), (frac, clock), "{r}");
        }
        assert_eq!(clock_words(2e6, 1.0), (0x0fffef, 0x01079f));
    }

    #[test]
    fn formats_at_the_switch_points() {
        let f = |r: f64| format(Mode::Tuner1, IfMode::Zero, r).map(|x| x.0);
        assert_eq!(f(2.000001e6), Some(0x014));
        assert_eq!(f(2.048e6), Some(0x005));
        assert_eq!(f(6.048e6), Some(0x085));
        assert_eq!(f(10e6), Some(0xc94));
        assert_eq!(f(10.04e6), None);
        assert_eq!(f(1.9e6), None);
    }
}
