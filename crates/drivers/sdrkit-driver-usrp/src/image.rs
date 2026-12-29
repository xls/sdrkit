//! The image files and the exchanges of endpoint 0: the firmware in Intel HEX and its load, the compatibility check
//! of the firmware, the EEPROM, the speed, and the load of the FPGA bitstream.

use crate::error::{ImageKind, UsrpError};
use crate::proto::{self, Eeprom, FwState, Model};
use std::time::Duration;

/// The control transfers of endpoint 0, with the waits between them.
pub trait Ep0 {
    /// A vendor OUT request with `data`.
    ///
    /// # Errors
    ///
    /// The error of the transfer.
    fn out(&mut self, request: u8, value: u16, index: u16, data: &[u8], timeout: Duration) -> Result<(), UsrpError>;
    /// A vendor IN request of `buf.len()` bytes; returns the count the device sent.
    ///
    /// # Errors
    ///
    /// The error of the transfer.
    fn input(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, UsrpError>;
    /// Waits `d`.
    fn sleep(&mut self, d: Duration);
}

/// The waits of the exchanges on endpoint 0.
#[derive(Clone, Debug, PartialEq)]
pub struct Ep0Timing {
    /// The timeout of an ordinary request.
    pub request: Duration,
    /// The timeout of a firmware record, for which the specification sets no limit.
    pub load: Duration,
    /// The timeout of one chunk of the bitstream.
    pub chunk: Duration,
    /// The gap between two state polls.
    pub poll: Duration,
}

impl Default for Ep0Timing {
    /// Requests of 1 s, firmware records of 10 s, bitstream chunks of 5 s, polls every 10 ms.
    fn default() -> Self {
        Ep0Timing {
            request: Duration::from_secs(1),
            load: Duration::from_secs(10),
            chunk: Duration::from_secs(5),
            poll: Duration::from_millis(10),
        }
    }
}

// ---- Firmware ----

/// The lowest and highest addresses of the system RAM of the controller.
const SYSTEM_RAM: std::ops::Range<u32> = 0x4000_0000..0x4008_0000;
/// The most bytes a firmware may load: the size of the system RAM.
const MAX_FIRMWARE_BYTES: usize = 0x8_0000;

/// A firmware in Intel HEX that passed its check: its data records with their addresses, and its entry point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firmware {
    /// The data records in file order: address and bytes.
    pub records: Vec<(u32, Vec<u8>)>,
    /// The entry point.
    pub entry: u32,
}

fn bad_fw(why: impl Into<String>) -> UsrpError {
    UsrpError::BadImage {
        kind: ImageKind::Firmware,
        why: why.into(),
    }
}

