//! The control channel: register writes (pokes) with their responses, readbacks (peeks), and the SPI bus of the core
//! to the radio chip and to the reference PLL.

use crate::error::UsrpError;
use crate::proto::{self, Response, Target};
use std::time::Duration;

/// The two bulk endpoints of the control channel.
pub trait Wire {
    /// Sends one control packet to endpoint 0x04.
    ///
    /// # Errors
    ///
    /// The error of the transfer.
    fn send(&mut self, packet: &[u8]) -> Result<(), UsrpError>;
    /// The next packet of endpoint 0x88 into `buf`; returns its length.
    ///
    /// # Errors
    ///
    /// [`UsrpError::NoResponse`] when none comes within the response timeout, or the error of the transfer.
    fn receive(&mut self, buf: &mut [u8; 64]) -> Result<usize, UsrpError>;
    /// Waits `d`.
    fn sleep(&mut self, d: Duration);
}

/// The most packets of other senders (status messages, late responses) skipped while one response is awaited.
const MAX_SKIPPED: usize = 64;

/// The devices on the SPI bus of the core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpiDevice {
    /// The radio chip, 24 bits at 1 MHz.
    Chip,
    /// The reference PLL of the B200 and B210, 24 bits at 10 kHz.
    RefPll,
}

/// The state of the control channel: a sequence number per target and the SPI set-up in force.
#[derive(Clone, Debug, Default)]
pub struct Ctrl {
    seq: [u16; 3],
    spi: Option<SpiDevice>,
    /// Responses of other senders or stale sequence numbers that were dropped.
    pub skipped: u64,
}

impl Ctrl {
    /// A channel whose sequence numbers start at 0.
    pub fn new() -> Ctrl {
        Ctrl::default()
    }

    /// Writes `data` to register `reg` of `target` and waits for its response.
    ///
    /// # Errors
    ///
    /// [`UsrpError::CommandError`] for a response with its error bit, [`UsrpError::NoResponse`], or a transfer error.
    pub fn poke(&mut self, w: &mut dyn Wire, target: Target, reg: u32, data: u32) -> Result<Response, UsrpError> {
        let seq = self.seq[target.index()];
        self.seq[target.index()] = (seq + 1) & 0xFFF;
        w.send(&proto::control_packet(seq, target, reg, data))?;
        let mut buf = [0u8; 64];
        for _ in 0..MAX_SKIPPED {
            let n = w.receive(&mut buf)?;
            match Response::parse(&buf[..n]) {
                Some(r) if r.answers(target, seq) => {
                    return if r.header.flag {
                        Err(UsrpError::CommandError)
                    } else {
                        Ok(r)
                    };
                }
                _ => self.skipped += 1,
            }
        }
        Err(UsrpError::NoResponse)
    }

    /// The 64-bit readback of select `select` of `target`: a poke of its readback-select register.
    ///
    /// # Errors
    ///
    /// As [`Ctrl::poke`].
    pub fn peek64(&mut self, w: &mut dyn Wire, target: Target, select: u32) -> Result<u64, UsrpError> {
        Ok(self.poke(w, target, proto::READBACK, select)?.readback)
    }

    /// The lower 32 bits of the readback of select `select`.
    ///
    /// # Errors
    ///
    /// As [`Ctrl::poke`].
    pub fn peek32(&mut self, w: &mut dyn Wire, target: Target, select: u32) -> Result<u32, UsrpError> {
        Ok(self.peek64(w, target, select)? as u32)
    }

    /// Sets the SPI divider and control word for `dev` if another device was set before.
    fn select(&mut self, w: &mut dyn Wire, dev: SpiDevice) -> Result<(), UsrpError> {
        if self.spi == Some(dev) {
            return Ok(());
        }
        let (div, ctrl) = match dev {
            SpiDevice::Chip => (proto::SPI_DIV_CHIP, proto::SPI_CTRL_CHIP),
            SpiDevice::RefPll => (proto::SPI_DIV_REF_PLL, proto::SPI_CTRL_REF_PLL),
        };
        self.spi = None;
        self.poke(w, Target::Core, proto::CORE_SPI_DIV, div)?;
        self.poke(w, Target::Core, proto::CORE_SPI_CTRL, ctrl)?;
        self.spi = Some(dev);
        Ok(())
    }

