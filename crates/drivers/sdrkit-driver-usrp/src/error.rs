//! The errors of the USRP driver.

use sdrkit_core::NetError;
use sdrkit_driver_core::DriverError;
use sdrkit_driver_usb::{Unavailable, UsbError};

/// The image files a board can need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    /// The firmware of the USB controller (Intel HEX).
    Firmware,
    /// The FPGA image (raw bitstream).
    Fpga,
}

impl std::fmt::Display for ImageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ImageKind::Firmware => "firmware",
            ImageKind::Fpga => "FPGA image",
        })
    }
}

/// A failure of the USRP driver.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum UsrpError {
    /// A USB transfer failed.
    #[error("{0}")]
    Usb(#[from] UsbError),
    /// No attached board matches the address.
    #[error("no USRP B200-family board matches the address")]
    NotFound,
    /// The serial number in the address matches more than one board.
    #[error("the serial number in the address matches {0} boards")]
    Ambiguous(usize),
    /// An image file is needed and the setting is empty.
    #[error("the {model} needs its {kind}: name the file {file} of the maker in the setting {setting}")]
    ImageNeeded {
        /// The model, or "board" before the model is known.
        model: &'static str,
        /// The image.
        kind: ImageKind,
        /// The published file name.
        file: &'static str,
        /// The key of the setting.
        setting: &'static str,
    },
    /// An image file is not usable.
    #[error("the {kind} file is not usable: {why}")]
    BadImage {
        /// The image.
        kind: ImageKind,
        /// What is wrong.
        why: String,
    },
    /// A setting names a file, but the driver has no storage to read it from.
    #[error("the driver has no storage to read the image files from")]
    NoStorage,
    /// The board did not come back after the firmware load.
    #[error("the board did not come back after its firmware load")]
    NotBack,
    /// The firmware has another major compatibility number.
    #[error("the firmware reports compatibility {0}.{1}; the driver takes {major}.x", major = crate::proto::FW_COMPAT_MAJOR)]
    FirmwareCompat(u8, u8),
    /// The model of the board could not be told from its ids and EEPROM.
    #[error("the model of the board is not known (product id {product:#06x}, product code {code:#06x})")]
    UnknownModel {
        /// The USB product id.
        product: u16,
        /// The product code of the EEPROM.
        code: u16,
    },
    /// The firmware reported a state the FPGA load does not expect.
    #[error("the FPGA load failed in step {step}: the firmware state is {state:?}")]
    FpgaLoad {
        /// The step of the load sequence.
        step: u8,
        /// The last state read.
        state: crate::proto::FwState,
    },
    /// The FPGA reports another signature or compatibility number.
    #[error("the FPGA reports {signature:#010x} compatibility {major}; the {model} needs {want}")]
    FpgaCompat {
        /// The model.
        model: &'static str,
        /// Word 4 of the readback.
        signature: u32,
        /// The major number read.
        major: u16,
        /// The major number needed.
        want: u16,
    },
    /// A control response did not come.
    #[error("no response to a control packet")]
    NoResponse,
    /// A control response has its error bit set.
    #[error("the FPGA answered a control packet with an error")]
    CommandError,
    /// A self test of the board failed.
    #[error("the {0} test of the board failed")]
    SelfTest(&'static str),
    /// The chip did not report a calibration or lock within its wait.
    #[error("the radio chip timed out waiting for {0}")]
    ChipTimeout(&'static str),
    /// The chip is not an AD9361 or AD9364.
    #[error("the radio chip answers product id {0:#04x}")]
    ChipId(u8),
    /// A setting value the board does not take. Nothing was sent.
    #[error("the board does not take this {0}")]
    Refused(&'static str),
    /// The receive stream stopped.
    #[error("the board stopped streaming")]
    StoppedStreaming,
}

impl UsrpError {
    /// The lasting reason to report to the host, if the error is one of the reasons of [`Unavailable`].
    pub fn unavailable(&self) -> Option<Unavailable> {
        match self {
            UsrpError::Usb(e) => e.unavailable(),
            UsrpError::NotFound => Some(Unavailable::NotFound),
            _ => None,
        }
    }

    /// True if the board left the bus.
    pub fn unplugged(&self) -> bool {
        matches!(self, UsrpError::Usb(UsbError::Unplugged | UsbError::NoDevice))
    }
}

impl From<UsrpError> for DriverError {
    /// An unplug and a board that does not come back are a closed link, so the runner opens it again; a stream stop is
    /// a timed-out link; a busy board is [`DriverError::Busy`]; a lasting reason of the system is
    /// [`DriverError::Unavailable`]; every other error keeps its type in [`DriverError::Driver`].
    fn from(e: UsrpError) -> DriverError {
        match e {
            UsrpError::Usb(UsbError::Unplugged | UsbError::NoDevice) | UsrpError::NotBack => {
                DriverError::Net(NetError::Closed)
            }
            UsrpError::Usb(UsbError::Timeout) | UsrpError::StoppedStreaming | UsrpError::NoResponse => {
                DriverError::Net(NetError::TimedOut)
            }
            UsrpError::Usb(UsbError::Busy) => DriverError::Busy,
            e => e
                .unavailable()
                .and_then(|u| sdrkit_driver_core::Unavailable::error_of_key(u.key()))
                .unwrap_or_else(|| DriverError::driver(e)),
        }
    }
}