impl Firmware {
    /// Reads `text` as Intel HEX: every record must have a valid checksum, only the record types 00, 01, 04 and 05 may
    /// occur, a data record must start on a multiple of 4 and lie in the system RAM or below it (the instruction RAM),
    /// and the file must end with an end record after a start address record.
    ///
    /// # Errors
    ///
    /// [`UsrpError::BadImage`] naming the first rule a line breaks.
    pub fn parse(text: &[u8]) -> Result<Firmware, UsrpError> {
        let text = std::str::from_utf8(text).map_err(|_| bad_fw("it is not a text file"))?;
        let mut upper = 0u32;
        let mut records = Vec::new();
        let mut entry = None;
        let mut total = 0usize;
        let mut ended = false;
        for (n, line) in text.lines().enumerate().map(|(i, l)| (i + 1, l.trim())) {
            if line.is_empty() {
                continue;
            }
            if ended {
                return Err(bad_fw(format!("line {n} follows the end record")));
            }
            let hex = line
                .strip_prefix(':')
                .ok_or_else(|| bad_fw(format!("line {n} does not start with ':'")))?;
            if hex.len() % 2 != 0 || hex.len() < 10 {
                return Err(bad_fw(format!("line {n} is not a record")));
            }
            let bytes: Vec<u8> = (0..hex.len() / 2)
                .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16))
                .collect::<Result<_, _>>()
                .map_err(|_| bad_fw(format!("line {n} has a character that is not hexadecimal")))?;
            let count = usize::from(bytes[0]);
            if bytes.len() != count + 5 {
                return Err(bad_fw(format!("line {n} has a wrong byte count")));
            }
            if bytes.iter().fold(0u8, |s, &b| s.wrapping_add(b)) != 0 {
                return Err(bad_fw(format!("line {n} has a wrong checksum")));
            }
            let addr = u32::from(u16::from_be_bytes([bytes[1], bytes[2]]));
            let data = &bytes[4..4 + count];
            match bytes[3] {
                0x00 => {
                    let at = upper | addr;
                    if !at.is_multiple_of(4) {
                        return Err(bad_fw(format!(
                            "line {n} loads at {at:#x}, which is not a multiple of 4"
                        )));
                    }
                    let end = at.saturating_add(count as u32);
                    if end > SYSTEM_RAM.end || (at < SYSTEM_RAM.start && end > SYSTEM_RAM.start) {
                        return Err(bad_fw(format!(
                            "line {n} loads at {at:#x}, outside the RAM of the controller"
                        )));
                    }
                    total += count;
                    records.push((at, data.to_vec()));
                }
                0x01 => ended = true,
                0x04 if count == 2 => upper = u32::from(u16::from_be_bytes([data[0], data[1]])) << 16,
                0x05 if count == 4 => entry = Some(u32::from_be_bytes([data[0], data[1], data[2], data[3]])),
                t => return Err(bad_fw(format!("line {n} has the record type {t:02X}"))),
            }
        }
        if !ended {
            return Err(bad_fw("it has no end record"));
        }
        let entry = entry.ok_or_else(|| bad_fw("it has no start address record"))?;
        if total == 0 || total > MAX_FIRMWARE_BYTES {
            return Err(bad_fw(format!("it loads {total} bytes")));
        }
        Ok(Firmware { records, entry })
    }

    /// Loads the firmware into a controller without firmware: one request 0xA0 per data record, then the jump to the
    /// entry point. The device leaves the bus while it answers the jump, so an error of that request is not one.
    ///
    /// # Errors
    ///
    /// The error of a data record.
    pub fn load(&self, ep0: &mut dyn Ep0, t: &Ep0Timing) -> Result<(), UsrpError> {
        for (at, data) in &self.records {
            ep0.out(proto::REQ_LOAD, *at as u16, (*at >> 16) as u16, data, t.load)?;
        }
        let _ = ep0.out(
            proto::REQ_LOAD,
            self.entry as u16,
            (self.entry >> 16) as u16,
            &[],
            t.load,
        );
        Ok(())
    }
}

// ---- FPGA image ----

/// The size limits of an FPGA image: no hash list of the images is known, so the driver checks only the size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FpgaLimits {
    /// The fewest bytes.
    pub min: usize,
    /// The most bytes.
    pub max: usize,
}

impl Default for FpgaLimits {
    /// 64 KiB to 16 MiB: a bitstream of a Spartan-6 is some megabytes.
    fn default() -> Self {
        FpgaLimits {
            min: 64 * 1024,
            max: 16 * 1024 * 1024,
        }
    }
}

/// An FPGA image that passed the size check, with its hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fpga {
    /// The bitstream.
    pub bytes: std::sync::Arc<[u8]>,
    /// [`proto::image_hash`] of the bitstream.
    pub hash: u32,
}

impl Fpga {
    /// Takes `bytes` when its size lies within `limits`.
    ///
    /// # Errors
    ///
    /// [`UsrpError::BadImage`] for another size.
    pub fn check(bytes: std::sync::Arc<[u8]>, limits: FpgaLimits) -> Result<Fpga, UsrpError> {
        if !(limits.min..=limits.max).contains(&bytes.len()) {
            return Err(UsrpError::BadImage {
                kind: ImageKind::Fpga,
                why: format!(
                    "it has {} bytes; an FPGA image has {} to {} bytes",
                    bytes.len(),
                    limits.min,
                    limits.max
                ),
            });
        }
        let hash = proto::image_hash(&bytes);
        Ok(Fpga { bytes, hash })
    }
}

/// Reads `n` bytes with an IN request.
fn read_in(
    ep0: &mut dyn Ep0,
    request: u8,
    value: u16,
    index: u16,
    n: usize,
    timeout: Duration,
) -> Result<Vec<u8>, UsrpError> {
    let mut b = vec![0u8; n];
    let got = ep0.input(request, value, index, &mut b, timeout)?;
    b.truncate(got);
    Ok(b)
}

