//! The firmware image: its check and its upload to a device without firmware.

use crate::control::{restart, Wire};
use crate::error::SdrplayError;
use crate::proto::{FIRMWARE_CHUNK, FIRMWARE_SHA256, FIRMWARE_SIZE, REQ_FIRMWARE};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// A firmware image that passed its check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firmware(Arc<[u8]>);

impl Firmware {
    /// Takes `image` when it has the size and the SHA-256 of the RSPduo firmware.
    ///
    /// # Errors
    ///
    /// [`SdrplayError::FirmwareSize`] or [`SdrplayError::FirmwareHash`].
    pub fn check(image: Arc<[u8]>) -> Result<Firmware, SdrplayError> {
        Self::check_against(image, FIRMWARE_SIZE, &FIRMWARE_SHA256)
    }

    /// Takes `image` when it has `size` bytes and the SHA-256 `sha`.
    pub(crate) fn check_against(image: Arc<[u8]>, size: usize, sha: &[u8; 32]) -> Result<Firmware, SdrplayError> {
        if image.len() != size {
            return Err(SdrplayError::FirmwareSize { got: image.len() });
        }
        if Sha256::digest(&image[..]).as_slice() != sha {
            return Err(SdrplayError::FirmwareHash);
        }
        Ok(Firmware(image))
    }

    /// A made-up image of any length below 64 KiB, checked against its own hash.
    #[cfg(test)]
    pub(crate) fn made_up(image: Vec<u8>) -> Firmware {
        let (len, sha) = (image.len(), sha256(&image));
        Self::check_against(image.into(), len, &sha).unwrap_or_else(|e| panic!("{e}"))
    }

    /// The bytes of the image.
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The SHA-256 of `data`.
#[cfg(test)]
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Uploads `fw` in chunks of 4096 bytes at their byte offsets, then restarts the device. An error of the restart
/// request is not one: the device leaves the bus while it answers.
///
/// # Errors
///
/// The error of a chunk or of the register write.
pub fn upload(w: &mut dyn Wire, fw: &Firmware) -> Result<(), SdrplayError> {
    for (i, chunk) in fw.bytes().chunks(FIRMWARE_CHUNK).enumerate() {
        let offset = u16::try_from(i * FIRMWARE_CHUNK).map_err(|_| SdrplayError::FirmwareSize {
            got: fw.bytes().len(),
        })?;
        w.out_data(REQ_FIRMWARE, offset, 0, chunk)?;
    }
    restart(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Shape;
    use sdrkit_driver_usb::UsbError;

    /// Records the requests; the restart request fails as the device leaves the bus.
    #[derive(Default)]
    struct Rec(Vec<String>);

    impl Wire for Rec {
        fn out(&mut self, request: u8, value: u16, index: u16) -> Result<(), SdrplayError> {
            self.0.push(format!("{request:02X} {value:04X} {index:04X}"));
            if request == 0x40 {
                return Err(SdrplayError::Usb(UsbError::Unplugged));
            }
            Ok(())
        }
        fn out_data(&mut self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<(), SdrplayError> {
            self.0.push(format!("{request:02X} {value:04X} {index:04X} +{} {:02X}", data.len(), data[0]));
            Ok(())
        }
        fn read_tuner(&mut self) -> Result<[u8; 4], SdrplayError> {
            unreachable!()
        }
        fn alt(&mut self, _: u8) -> Result<(), SdrplayError> {
            unreachable!()
        }
        fn cancel_reads(&mut self) -> Result<(), SdrplayError> {
            unreachable!()
        }
        fn queue_reads(&mut self, _: Shape) -> Result<(), SdrplayError> {
            unreachable!()
        }
    }

    fn upload_of(len: usize) -> Vec<String> {
        let image: Vec<u8> = (0..len).map(|i| (i / FIRMWARE_CHUNK) as u8 + 1).collect();
        let mut rec = Rec::default();
        upload(&mut rec, &Firmware::made_up(image)).unwrap();
        rec.0
    }

    #[test]
    fn test_1_an_image_of_4097_bytes_goes_in_two_chunks() {
        assert_eq!(
            upload_of(4097),
            ["44 0000 0000 +4096 01", "44 1000 0000 +1 02", "41 8008 0000", "40 0001 0000"]
        );
    }

    #[test]
    fn test_2_the_image_of_6115_bytes_goes_in_two_chunks() {
        assert_eq!(
            upload_of(FIRMWARE_SIZE),
            ["44 0000 0000 +4096 01", "44 1000 0000 +2019 02", "41 8008 0000", "40 0001 0000"]
        );
    }

    #[test]
    fn a_file_of_another_size_or_hash_is_refused() {
        assert_eq!(Firmware::check(vec![0; 10].into()), Err(SdrplayError::FirmwareSize { got: 10 }));
        assert_eq!(Firmware::check(vec![0; FIRMWARE_SIZE].into()), Err(SdrplayError::FirmwareHash));
    }
}
