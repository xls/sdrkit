//! The board after its FPGA load: the checks and self tests of the bring-up, the clocks, the band pins and the front
//! end, the receive DSP, the start and stop of the stream, and the shutdown. It runs radio 0 alone, for receive.

use crate::chip::{Chip, ChipConfig, Spi};
use crate::ctrl::{Ctrl, Wire};
use crate::error::UsrpError;
use crate::proto::{self, Model, RxAntenna, Target};
use std::time::Duration;

/// The samples per packet: a frame of 8176 bytes with its header of 16 bytes.
pub const SPP: u32 = 2040;
/// The master clock of the bring-up and its self test.
pub const BRING_UP_CLOCK: f64 = 16e6;
/// The receive LO of the bring-up (the band pins of 800 MHz).
const BRING_UP_FREQ: f64 = 800e6;
/// The self tests write and read this many words.
const SELF_TEST_WORDS: u32 = 100;
/// The lowest and highest RF bandwidth of the receive filters.
pub const MIN_BANDWIDTH: f64 = 200e3;
/// See [`MIN_BANDWIDTH`].
pub const MAX_BANDWIDTH: f64 = 56e6;

/// The word of step `i` of a self test: a fixed sequence, so that a scripted device can answer it.
pub fn test_word(i: u32) -> u32 {
    i.wrapping_add(1).wrapping_mul(0x9E37_79B9) ^ 0x5A5A_A5A5
}

/// The waits of the bring-up.
#[derive(Clone, Debug, PartialEq)]
pub struct BoardTiming {
    /// The wait after the data port loopback is turned on.
    pub loopback: Duration,
    /// The wait of the time self test.
    pub time_test: Duration,
}

impl Default for BoardTiming {
    /// 1 ms and 100 ms.
    fn default() -> Self {
        BoardTiming {
            loopback: Duration::from_millis(1),
            time_test: Duration::from_millis(100),
        }
    }
}

/// The receive settings of the board.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RxSettings {
    /// The master clock in Hz.
    pub master_clock: f64,
    /// The decimation of the receive DSP.
    pub decimation: u32,
    /// The receive LO in Hz.
    pub freq: f64,
    /// The index of the gain table, 0 to 76 (dB).
    pub gain: u8,
    /// The RF bandwidth in Hz.
    pub bandwidth: f64,
    /// The receive antenna.
    pub antenna: RxAntenna,
}

impl RxSettings {
    /// The sample rate.
    pub fn rate(&self) -> f64 {
        self.master_clock / f64::from(self.decimation)
    }
}

/// The SPI of the chip through the core.
struct ChipSpi<'a> {
    ctrl: &'a mut Ctrl,
    w: &'a mut dyn Wire,
}

impl Spi for ChipSpi<'_> {
    fn write(&mut self, reg: u16, value: u8) -> Result<(), UsrpError> {
        self.ctrl.chip_write(self.w, reg, value)
    }
    fn read(&mut self, reg: u16) -> Result<u8, UsrpError> {
        self.ctrl.chip_read(self.w, reg)
    }
    fn wait_us(&mut self, us: u64) {
        self.w.sleep(Duration::from_micros(us));
    }
}

/// A board with its FPGA running.
#[derive(Debug)]
pub struct Board {
    /// The model.
    pub model: Model,
    /// The front-end swap bit: radio 0 uses pin set 2 and chip channel 2.
    pub swap: bool,
    ctrl: Ctrl,
    chip: Option<Chip>,
    outputs: u32,
    /// The settings in force.
    pub now: RxSettings,
    streaming: bool,
    /// Warnings of the bring-up, for the log.
    pub warnings: Vec<String>,
}

impl Board {
    /// A board of `model` and board revision `board_rev`; nothing is sent.
    pub fn new(model: Model, board_rev: u16) -> Board {
        Board {
            model,
            swap: model.swapped(board_rev),
            ctrl: Ctrl::new(),
            chip: None,
            outputs: 0,
            now: RxSettings {
                master_clock: BRING_UP_CLOCK,
                decimation: 128,
                freq: BRING_UP_FREQ,
                gain: 0,
                bandwidth: BRING_UP_CLOCK,
                antenna: RxAntenna::Rx2,
            },
            streaming: false,
            warnings: Vec::new(),
        }
    }