    /// Writes chip register `reg` with `value`.
    ///
    /// # Errors
    ///
    /// As [`Ctrl::poke`].
    pub fn chip_write(&mut self, w: &mut dyn Wire, reg: u16, value: u8) -> Result<(), UsrpError> {
        self.select(w, SpiDevice::Chip)?;
        self.poke(
            w,
            Target::Core,
            proto::CORE_SPI_DATA,
            proto::chip_write_word(reg, value),
        )?;
        Ok(())
    }

    /// Reads chip register `reg`: the read transfer, then bits 7:0 of core readback 1.
    ///
    /// # Errors
    ///
    /// As [`Ctrl::poke`].
    pub fn chip_read(&mut self, w: &mut dyn Wire, reg: u16) -> Result<u8, UsrpError> {
        self.select(w, SpiDevice::Chip)?;
        self.poke(w, Target::Core, proto::CORE_SPI_DATA, proto::chip_read_word(reg))?;
        Ok(self.peek32(w, Target::Core, proto::CORE_RB_SPI)? as u8)
    }

    /// Writes the 24-bit latch `latch` to the reference PLL.
    ///
    /// # Errors
    ///
    /// As [`Ctrl::poke`].
    pub fn ref_pll_write(&mut self, w: &mut dyn Wire, latch: u32) -> Result<(), UsrpError> {
        self.select(w, SpiDevice::RefPll)?;
        self.poke(w, Target::Core, proto::CORE_SPI_DATA, (latch & 0xFF_FFFF) << 8)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Records the packets sent and replies with queued packets.
    #[derive(Default)]
    struct Loop {
        sent: Vec<Vec<u8>>,
        replies: VecDeque<Vec<u8>>,
    }

    impl Wire for Loop {
        fn send(&mut self, packet: &[u8]) -> Result<(), UsrpError> {
            self.sent.push(packet.to_vec());
            Ok(())
        }
        fn receive(&mut self, buf: &mut [u8; 64]) -> Result<usize, UsrpError> {
            let r = self.replies.pop_front().ok_or(UsrpError::NoResponse)?;
            buf[..r.len()].copy_from_slice(&r);
            Ok(r.len())
        }
        fn sleep(&mut self, _: Duration) {}
    }

    #[test]
    fn a_poke_skips_status_messages_and_stale_responses() {
        let mut w = Loop::default();
        w.replies
            .push_back(proto::response_bytes(0, 0x0050_0000, 0, 1).to_vec());
        w.replies
            .push_back(proto::response_bytes(7, 0x0010_0000, 0, 2).to_vec());
        w.replies
            .push_back(proto::response_bytes(0, 0x0010_0000, 0, 3).to_vec());
        let mut c = Ctrl::new();
        assert_eq!(c.poke(&mut w, Target::Radio0, 21, 5).unwrap().readback, 3);
        assert_eq!(c.skipped, 2);
    }

    #[test]
    fn an_error_bit_fails_the_poke() {
        let mut w = Loop::default();
        let mut r = proto::response_bytes(0, 0x0040_0000, 0, 0);
        r[3] |= 0x10;
        w.replies.push_back(r.to_vec());
        assert_eq!(
            Ctrl::new().poke(&mut w, Target::Core, 16, 0),
            Err(UsrpError::CommandError)
        );
    }

    #[test]
    fn the_spi_set_up_is_written_once_per_device_change() {
        let mut w = Loop::default();
        for s in 0..7 {
            w.replies
                .push_back(proto::response_bytes(s, 0x0040_0000, 0, 0).to_vec());
        }
        let mut c = Ctrl::new();
        c.chip_write(&mut w, 0x009, 0x17).unwrap();
        c.chip_write(&mut w, 0x00A, 0x01).unwrap();
        c.ref_pll_write(&mut w, 0x1F_8193).unwrap();
        let regs: Vec<(u32, u32)> = w.sent.iter().map(|p| (proto::word(p, 2), proto::word(p, 3))).collect();
        assert_eq!(
            regs,
            [
                (8, 49),
                (9, 0x9800_0001),
                (10, 0x8009_1700),
                (10, 0x800A_0100),
                (8, 4999),
                (9, 0x5800_0002),
                (10, 0x1F81_9300)
            ]
        );
    }
}
