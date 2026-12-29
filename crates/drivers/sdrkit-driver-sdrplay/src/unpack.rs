//! The stream packets: the header, the values of each packing, the clip count and the counter check.

use crate::proto::Packing;

/// The size of one stream packet.
pub const PACKET: usize = 1024;
/// The size of the header of a packet.
pub const HEADER: usize = 16;
/// The size of the payload of a packet.
pub const PAYLOAD: usize = PACKET - HEADER;

/// The header fields of a packet that the driver reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// The sample counter, modulo 2^32.
    pub counter: u32,
    /// The gain reduction in effect, in dB.
    pub gain_reduction: u8,
}

/// The header of `packet`, which holds at least [`HEADER`] bytes.
pub fn header(packet: &[u8]) -> Header {
    Header {
        counter: u32::from_le_bytes([packet[0], packet[1], packet[2], packet[3]]),
        gain_reduction: packet[4],
    }
}

/// Unpacks the payload of a packet (the bytes after the header) in `packing` into `out` and returns the count of
/// values. 10-bit values come out after their shift. `out` holds at least [`Packing::values`] values.
pub fn values(packing: Packing, payload: &[u8], out: &mut [i16]) -> usize {
    let payload = &payload[..PAYLOAD.min(payload.len())];
    match packing {
        Packing::Bits14 => {
            for (o, c) in out.iter_mut().zip(payload.as_chunks::<2>().0) {
                *o = i16::from_le_bytes(*c);
            }
            payload.len() / 2
        }
        Packing::Bits12 => {
            let mut n = 0;
            for c in payload.as_chunks::<3>().0 {
                let a = i32::from(c[0]) + 256 * i32::from(c[1] & 0x0f);
                let b = i32::from(c[1] >> 4) + 16 * i32::from(c[2]);
                out[n] = signed(a, 12);
                out[n + 1] = signed(b, 12);
                n += 2;
            }
            n
        }
        Packing::Bits10 => {
            let mut n = 0;
            for block in payload.as_chunks::<164>().0.iter().take(6) {
                let codes = u32::from_le_bytes([block[160], block[161], block[162], block[163]]);
                for (q, c) in block[..160].as_chunks::<5>().0.iter().enumerate() {
                    let raw = [
                        i32::from(c[0]) | (i32::from(c[1] & 0x03) << 8),
                        i32::from(c[1] >> 2) | (i32::from(c[2] & 0x0f) << 6),
                        i32::from(c[2] >> 4) | (i32::from(c[3] & 0x3f) << 4),
                        i32::from(c[3] >> 6) | (i32::from(c[4]) << 2),
                    ];
                    for (j, v) in raw.into_iter().enumerate() {
                        let k = q * 4 + j;
                        let code = (codes >> (2 * (k / 8))) & 0x03;
                        let mul = match code {
                            0 => 1,
                            3 => 4,
                            _ => 2,
                        };
                        out[n] = (i32::from(signed(v, 10)) * mul) as i16;
                        n += 1;
                    }
                }
            }
            n
        }
        Packing::Bits8 => {
            for (o, &b) in out.iter_mut().zip(payload) {
                *o = i16::from(b as i8);
            }
            payload.len()
        }
    }
}

/// `v`, a field of `bits` bits, as a two's-complement number.
fn signed(v: i32, bits: u32) -> i16 {
    let half = 1 << (bits - 1);
    (if v >= half { v - 2 * half } else { v }) as i16
}

/// The values of `values` at full scale or beyond: -full scale or less, or full scale - 1 or more.
pub fn clipped(packing: Packing, values: &[i16]) -> usize {
    let fs = packing.full_scale();
    values
        .iter()
        .filter(|&&v| {
            let v = i32::from(v);
            v <= -fs || v >= fs - 1
        })
        .count()
}

/// Appends `values` to `out` as little-endian 16-bit words at the 16-bit full scale of `packing`.
pub fn to_cs16(packing: Packing, values: &[i16], out: &mut Vec<u8>) {
    let fs = packing.full_scale();
    let shift = packing.shift();
    for &v in values {
        let v = (i32::from(v).clamp(-fs, fs - 1) << shift) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// What the counter of a packet says about the packets before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gap {
    /// The first packet after a start, or the packet that follows the last one.
    None,
    /// This many counts (values or value pairs) are missing before this packet.
    Missing(u64),
    /// The counter went back or jumped by more than half its range: extra or reordered data.
    Extra,
}

/// The counter check of one stream: each packet's counter is the previous one plus a fixed step, modulo 2^32.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counter {
    step: u32,
    last: Option<u32>,
}