    /// True while the stream runs.
    pub fn is_streaming(&self) -> bool {
        self.streaming
    }

    /// True after the chip was programmed.
    pub fn is_set_up(&self) -> bool {
        self.chip.is_some()
    }

    fn spi<'a>(ctrl: &'a mut Ctrl, w: &'a mut dyn Wire) -> ChipSpi<'a> {
        ChipSpi { ctrl, w }
    }

    fn radio(&mut self, w: &mut dyn Wire, reg: u32, data: u32) -> Result<(), UsrpError> {
        self.ctrl.poke(w, Target::Radio0, reg, data).map(|_| ())
    }

    fn core(&mut self, w: &mut dyn Wire, reg: u32, data: u32) -> Result<(), UsrpError> {
        self.ctrl.poke(w, Target::Core, reg, data).map(|_| ())
    }

    fn set_outputs(&mut self, w: &mut dyn Wire, v: u32) -> Result<(), UsrpError> {
        self.core(w, proto::CORE_OUTPUTS, v)?;
        self.outputs = v;
        Ok(())
    }

    /// The bring-up after the FPGA load, in the order of the specification: the signature and compatibility of the
    /// FPGA, the band pins, the reference PLL (B200 and B210), the chip reset and its receive set-up at the master clock
    /// of 16 MHz, the self test of radio 0 and its framer, the loopback test of the data port, the time self test,
    /// the PPS select and the default decimation of 128.
    ///
    /// # Errors
    ///
    /// [`UsrpError::FpgaCompat`], [`UsrpError::SelfTest`], an error of the chip, or a transfer error.
    pub fn bring_up(&mut self, w: &mut dyn Wire, t: &BoardTiming) -> Result<(), UsrpError> {
        let rb = self.ctrl.peek64(w, Target::Core, proto::CORE_RB_COMPAT)?;
        let (signature, major) = ((rb >> 32) as u32, (rb >> 16) as u16);
        if signature != proto::CORE_SIGNATURE || major != self.model.fpga_compat() {
            return Err(UsrpError::FpgaCompat {
                model: self.model.name(),
                signature,
                major,
                want: self.model.fpga_compat(),
            });
        }
        let outputs = proto::board_outputs(self.model, BRING_UP_FREQ, self.swap);
        self.set_outputs(w, outputs)?;
        if !self.model.is_mini() {
            let status = self.ctrl.peek32(w, Target::Core, proto::CORE_RB_STATUS)?;
            if status & 1 == 0 {
                self.warnings.push("the reference clock does not report a lock".into());
            }
            for latch in proto::REF_PLL_INTERNAL {
                self.ctrl.ref_pll_write(w, latch)?;
            }
        }
        self.set_outputs(w, outputs | proto::OUT_CHIP_RESET)?;
        self.set_outputs(w, outputs)?;
        let cfg = ChipConfig {
            channel: if self.swap { 2 } else { 1 },
            master_clock: BRING_UP_CLOCK as u32,
            rx_freq: BRING_UP_FREQ as u64,
            gain_index: 0,
            bandwidth: BRING_UP_CLOCK as u32,
            input_select: proto::chip_input_select(self.model, BRING_UP_FREQ),
        };
        self.chip = Some(Chip::init(&mut Self::spi(&mut self.ctrl, w), cfg)?);
        self.self_test(w)?;
        self.radio(w, proto::RADIO_FE_AUTO_OFF, 0)?;
        self.radio(w, proto::RADIO_RX_SPP, SPP)?;
        self.radio(w, proto::RADIO_RX_SID, proto::RX_SID_RADIO0)?;
        self.radio(w, proto::RADIO_RX_MUX, 0)?;
        self.radio(w, proto::RADIO_RX_FREQ, 0)?;
        self.loopback_test(w, t)?;
        self.time_test(w, t)?;
        self.core(w, proto::CORE_TIME_SYNC, proto::PPS_INTERNAL)?;
        self.write_decimation(w, 128)?;
        Ok(())
    }

