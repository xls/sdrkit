// A model of a working board behind the control endpoints, and builders of script lines for the scripted bus. The
// file is included by the unit tests of the crate and by the tests in tests/, each with `usrp` naming the crate.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::time::Duration;
use usrp::ctrl::Wire;
use usrp::proto::{self, Target};
use usrp::UsrpError;

/// A made-up serial number.
pub const SERIAL: &str = "3XYZ0001";

/// The bytes of `b` as hexadecimal text.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The FPGA and the radio chip of a working board: every control packet is answered, the readbacks return what a
/// board that passes its self tests returns, and the chip registers read back what was written with the calibration
/// bits done. Each packet is kept with its response.
pub struct FpgaModel {
    /// The model of the board.
    pub model: proto::Model,
    /// The packets sent, with their responses, in order.
    pub log: Vec<(Vec<u8>, [u8; 24])>,
    pending: VecDeque<[u8; 24]>,
    seq: [u16; 3],
    select: [u32; 3],
    regs: [HashMap<u32, u32>; 3],
    /// The registers of the chip.
    pub chip: HashMap<u16, u8>,
    spi_rx: u32,
    /// The time that radio 0 reads back (the time self test).
    pub ticks: u64,
}

impl FpgaModel {
    /// A board of `model` whose time self test reads `ticks`.
    pub fn new(model: proto::Model, ticks: u64) -> FpgaModel {
        FpgaModel {
            model,
            log: Vec::new(),
            pending: VecDeque::new(),
            seq: [0; 3],
            select: [0; 3],
            regs: Default::default(),
            chip: HashMap::new(),
            spi_rx: 0,
            ticks,
        }
    }

    /// The (target, register, data) of every packet sent.
    pub fn writes(&self) -> Vec<(Target, u32, u32)> {
        self.log
            .iter()
            .map(|(p, _)| {
                let t = match proto::word(p, 1) {
                    0x10 => Target::Radio0,
                    0x20 => Target::Radio1,
                    _ => Target::Core,
                };
                (t, proto::word(p, 2), proto::word(p, 3))
            })
            .collect()
    }

    /// The packets sent from `from` on, as script lines on device `dev`, and their responses.
    pub fn lines(&self, dev: u64, from: usize) -> (String, Vec<Vec<u8>>) {
        let mut s = String::new();
        let mut r = Vec::new();
        for (p, resp) in &self.log[from..] {
            let _ = writeln!(s, "bout {dev} 04 {}", hex(p));
            r.push(resp.to_vec());
        }
        (s, r)
    }
}

impl Wire for FpgaModel {
    fn send(&mut self, packet: &[u8]) -> Result<(), UsrpError> {
        let h = proto::Header::of(proto::word(packet, 0));
        let target = match proto::word(packet, 1) {
            0x10 => Target::Radio0,
            0x20 => Target::Radio1,
            0x40 => Target::Core,
            sid => panic!("a control packet to SID {sid:#x}"),
        };
        let i = target.index();
        assert_eq!(h.seq, self.seq[i], "sequence of {target:?}");
        assert_eq!(h.len, 16);
        self.seq[i] = (self.seq[i] + 1) & 0xFFF;
        let (reg, data) = (proto::word(packet, 2), proto::word(packet, 3));
        self.regs[i].insert(reg, data);
        let core_ctrl = self.regs[Target::Core.index()].get(&proto::CORE_SPI_CTRL).copied();
        if target == Target::Core && reg == proto::CORE_SPI_DATA && core_ctrl == Some(proto::SPI_CTRL_CHIP) {
            let word = data >> 8;
            let addr = ((word >> 8) & 0x3FF) as u16;
            if word & 0x80_0000 != 0 {
                self.chip.insert(addr, word as u8);
            } else {
                self.spi_rx = u32::from(model_read(&self.chip, addr));
            }
        }
        let mut readback = 0u64;
        if reg == proto::READBACK {
            self.select[i] = data;
            let radio = |r: u32| u64::from(self.regs[i].get(&r).copied().unwrap_or(0));
            readback = match (target, data) {
                (Target::Core, 0) => {
                    (u64::from(proto::CORE_SIGNATURE) << 32) | (u64::from(self.model.fpga_compat()) << 16)
                }
                (Target::Core, 1) => u64::from(self.spi_rx),
                (Target::Core, 2) => 1,
                (Target::Core, 3) => 3,
                (_, 0) => radio(proto::RADIO_TEST),
                (_, 1) => self.ticks,
                (_, 3) => radio(proto::RADIO_IDLE_WORD),
                _ => 0,
            };
        }
        let resp = proto::response_bytes(h.seq, target.sid().rotate_left(16), 0, readback);
        self.log.push((packet.to_vec(), resp));
        self.pending.push_back(resp);
        Ok(())
    }

    fn receive(&mut self, buf: &mut [u8; 64]) -> Result<usize, UsrpError> {
        let r = self.pending.pop_front().ok_or(UsrpError::NoResponse)?;
        buf[..24].copy_from_slice(&r);
        Ok(24)
    }

    fn sleep(&mut self, _: Duration) {}
}

