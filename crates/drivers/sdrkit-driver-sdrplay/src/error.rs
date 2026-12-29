//! The errors of the RSPduo driver.

use crate::proto::{FIRMWARE_SHA256, FIRMWARE_SIZE};
use sdrkit_core::NetError;
use sdrkit_driver_core::DriverError;
use sdrkit_driver_usb::{Unavailable, UsbError};

/// The SHA-256 of the firmware image as text.
pub fn firmware_sha256_text() -> String {
    FIRMWARE_SHA256.iter().map(|b| format!("{b:02x}")).collect()
}

/// A failure of the RSPduo driver.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SdrplayError {
    /// A USB transfer failed.
    #[error("{0}")]
    Usb(#[from] UsbError),
    /// No attached RSPduo matches the address.
    #[error("no RSPduo matches the address")]
    NotFound,
    /// The serial number in the address matches more than one device.
    #[error("the serial number in the address matches {0} RSPduo devices")]
    Ambiguous(usize),
    /// The device has no firmware and none was given.
    #[error(
        "this RSPduo needs its firmware file: a file of {} bytes with SHA-256 {}; name it in the setting firmware \
         or give it to the host",
        FIRMWARE_SIZE,
        firmware_sha256_text()
    )]
    FirmwareNeeded,
    /// The firmware file has the wrong size.
    #[error("the firmware file has {got} bytes; the RSPduo needs {} bytes", FIRMWARE_SIZE)]
    FirmwareSize {
        /// The size of the file.
        got: usize,
    },
    /// The firmware file has the wrong SHA-256.
    #[error("the firmware file is not the RSPduo firmware: its SHA-256 is not {}", firmware_sha256_text())]
    FirmwareHash,
    /// The setting firmware names a file, but the driver has no storage to read it from.
    #[error("the driver has no storage to read the firmware file from")]
    NoStorage,
    /// The device did not come back with its firmware within the wait.
    #[error("the RSPduo did not come back after its firmware upload or restart")]
    NotBack,
    /// The tuner reading is outside the calibration rule; no calibration words were sent.
    #[error("the tuner reading {0:02x?} is outside the calibration rule")]
    Calibration([u8; 4]),
    /// The endpoint stalled at the stream start: the device was restarted.
    #[error("the stream endpoint stalled at the start; the RSPduo was restarted")]
    Restarted,
    /// No packet arrived for the time of the watchdog.
    #[error("the device stopped streaming")]
    StoppedStreaming,
    /// A setting value that the specification does not give. Nothing was sent.
    #[error("the RSPduo does not take {0}")]
    Refused(crate::control::Refusal),
    /// A control reply shorter than the request asked for.
    #[error("the RSPduo answered request {request:#04x} with {got} bytes")]
    ShortReply {
        /// The request.
        request: u8,
        /// The bytes that came.
        got: usize,
    },
}

impl SdrplayError {
    /// The lasting reason to report to the host, or `None` when the error is not one of the reasons of
    /// [`Unavailable`].
    pub fn unavailable(&self) -> Option<Unavailable> {
        match self {
            SdrplayError::Usb(e) => e.unavailable(),
            SdrplayError::NotFound => Some(Unavailable::NotFound),
            _ => None,
        }
    }

    /// True if the device left the bus.
    pub fn unplugged(&self) -> bool {
        matches!(
            self,
            SdrplayError::Usb(UsbError::Unplugged | UsbError::NoDevice)
        )
    }
}

impl From<SdrplayError> for DriverError {
    /// An unplug, a restart and a stream stop are a closed or timed-out link, so the runner opens the device again; a
    /// busy device is [`DriverError::Busy`]; a lasting reason of the system is [`DriverError::Unavailable`]; every
    /// other error keeps its type in [`DriverError::Driver`].
    fn from(e: SdrplayError) -> DriverError {
        match e {
            SdrplayError::Usb(UsbError::Unplugged | UsbError::NoDevice)
            | SdrplayError::Restarted
            | SdrplayError::NotBack => DriverError::Net(NetError::Closed),
            SdrplayError::Usb(UsbError::Timeout) | SdrplayError::StoppedStreaming => {
                DriverError::Net(NetError::TimedOut)
            }
            SdrplayError::Usb(UsbError::Busy) => DriverError::Busy,
            e => e
                .unavailable()
                .and_then(|u| sdrkit_driver_core::Unavailable::error_of_key(u.key()))
                .unwrap_or_else(|| DriverError::driver(e)),
        }
    }
}