impl Counter {
    /// A check for packets `step` counts apart. The first packet is not checked.
    pub fn new(step: u32) -> Counter {
        Counter { step, last: None }
    }

    /// Takes the counter of the next packet.
    pub fn next(&mut self, counter: u32) -> Gap {
        let Some(last) = self.last.replace(counter) else {
            return Gap::None;
        };
        let d = counter.wrapping_sub(last);
        if d == self.step {
            Gap::None
        } else if d > self.step && d < 1 << 31 {
            Gap::Missing(u64::from(d - self.step))
        } else {
            Gap::Extra
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(counter: u32, gr: u8, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; PACKET];
        p[..4].copy_from_slice(&counter.to_le_bytes());
        p[4] = gr;
        p[HEADER..HEADER + payload.len()].copy_from_slice(payload);
        p
    }

    #[test]
    fn packet_of_14_bits() {
        let p = packet(7, 40, &[0xd3, 0xfe]);
        assert_eq!(header(&p), Header { counter: 7, gain_reduction: 40 });
        let mut out = [0i16; 1008];
        assert_eq!(values(Packing::Bits14, &p[HEADER..], &mut out), 504);
        assert_eq!(out[0], -301);
    }

    #[test]
    fn packet_of_12_bits() {
        let p = packet(0, 0, &[0x01, 0xf8, 0x7f]);
        let mut out = [0i16; 1008];
        assert_eq!(values(Packing::Bits12, &p[HEADER..], &mut out), 672);
        assert_eq!(&out[..2], &[-2047, 2047]);
    }

    #[test]
    fn packet_of_8_bits() {
        let p = packet(0, 0, &[0x80, 0x7f]);
        let mut out = [0i16; 1008];
        assert_eq!(values(Packing::Bits8, &p[HEADER..], &mut out), 1008);
        assert_eq!(&out[..2], &[-128, 127]);
    }

    /// Writes 10-bit `v` at value position `k` of a block.
    fn put10(block: &mut [u8], k: usize, v: u16) {
        for b in 0..10 {
            if v >> b & 1 == 1 {
                let bit = k * 10 + b;
                block[bit / 8] |= 1 << (bit % 8);
            }
        }
    }

    #[test]
    fn packet_of_10_bits_with_shift_codes() {
        let mut payload = vec![0u8; PAYLOAD];
        for k in [0, 8, 16] {
            put10(&mut payload[..164], k, 5);
        }
        payload[160] = 0x34;
        // A negative value in the second block, group 0, code 0.
        put10(&mut payload[164..328], 1, 0x3ff);
        let p = packet(0, 0, &payload);
        let mut out = [0i16; 1008];
        assert_eq!(values(Packing::Bits10, &p[HEADER..], &mut out), 768);
        assert_eq!((out[0], out[8], out[16]), (5, 10, 20));
        assert_eq!(out[129], -1);
    }

    #[test]
    fn counters_across_the_wrap() {
        let mut c = Counter::new(252);
        assert_eq!(c.next(0xffff_ff9b), Gap::None);
        assert_eq!(c.next(0x0000_0097), Gap::None);
        let mut c = Counter::new(252);
        c.next(0xffff_ff9b);
        assert_eq!(c.next(0x0000_0098), Gap::Missing(1));
        assert_eq!(c.next(0x0000_0010), Gap::Extra);
    }

    #[test]
    fn clipped_values() {
        assert_eq!(clipped(Packing::Bits14, &[8191, -8192, 8190]), 2);
    }

    #[test]
    fn sixteen_bit_full_scale() {
        let mut out = Vec::new();
        to_cs16(Packing::Bits14, &[-8192, 8191], &mut out);
        to_cs16(Packing::Bits8, &[-128], &mut out);
        let w: Vec<i16> = out.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(w, [-32768, 32764, -32768]);
    }
}
