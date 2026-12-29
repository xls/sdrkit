//! The worked byte sequences of section 11 of the specification, through the framing, the control channel, the board
//! and the requests of endpoint 0.

use sdrkit_driver_usrp::board::Board;
use sdrkit_driver_usrp::ctrl::{Ctrl, Wire};
use sdrkit_driver_usrp::image::{self, Ep0, Ep0Timing, Fpga, FpgaLimits};
use sdrkit_driver_usrp::proto::{self, Model, RxPacket, Target};
use sdrkit_driver_usrp::UsrpError;
use std::collections::VecDeque;
use std::time::Duration;

/// Bytes from text such as `10 00 00 80 | 10 00 00 00`.
fn bytes(s: &str) -> Vec<u8> {
    s.split([' ', '|', ','])
        .filter(|t| !t.is_empty())
        .map(|t| u8::from_str_radix(t, 16).unwrap())
        .collect()
}

/// Records the packets sent; answers each with the next queued response, or with a plain acknowledgement.
#[derive(Default)]
struct Rec {
    sent: Vec<Vec<u8>>,
    replies: VecDeque<Vec<u8>>,
}

impl Wire for Rec {
    fn send(&mut self, packet: &[u8]) -> Result<(), UsrpError> {
        self.sent.push(packet.to_vec());
        Ok(())
    }
    fn receive(&mut self, buf: &mut [u8; 64]) -> Result<usize, UsrpError> {
        let r = match self.replies.pop_front() {
            Some(r) => r,
            None => {
                let p = self.sent.last().unwrap();
                let h = proto::Header::of(proto::word(p, 0));
                proto::response_bytes(h.seq, proto::word(p, 1).rotate_left(16), 0, 0).to_vec()
            }
        };
        buf[..r.len()].copy_from_slice(&r);
        Ok(r.len())
    }
    fn sleep(&mut self, _: Duration) {}
}

#[test]
fn a_register_write_and_its_acknowledgement() {
    let mut w = Rec::default();
    w.replies.push_back(bytes(
        "18 00 00 A0 | 00 00 10 00 | 00 00 00 00 | 56 34 12 00 | 00 00 00 00 | 00 00 00 00",
    ));
    let r = Ctrl::new().poke(&mut w, Target::Radio0, 21, 0x1234_5678).unwrap();
    assert_eq!(
        w.sent[0],
        bytes("10 00 00 80 | 10 00 00 00 | 15 00 00 00 | 78 56 34 12")
    );
    assert_eq!(r.time, 0x12_3456);
    assert_eq!(r.header.seq, 0);
}

#[test]
fn the_readback_of_the_fpga_compatibility() {
    let mut w = Rec::default();
    let mut c = Ctrl::new();
    c.poke(&mut w, Target::Core, proto::CORE_OUTPUTS, 0).unwrap();
    w.replies.push_back(bytes(
        "18 00 01 A0 | 00 00 40 00 | 00 00 00 00 | 00 00 00 00 | 5E BA E0 AC | 00 00 10 00",
    ));
    let rb = c.peek64(&mut w, Target::Core, proto::CORE_RB_COMPAT).unwrap();
    assert_eq!(
        w.sent[1],
        bytes("10 00 01 80 | 40 00 00 00 | 20 00 00 00 | 00 00 00 00")
    );
    assert_eq!((rb >> 32) as u32, proto::CORE_SIGNATURE);
    assert_eq!((rb >> 16) as u16, Model::B210.fpga_compat());
}

#[test]
fn a_chip_register_write_and_read_over_spi() {
    let mut w = Rec::default();
    let mut c = Ctrl::new();
    c.chip_write(&mut w, 0x009, 0x17).unwrap();
    // The divider, then the control word and the data word of the table.
    assert_eq!(&w.sent[0][8..], bytes("08 00 00 00, 31 00 00 00"));
    assert_eq!(&w.sent[1][8..], bytes("09 00 00 00, 01 00 00 98"));
    assert_eq!(&w.sent[2][8..], bytes("0A 00 00 00, 00 17 09 80"));
    // A read: register 10 with the read word, then select 1, whose word 5 holds the value.
    w.replies
        .push_back(proto::response_bytes(3, 0x0040_0000, 0, 0).to_vec());
    w.replies
        .push_back(proto::response_bytes(4, 0x0040_0000, 0, 0x5A).to_vec());
    assert_eq!(c.chip_read(&mut w, 0x017).unwrap(), 0x5A);
    assert_eq!(proto::word(&w.sent[3], 2), 10);
    assert_eq!(proto::word(&w.sent[3], 3), 0x0017_0000);
    assert_eq!((proto::word(&w.sent[4], 2), proto::word(&w.sent[4], 3)), (32, 1));
}

#[test]
fn the_receive_start_and_stop() {
    assert_eq!(
        proto::control_packet(5, Target::Radio0, 96, proto::RX_START_NOW).to_vec(),
        bytes("10 00 05 80, 10 00 00 00, 60 00 00 00, 01 00 00 E0")
    );
    assert_eq!(
        proto::control_packet(6, Target::Radio0, 97, 0).to_vec(),
        bytes("10 00 06 80, 10 00 00 00, 61 00 00 00, 00 00 00 00")
    );
    assert_eq!(
        proto::control_packet(7, Target::Radio0, 98, 0).to_vec(),
        bytes("10 00 07 80, 10 00 00 00, 62 00 00 00, 00 00 00 00")
    );
    // The board sends the stream set-up, the front end, then the three packets; the stop has 0x90000000.
    let mut w = Rec::default();
    let mut b = Board::new(Model::B210, 4);
    b.start(&mut w).unwrap();
    let regs: Vec<(u32, u32)> = w.sent.iter().map(|p| (proto::word(p, 2), proto::word(p, 3))).collect();
    assert_eq!(&regs[..3], [(136, 0), (100, 0x7F8), (101, 0xA0)]);
    assert_eq!(&regs[3..7], [(12, 0x48), (13, 0x4C), (14, 0x48), (15, 0x4C)]);
    assert_eq!(&regs[7..], [(96, 0xE000_0001), (97, 0), (98, 0)]);
    b.stop(&mut w).unwrap();
    assert_eq!(&w.sent[10][12..], bytes("00 00 00 90"));
}