    /// Writes words to the test register of radio 0 and reads them back.
    fn self_test(&mut self, w: &mut dyn Wire) -> Result<(), UsrpError> {
        for i in 0..SELF_TEST_WORDS {
            let word = test_word(i);
            self.radio(w, proto::RADIO_TEST, word)?;
            if self.ctrl.peek32(w, Target::Radio0, proto::RADIO_RB_TEST)? != word {
                return Err(UsrpError::SelfTest("register"));
            }
        }
        Ok(())
    }

    /// Sends words through the loopback of the chip data port and reads what radio 0 receives. A mismatch is a
    /// warning: the receive path may still work.
    fn loopback_test(&mut self, w: &mut dyn Wire, t: &BoardTiming) -> Result<(), UsrpError> {
        let chip = self.chip.as_mut().ok_or(UsrpError::SelfTest("loopback"))?;
        chip.data_loopback(&mut Self::spi(&mut self.ctrl, w), true)?;
        w.sleep(t.loopback);
        let mut bad = 0;
        for i in 0..SELF_TEST_WORDS {
            let word = test_word(i) & 0xFFF0_FFF0;
            self.radio(w, proto::RADIO_IDLE_WORD, word)?;
            if self.ctrl.peek32(w, Target::Radio0, proto::RADIO_RB_WORDS)? != word {
                bad += 1;
            }
        }
        self.radio(w, proto::RADIO_IDLE_WORD, 0)?;
        let chip = self.chip.as_mut().ok_or(UsrpError::SelfTest("loopback"))?;
        chip.data_loopback(&mut Self::spi(&mut self.ctrl, w), false)?;
        if bad > 0 {
            self.warnings
                .push(format!("the loopback test of the data port missed {bad} of 100 words"));
        }
        Ok(())
    }

    /// Sets the time of radio 0 to 0 and loads it at once.
    fn time_zero(&mut self, w: &mut dyn Wire) -> Result<(), UsrpError> {
        self.radio(w, proto::RADIO_TIME_HI, 0)?;
        self.radio(w, proto::RADIO_TIME_LO, 0)?;
        self.radio(w, proto::RADIO_TIME_CTRL, proto::TIME_LOAD_NOW)
    }

    /// Sets the time to 0, waits, and checks that the time counted the wait within half of it.
    fn time_test(&mut self, w: &mut dyn Wire, t: &BoardTiming) -> Result<(), UsrpError> {
        self.time_zero(w)?;
        w.sleep(t.time_test);
        let ticks = self.ctrl.peek64(w, Target::Radio0, proto::RADIO_RB_TIME)?;
        let secs = ticks as f64 / self.now.master_clock;
        let want = t.time_test.as_secs_f64();
        if !(0.5 * want..=1.5 * want).contains(&secs) {
            return Err(UsrpError::SelfTest("time"));
        }
        Ok(())
    }

    fn write_decimation(&mut self, w: &mut dyn Wire, d: u32) -> Result<(), UsrpError> {
        let word = proto::decimation_word(d).ok_or(UsrpError::Refused("sample rate"))?;
        self.radio(w, proto::RADIO_RX_DECIM, word)?;
        self.radio(w, proto::RADIO_RX_SCALE, proto::rx_scale(proto::cic_of(d)))?;
        self.now.decimation = d;
        Ok(())
    }

    /// Sends what differs between `s` and the settings in force. A new master clock re-clocks the chip and sets its
    /// filters again; it is sent only while the stream is stopped.
    ///
    /// # Errors
    ///
    /// [`UsrpError::Refused`] for a master clock change while streaming, an error of the chip, or a transfer error.
    pub fn apply(&mut self, w: &mut dyn Wire, s: &RxSettings) -> Result<(), UsrpError> {
        let mut chip = self
            .chip
            .take()
            .ok_or(UsrpError::Refused("settings before the bring-up"))?;
        let r = self.apply_with(w, &mut chip, s);
        self.chip = Some(chip);
        r
    }