/// The EEPROM reads of a board with layout revision 1, `product_code`, board revision `rev` and [`SERIAL`].
pub fn eeprom_lines(dev: u64, product_code: u16, rev: u16) -> String {
    let mut b = vec![0u8; 46];
    b[0..2].copy_from_slice(&0xB200u16.to_le_bytes());
    b[2] = 1;
    b[4] = 1;
    b[10..12].copy_from_slice(&rev.to_le_bytes());
    b[12..14].copy_from_slice(&product_code.to_le_bytes());
    b[14..22].copy_from_slice(b"MyBoard\0");
    b[37..37 + SERIAL.len()].copy_from_slice(SERIAL.as_bytes());
    format!(
        "in {dev} c0 bb 0000 0000 4 -> {}\nin {dev} c0 bb 0000 7f00 46 -> {}\n",
        hex(&proto::EEPROM_REV1.to_le_bytes()),
        hex(&b)
    )
}

/// The open of a board with its firmware running: the compatibility, the claims and the EEPROM.
pub fn open_lines(dev: u64, product_code: u16, rev: u16) -> String {
    format!(
        "open {dev}\nin {dev} c0 15 0000 0000 2 -> 0801\nclaim {dev} 2\nclaim {dev} 3\nclaim {dev} 4\n{}",
        eeprom_lines(dev, product_code, rev)
    )
}

/// The FPGA steps of a board that holds `image` already: the hash, the GPIF reset and the speed byte `speed`.
pub fn fpga_loaded_lines(dev: u64, image: &[u8], speed: u8) -> String {
    format!(
        "in {dev} c0 1d 0000 0000 4 -> {}\nout {dev} 40 72 0000 0000 00000000\nin {dev} c0 80 0000 0000 1 -> {speed:02x}\n",
        hex(&proto::image_hash(image).to_le_bytes())
    )
}

/// The FPGA load of `image` at high speed (chunks of 64 bytes), then the speed byte 2.
pub fn fpga_load_lines(dev: u64, image: &[u8]) -> String {
    let mut s = format!(
        "in {dev} c0 1d 0000 0000 4 -> 00000000\nin {dev} c0 80 0000 0000 1 -> 02\n\
         in {dev} c0 22 0000 0000 64 -> {}\nout {dev} 40 1c 0000 0000 00000000\nout {dev} 40 55 0000 0000 00\n\
         in {dev} c0 83 0000 0000 1 -> 03\nin {dev} c0 83 0000 0000 1 -> 01\nout {dev} 40 02 0000 0000 00\n\
         in {dev} c0 83 0000 0000 1 -> 02\n",
        hex(&[0xA5; 64])
    );
    for c in image.chunks(64) {
        let _ = writeln!(s, "out {dev} 40 12 0000 0000 {}", hex(c));
    }
    let _ = write!(
        s,
        "in {dev} c0 83 0000 0000 1 -> 04\nout {dev} 40 1c 0000 0000 {}\nout {dev} 40 72 0000 0000 00000000\n\
         in {dev} c0 80 0000 0000 1 -> 02\n",
        hex(&proto::image_hash(image).to_le_bytes())
    );
    s
}

/// A receive data packet of radio 0 with `seq`, `time` and the samples `first`, `first` + 1, ... as I, with Q = -I.
pub fn data_packet(seq: u16, time: u64, first: i16, n: usize) -> Vec<u8> {
    let h = proto::Header {
        kind: proto::TYPE_DATA,
        has_time: true,
        flag: false,
        seq,
        len: (16 + 4 * n) as u16,
    };
    let mut p = Vec::with_capacity(16 + 4 * n + 4);
    for w in [h.word(), proto::RX_SID_RADIO0, (time >> 32) as u32, time as u32] {
        p.extend_from_slice(&w.to_le_bytes());
    }
    for k in 0..n {
        let i = first.wrapping_add(k as i16);
        p.extend_from_slice(&i.wrapping_neg().to_le_bytes());
        p.extend_from_slice(&i.to_le_bytes());
    }
    if p.len() % 8 != 0 {
        p.extend_from_slice(&[0; 4]);
    }
    p
}

/// The 16-bit I/Q bytes of [`data_packet`].
pub fn iq_of(first: i16, n: usize) -> Vec<u8> {
    (0..n)
        .flat_map(|k| {
            let i = first.wrapping_add(k as i16);
            [i.to_le_bytes(), i.wrapping_neg().to_le_bytes()].concat()
        })
        .collect()
}

/// A receive error packet of radio 0 with `seq`, `time` and `code`.
pub fn error_packet(seq: u16, time: u64, code: u8) -> Vec<u8> {
    let h = proto::Header {
        kind: proto::TYPE_COMMAND,
        has_time: true,
        flag: false,
        seq,
        len: 24,
    };
    let mut p = Vec::new();
    for w in [h.word(), proto::RX_SID_RADIO0, (time >> 32) as u32, time as u32, u32::from(code), 0] {
        p.extend_from_slice(&w.to_le_bytes());
    }
    p
}

/// The value a register model reads: the last write, with the calibration bits of 0x016 clear, the locks and done
/// bits set, the state machine in the state last forced, and the product id of an AD9361.
pub fn model_read(regs: &std::collections::HashMap<u16, u8>, reg: u16) -> u8 {
    let v = regs.get(&reg).copied().unwrap_or(0);
    match reg {
        0x037 => 0x0A,
        0x016 => 0,
        0x05E | 0x244 => v | 0x80,
        0x247 => v | 0x02,
        0x017 => match regs.get(&0x014).copied().unwrap_or(0) {
            x if x & 0x20 != 0 && x & 0x04 == 0 => 0x0A,
            _ => 0x05,
        },
        _ => v,
    }
}