/// Checks the compatibility number of the firmware: the major number must be 8.
///
/// # Errors
///
/// [`UsrpError::FirmwareCompat`] for another number, or the error of the request.
pub fn check_firmware(ep0: &mut dyn Ep0, t: &Ep0Timing) -> Result<(u8, u8), UsrpError> {
    let b = read_in(ep0, proto::REQ_FW_COMPAT, 0, 0, 2, t.request)?;
    let (major, minor) = (b.first().copied().unwrap_or(0), b.get(1).copied().unwrap_or(0));
    if major != proto::FW_COMPAT_MAJOR {
        return Err(UsrpError::FirmwareCompat(major, minor));
    }
    Ok((major, minor))
}

/// The EEPROM fields: the signature at 0, then the block of its layout. `None` for an unknown signature.
///
/// # Errors
///
/// The error of a request.
pub fn read_eeprom(ep0: &mut dyn Ep0, t: &Ep0Timing) -> Result<Option<Eeprom>, UsrpError> {
    let sig = read_in(ep0, proto::REQ_EEPROM_READ, 0, 0, 4, t.request)?;
    if sig.len() < 4 {
        return Ok(None);
    }
    match u32::from_le_bytes([sig[0], sig[1], sig[2], sig[3]]) {
        proto::EEPROM_REV1 => {
            let b = read_in(ep0, proto::REQ_EEPROM_READ, 0, proto::EEPROM_REV1_BLOCK, 46, t.request)?;
            Ok(proto::eeprom_rev1(&b))
        }
        proto::EEPROM_REV0 => {
            let b = read_in(ep0, proto::REQ_EEPROM_READ, 0, proto::EEPROM_REV0_BLOCK, 36, t.request)?;
            Ok(proto::eeprom_rev0(&b))
        }
        _ => Ok(None),
    }
}

/// The USB speed byte of request 0x80: 3 is SuperSpeed.
///
/// # Errors
///
/// The error of the request.
pub fn speed(ep0: &mut dyn Ep0, t: &Ep0Timing) -> Result<u8, UsrpError> {
    Ok(read_in(ep0, proto::REQ_SPEED, 0, 0, 1, t.request)?
        .first()
        .copied()
        .unwrap_or(0))
}

/// Polls request 0x83 every `t.poll` until the state is `want`, at most `tries` times. `fatal` states end the wait.
fn wait_state(
    ep0: &mut dyn Ep0,
    t: &Ep0Timing,
    step: u8,
    want: FwState,
    fatal: &[FwState],
    tries: u32,
) -> Result<(), UsrpError> {
    let mut last = FwState::Undefined;
    for i in 0..tries {
        if i > 0 {
            ep0.sleep(t.poll);
        }
        let b = read_in(ep0, proto::REQ_STATE, 0, 0, 1, t.request)?;
        last = FwState::of(b.first().copied().unwrap_or(0));
        if last == want {
            return Ok(());
        }
        if fatal.contains(&last) {
            break;
        }
    }
    Err(UsrpError::FpgaLoad { step, state: last })
}

/// Loads `fpga` as the specification orders it, unless the firmware holds its hash already, and ends with the reset
/// of the GPIF interface. Returns true if the bitstream was sent.
///
/// # Errors
///
/// [`UsrpError::FpgaLoad`] for a state that does not come, or the error of a request.
pub fn load_fpga(ep0: &mut dyn Ep0, t: &Ep0Timing, fpga: &Fpga) -> Result<bool, UsrpError> {
    let stored = read_in(ep0, proto::REQ_GET_FPGA_HASH, 0, 0, 4, Duration::from_millis(500))?;
    let loaded = stored.len() == 4 && u32::from_le_bytes([stored[0], stored[1], stored[2], stored[3]]) == fpga.hash;
    if !loaded {
        let chunk = if speed(ep0, t)? == 3 { 512 } else { 64 };
        let looped = read_in(ep0, proto::REQ_LOOP, 0, 0, chunk, t.request)?;
        if looped.len() != chunk {
            return Err(UsrpError::FpgaLoad {
                step: 3,
                state: FwState::Undefined,
            });
        }
        ep0.out(proto::REQ_SET_FPGA_HASH, 0, 0, &[0; 4], t.request)?;
        ep0.out(proto::REQ_FPGA_PREPARE, 0, 0, &[0], t.request)?;
        wait_state(ep0, t, 6, FwState::Ready, &[FwState::Error, FwState::Undefined], 500)?;
        ep0.out(proto::REQ_FPGA_START, 0, 0, &[0], t.request)?;
        wait_state(ep0, t, 8, FwState::Configuring, &[], 1000)?;
        for c in fpga.bytes.chunks(chunk) {
            ep0.out(proto::REQ_FPGA_DATA, 0, 0, c, t.chunk)?;
        }
        wait_state(ep0, t, 10, FwState::Running, &[], 500)?;
        ep0.out(proto::REQ_SET_FPGA_HASH, 0, 0, &fpga.hash.to_le_bytes(), t.request)?;
    }
    ep0.out(proto::REQ_GPIF_RESET, 0, 0, &[0; 4], t.request)?;
    Ok(!loaded)
}