    fn apply_with(&mut self, w: &mut dyn Wire, chip: &mut Chip, s: &RxSettings) -> Result<(), UsrpError> {
        let clock_changed = s.master_clock != self.now.master_clock;
        if clock_changed {
            if self.streaming {
                return Err(UsrpError::Refused("sample rate"));
            }
            chip.set_master_clock(
                &mut Self::spi(&mut self.ctrl, w),
                s.master_clock as u32,
                s.bandwidth as u32,
            )?;
            self.now.master_clock = s.master_clock;
            self.now.bandwidth = s.bandwidth;
        }
        if s.decimation != self.now.decimation {
            self.write_decimation(w, s.decimation)?;
        }
        if s.freq != self.now.freq {
            let outputs = proto::board_outputs(self.model, s.freq, self.swap);
            if outputs != self.outputs {
                self.set_outputs(w, outputs)?;
            }
            let mut spi = Self::spi(&mut self.ctrl, w);
            chip.set_input(&mut spi, proto::chip_input_select(self.model, s.freq))?;
            chip.tune(&mut spi, s.freq.round() as u64)?;
            self.now.freq = s.freq;
        }
        if s.gain != self.now.gain {
            chip.set_gain(&mut Self::spi(&mut self.ctrl, w), s.gain)?;
            self.now.gain = s.gain;
        }
        if s.bandwidth != self.now.bandwidth {
            chip.set_bandwidth(&mut Self::spi(&mut self.ctrl, w), s.bandwidth as u32)?;
            self.now.bandwidth = s.bandwidth;
        }
        if s.antenna != self.now.antenna {
            self.now.antenna = s.antenna;
            if self.streaming {
                self.write_front_end(w, proto::front_end(s.antenna))?;
            }
        }
        Ok(())
    }

    fn write_front_end(&mut self, w: &mut dyn Wire, fe: [u32; 4]) -> Result<(), UsrpError> {
        for (i, v) in fe.into_iter().enumerate() {
            self.radio(w, proto::RADIO_FE_IDLE + i as u32, v)?;
        }
        Ok(())
    }

    /// The stream set-up (sc16, the packet size, the SID that restarts the sequence numbers, the front end of the
    /// antenna) and the start of continuous receive.
    ///
    /// # Errors
    ///
    /// A transfer error.
    pub fn start(&mut self, w: &mut dyn Wire) -> Result<(), UsrpError> {
        self.radio(w, proto::RADIO_RX_FORMAT, proto::FORMAT_SC16)?;
        self.radio(w, proto::RADIO_RX_SPP, SPP)?;
        self.radio(w, proto::RADIO_RX_SID, proto::RX_SID_RADIO0)?;
        self.write_front_end(w, proto::front_end(self.now.antenna))?;
        self.command(w, proto::RX_START_NOW)?;
        self.streaming = true;
        Ok(())
    }

    /// The start command alone, after an overflow ended the stream on the board.
    ///
    /// # Errors
    ///
    /// A transfer error.
    pub fn restart(&mut self, w: &mut dyn Wire) -> Result<(), UsrpError> {
        self.command(w, proto::RX_START_NOW)
    }

    fn command(&mut self, w: &mut dyn Wire, cmd: u32) -> Result<(), UsrpError> {
        self.radio(w, proto::RADIO_RX_CMD, cmd)?;
        self.radio(w, proto::RADIO_RX_CMD_HI, 0)?;
        self.radio(w, proto::RADIO_RX_CMD_LO, 0)
    }

    /// The stop command.
    ///
    /// # Errors
    ///
    /// A transfer error.
    pub fn stop(&mut self, w: &mut dyn Wire) -> Result<(), UsrpError> {
        self.streaming = false;
        self.command(w, proto::RX_STOP_NOW)
    }

    /// The shutdown: the stop if the stream runs, one readback that flushes the commands, and the front end of
    /// radio 0 off. The chip is left as it is; the next open resets it.
    ///
    /// # Errors
    ///
    /// The first transfer error; the later steps are tried all the same.
    pub fn shutdown(&mut self, w: &mut dyn Wire) -> Result<(), UsrpError> {
        let stop = if self.streaming { self.stop(w) } else { Ok(()) };
        let flush = self.ctrl.peek64(w, Target::Core, proto::CORE_RB_COMPAT).map(|_| ());
        let fe = self.write_front_end(w, [proto::FE_OFF; 4]);
        stop.and(flush).and(fe)
    }
}