#[test]
fn the_receive_data_packet_header() {
    let mut p = bytes("F0 1F 05 20 | A0 00 00 00 | 01 00 00 00 | 89 67 45 23 | 10 00 F0 FF");
    p.resize(8176, 0);
    let (packet, taken) = proto::rx_packet(&p).unwrap();
    assert_eq!(taken, 8176);
    let RxPacket::Data {
        seq,
        end_of_burst,
        sid,
        time,
        samples,
    } = packet
    else {
        panic!("{packet:?}");
    };
    assert_eq!((seq, end_of_burst, sid, time), (5, false, 0xA0, Some(0x1_2345_6789)));
    assert_eq!(samples.len(), 2040 * 4);
    let mut iq = Vec::new();
    proto::sc16_to_iq(&samples[..4], &mut iq);
    assert_eq!(
        (i16::from_le_bytes([iq[0], iq[1]]), i16::from_le_bytes([iq[2], iq[3]])),
        (-16, 16)
    );
}

#[test]
fn the_receive_overflow_packet() {
    let p = bytes("18 00 08 A0 | A0 00 00 00 | 00 00 00 00 | 00 24 F4 00 | 08 00 00 00 | 00 00 00 00");
    let (packet, taken) = proto::rx_packet(&p).unwrap();
    assert_eq!(taken, 24);
    assert_eq!(
        packet,
        RxPacket::Error {
            seq: 8,
            sid: 0xA0,
            time: 0xF4_2400,
            code: proto::RX_ERR_OVERFLOW
        }
    );
}

/// Records the setup packets of endpoint 0 in wire order and answers from a queue.
#[derive(Default)]
struct Setups {
    log: Vec<(Vec<u8>, Vec<u8>)>,
    replies: VecDeque<Vec<u8>>,
}

impl Ep0 for Setups {
    fn out(&mut self, request: u8, value: u16, index: u16, data: &[u8], _: Duration) -> Result<(), UsrpError> {
        let mut s = vec![0x40, request];
        for v in [value, index, data.len() as u16] {
            s.extend_from_slice(&v.to_le_bytes());
        }
        self.log.push((s, data.to_vec()));
        Ok(())
    }
    fn input(&mut self, request: u8, value: u16, index: u16, buf: &mut [u8], _: Duration) -> Result<usize, UsrpError> {
        let mut s = vec![0xC0, request];
        for v in [value, index, buf.len() as u16] {
            s.extend_from_slice(&v.to_le_bytes());
        }
        let r = self.replies.pop_front().unwrap();
        buf[..r.len()].copy_from_slice(&r);
        self.log.push((s, r.clone()));
        Ok(r.len())
    }
    fn sleep(&mut self, _: Duration) {}
}

#[test]
fn the_firmware_query_and_the_fpga_state_poll() {
    let t = Ep0Timing::default();
    let mut e = Setups::default();
    e.replies.extend([vec![0x08, 0x01], vec![0x03]]);
    assert_eq!(image::check_firmware(&mut e, &t).unwrap(), (8, 1));
    assert_eq!(image::speed(&mut e, &t).unwrap(), 3);
    assert_eq!(e.log[0].0, bytes("C0 15 00 00 00 00 02 00"));
    assert_eq!(e.log[1].0, bytes("C0 80 00 00 00 00 01 00"));

    let fpga = Fpga::check(vec![7u8; 600].into(), FpgaLimits { min: 1, max: 1000 }).unwrap();
    let mut e = Setups::default();
    e.replies.extend([
        vec![0; 4],
        vec![0x03],
        vec![0xEE; 512],
        vec![0x01],
        vec![0x02],
        vec![0x04],
    ]);
    assert!(image::load_fpga(&mut e, &t, &fpga).unwrap());
    let polls: Vec<&(Vec<u8>, Vec<u8>)> = e.log.iter().filter(|(s, _)| s[1] == proto::REQ_STATE).collect();
    assert_eq!(polls.len(), 3);
    assert_eq!(polls[2].0, bytes("C0 83 00 00 00 00 01 00"));
    assert_eq!(polls[2].1, [0x04]);
    // Two chunks of 512 bytes at SuperSpeed, the hash, then the GPIF reset.
    assert_eq!(e.log.iter().filter(|(s, _)| s[1] == proto::REQ_FPGA_DATA).count(), 2);
    let last = e.log.last().unwrap();
    assert_eq!(last.0, bytes("40 72 00 00 00 00 04 00"));
    assert_eq!(last.1, [0, 0, 0, 0]);
    let hash = &e.log[e.log.len() - 2];
    assert_eq!(
        (hash.0[1], hash.1.clone()),
        (proto::REQ_SET_FPGA_HASH, fpga.hash.to_le_bytes().to_vec())
    );

    // A board that holds the image: the hash read, then the GPIF reset alone.
    let mut e = Setups::default();
    e.replies.push_back(fpga.hash.to_le_bytes().to_vec());
    assert!(!image::load_fpga(&mut e, &t, &fpga).unwrap());
    assert_eq!(e.log.len(), 2);
}