/// The model from the product id, and for 0x0020 from the product code of the EEPROM.
///
/// # Errors
///
/// [`UsrpError::UnknownModel`].
pub fn model_of(product: u16, eeprom: Option<&Eeprom>) -> Result<Model, UsrpError> {
    let code = eeprom.map_or(0, |e| e.product_code);
    Model::of_product(product)
        .or_else(|| (product == proto::PRODUCT_B2X0).then(|| Model::of_code(code)).flatten())
        .ok_or(UsrpError::UnknownModel { product, code })
}

/// A firmware in Intel HEX of the data records `records` (address, bytes) and the entry point `entry`, for tests.
pub fn intel_hex(records: &[(u32, &[u8])], entry: u32) -> String {
    fn line(kind: u8, addr: u16, data: &[u8]) -> String {
        let mut b = vec![data.len() as u8, (addr >> 8) as u8, addr as u8, kind];
        b.extend_from_slice(data);
        let sum = b.iter().fold(0u8, |s, &x| s.wrapping_add(x)).wrapping_neg();
        b.push(sum);
        format!(":{}\n", b.iter().map(|x| format!("{x:02X}")).collect::<String>())
    }
    let mut s = String::new();
    let mut upper = None;
    for (at, data) in records {
        if upper != Some(at >> 16) {
            upper = Some(at >> 16);
            s += &line(0x04, 0, &((at >> 16) as u16).to_be_bytes());
        }
        s += &line(0x00, *at as u16, data);
    }
    s += &line(0x05, 0, &entry.to_be_bytes());
    s += &line(0x01, 0, &[]);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_firmware_file_is_read_and_checked() {
        let text = intel_hex(&[(0x4000_3000, &[1, 2, 3, 4]), (0x200, &[5, 6, 7, 8])], 0x4000_3000);
        let fw = Firmware::parse(text.as_bytes()).unwrap();
        assert_eq!(
            fw.records,
            vec![(0x4000_3000, vec![1, 2, 3, 4]), (0x200, vec![5, 6, 7, 8])]
        );
        assert_eq!(fw.entry, 0x4000_3000);

        let bad_sum = text.replacen(":04300000", ":04300001", 1);
        assert!(Firmware::parse(bad_sum.as_bytes())
            .unwrap_err()
            .to_string()
            .contains("checksum"));
        let odd = intel_hex(&[(0x4000_3002, &[1, 2])], 0x4000_3000);
        assert!(Firmware::parse(odd.as_bytes())
            .unwrap_err()
            .to_string()
            .contains("multiple of 4"));
        let high = intel_hex(&[(0x4008_0000, &[1, 2, 3, 4])], 0x4000_3000);
        assert!(Firmware::parse(high.as_bytes())
            .unwrap_err()
            .to_string()
            .contains("outside"));
        let no_end = text.replace(":00000001FF\n", "");
        assert!(Firmware::parse(no_end.as_bytes())
            .unwrap_err()
            .to_string()
            .contains("end record"));
        assert!(Firmware::parse(b"<html>").is_err());
    }

    #[test]
    fn an_fpga_image_is_checked_by_its_size() {
        let limits = FpgaLimits { min: 4, max: 8 };
        assert!(Fpga::check(vec![1u8; 3].into(), limits).is_err());
        let f = Fpga::check(vec![1u8; 4].into(), limits).unwrap();
        assert_eq!(f.hash, proto::image_hash(&[1, 1, 1, 1]));
        assert!(Fpga::check(vec![1u8; 9].into(), limits).is_err());
    }
}
