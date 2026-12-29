//! The driver of the Ettus USRP B200, B210, B200mini and B205mini over USB: receive on one channel (radio 0) as
//! 16-bit I/Q, from 50 MHz to 6 GHz, about 4 kS/s to 61.44 MS/s. It never enables a transmit chain.
//!
//! EXPERIMENTAL: built from the specification of the USB protocol, never run on a radio.
//!
//! Addresses: `usrp:` (the first free board), `usrp:<serial>` (the serial number or its last characters), `usrp:#<n>`
//! (the n-th board of the bus listing, from 0), `usrp:@<bus>-<port path>`, which also opens a controller that shows
//! only the generic ids of its chip. The scheme `usb:usrp:` is taken too.
//!
//! The firmware of the USB controller and the FPGA image are files of the maker that the user puts in the storage of
//! the host and names in the settings [`FIRMWARE`] and [`FPGA_IMAGE`]. A board without firmware gets it when it opens;
//! the FPGA image is loaded unless the firmware reports that it holds it.

#![warn(missing_docs)]

pub mod board;
pub mod chip;
mod chip_tables;
pub mod ctrl;
mod error;
pub mod image;
pub mod proto;
mod radio;
mod select;

pub use error::{ImageKind, UsrpError};
pub use select::{is_usrp, state, DeviceState, Selector};

use crate::board::{Board, BoardTiming};
use crate::image::{Ep0Timing, Firmware, Fpga, FpgaLimits};
use crate::proto::Model;
use crate::radio::{lock, Ctl, Hooks, Link, UsbEp0, UsbWire, UsrpRadio};
use sdrkit_core::publish::field;
use sdrkit_core::{Setting, SettingSet, Storage, StorePath, Values};
use sdrkit_driver_core::net::Abort;
use sdrkit_driver_core::runner::{Notices, Opener, RunnerConfig, StreamRunner};
use sdrkit_driver_core::{
    form, own_id, AddressPart, DriverDescriptor, DriverError, Source, SourceDriver, StreamFormat, Syntax,
};
use sdrkit_driver_usb::{UsbBus, UsbDevice, UsbDeviceInfo, UsbFamily};
use sdrkit_graph::stream::{Kind, SampleType};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The key of the driver kind.
pub const KEY: &str = "usrp";

/// The timings and transfer sizes of the driver.
#[derive(Clone, Debug, PartialEq)]
pub struct Timing {
    /// The waits of the requests of endpoint 0.
    pub ep0: Ep0Timing,
    /// The waits of the bring-up.
    pub board: BoardTiming,
    /// The timeout of a control packet on endpoint 0x04.
    pub control: Duration,
    /// The wait for the response to a control packet.
    pub ack: Duration,
    /// The wait after the firmware load before the bus is listed.
    pub firmware_settle: Duration,
    /// How long the driver looks for the board after its firmware load.
    pub firmware_search: Duration,
    /// How often the bus is listed during that search.
    pub ready_poll: Duration,
    /// How long the packets that wait on endpoints 0x88 and 0x86 are read and dropped when they open. 0 reads none.
    pub drain: Duration,
    /// The longest wait of one bulk read; the read loop looks for a stop between reads.
    pub read_slice: Duration,
    /// No packet for this long ends the stream: "the board stopped streaming".
    pub watchdog: Duration,
    /// The gap between attempts to open the board again after it left.
    pub reconnect_gap: Duration,
    /// The size of one bulk read of endpoint 0x86.
    pub read_size: usize,
    /// The bulk reads kept queued.
    pub reads_queued: usize,
}

impl Default for Timing {
    /// Control packets of 1 s with responses within 2 s, 1 s after a firmware load and a search of 3 s polled every
    /// 100 ms, a drain of 50 ms, reads of 50 ms, a watchdog of 1 s, a reopen every second, 16 queued reads of 16 KiB.
    fn default() -> Self {
        Timing {
            ep0: Ep0Timing::default(),
            board: BoardTiming::default(),
            control: Duration::from_secs(1),
            ack: Duration::from_secs(2),
            firmware_settle: Duration::from_secs(1),
            firmware_search: Duration::from_secs(3),
            ready_poll: Duration::from_millis(100),
            drain: Duration::from_millis(50),
            read_slice: Duration::from_millis(50),
            watchdog: Duration::from_secs(1),
            reconnect_gap: Duration::from_secs(1),
            read_size: 16_384,
            reads_queued: 16,
        }
    }
}

// ---- Settings ----

sdrkit_core::choice_enum! {
    /// The receive antenna of radio 0.
    pub enum Antenna {
        /// The RX2 connector.
        Rx2 = ("rx2", "RX2"),
        /// The TX/RX connector, used for receive only.
        TxRx = ("txrx", "TX/RX"),
    }
}

/// The master clock. 0 chooses it from the sample rate.
pub const MASTER_CLOCK: Setting<field::Hz> = Setting::new("master_clock", "Master clock", "Hz", 0.0)
    .range(0.0, proto::MAX_MASTER_CLOCK, 1.0)
    .zero_means("Chosen from the rate")
    .section(form::RATE_SECTION)
    .advanced()
    .help(
        "The rate at which the radio chip delivers samples, 2.083 to 61.44 MHz; the FPGA divides it down to the sample \
         rate. 0 chooses the highest clock that is the rate times a power of 2. A change at the same sample rate opens the board again.",
    );
/// The receive antenna.
pub const ANTENNA: Setting<field::Choice<Antenna>> = form::antenna(Antenna::Rx2)
    .help("The RX2 connector or the TX/RX connector of radio 0. The driver only receives on either one.");
/// The firmware file in the storage of the host.
pub const FIRMWARE: Setting<field::Text> = Setting::new("firmware", "Firmware file", "", "")
    .section(form::OTHER_SECTION)
    .help(
        "A file in the storage of the host with the firmware of the USB controller of the maker, usrp_b200_fw.hex. \
         A board without firmware gets it when it opens.",
    );
/// The FPGA image file in the storage of the host.
pub const FPGA_IMAGE: Setting<field::Text> = Setting::new("fpga_image", "FPGA image file", "", "")
    .section(form::OTHER_SECTION)
    .help(
        "A file in the storage of the host with the FPGA image of the maker for the model: usrp_b200_fpga.bin, \
         usrp_b210_fpga.bin, usrp_b200mini_fpga.bin or usrp_b205mini_fpga.bin (also for the B206mini).",
    );

sdrkit_core::settings! {
    /// The own settings of the USRP driver.
    pub enum UsrpSetting {
        /// [`MASTER_CLOCK`].
        MasterClock = MASTER_CLOCK,
        /// [`ANTENNA`].
        Antenna = ANTENNA,
        /// [`FIRMWARE`].
        Firmware = FIRMWARE,
        /// [`FPGA_IMAGE`].
        FpgaImage = FPGA_IMAGE,
    }
}

static DESCRIPTOR: DriverDescriptor = DriverDescriptor {
    key: KEY,
    name: "Ettus USRP B200 family (USB)",
    opens: sdrkit_driver_core::Opens::Once,
    addresses: &[
        "usrp: (the first free board)",
        "usrp:<serial> (or its last characters)",
        "usrp:#<n> (the n-th board, from 0)",
        "usrp:@<bus>-<port path>",
    ],
    address: &[AddressPart::text("device", "Device", "", Syntax::Name).help(
        "Empty for the first free board, a serial number or its last characters, #n for the n-th board from 0, or \
         @bus-ports for a bus position, which also opens a controller that shows only the generic ids of its chip.",
    )],
    settings: &[UsrpSetting::SETTINGS],
    commands: &[],
    readings: &[],
    produces: &[StreamFormat {
        kind: Kind::Iq,
        sample: SampleType::Cs16,
        min_rate_hz: proto::MIN_RATE_HZ,
        max_rate_hz: proto::MAX_RATE_HZ,
        channels: 1,
    }],
    accepts: &[],
    tables: &[],
    rasters: &[],
    series: &[],
    points: "",
    kind_commands: &[],
    kind_tables: &[],
};

/// Advice shown with a loss of samples.
pub const USB_ADVICE: &str = "use a USB 3 port of the computer itself, without a hub, or a lower sample rate";

/// The address that opens `info` among the devices of a bus, if it has the USB ids of the maker:
/// `usrp:<serial>` for a running firmware, else `usrp:@<bus>-<port path>`. A device with only the generic ids of
/// the controller chip is not claimed. It reads only the listing.
pub fn claims(info: &UsbDeviceInfo, _all: &[UsbDeviceInfo]) -> Option<String> {
    is_usrp(info).then(|| Selector::pinned(info).address())
}

/// The family of the B200 boards for a host that lists USB radios.
pub const FAMILY: UsbFamily = UsbFamily {
    family: "usrp",
    driver: KEY,
    serial_suffix: true,
    name: "Ettus USRP B200 family",
    claims,
};

/// The USRP driver.
#[derive(Clone)]
pub struct UsrpDriver {
    bus: Arc<dyn UsbBus>,
    storage: Option<Arc<dyn Storage>>,
    timing: Timing,
    /// The sizes an FPGA image may have; a test sets its own.
    fpga_limits: FpgaLimits,
}

impl UsrpDriver {
    /// A driver for the boards of `bus`. It needs storage ([`UsrpDriver::with_storage`]) for the FPGA image, which
    /// every open reads: the hash of the file tells whether the board holds it.
    pub fn new(bus: Arc<dyn UsbBus>) -> Self {
        UsrpDriver {
            bus,
            storage: None,
            timing: Timing::default(),
            fpga_limits: FpgaLimits::default(),
        }
    }

    /// The same driver, reading the files of the settings [`FIRMWARE`] and [`FPGA_IMAGE`] from `storage`.
    #[must_use]
    pub fn with_storage(mut self, storage: Arc<dyn Storage>) -> Self {
        self.storage = Some(storage);
        self
    }

    /// The same driver with its own timings, for tests.
    #[must_use]
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    /// The same driver taking FPGA images within `limits`, for tests with a made-up image.
    #[cfg(test)]
    pub(crate) fn expecting(mut self, limits: FpgaLimits) -> Self {
        self.fpga_limits = limits;
        self
    }

    /// A driver for the USB bus of this system.
    pub fn platform() -> Self {
        Self::new(sdrkit_driver_usb::platform_bus())
    }
}

impl SourceDriver for UsrpDriver {
    fn descriptor(&self) -> &'static DriverDescriptor {
        &DESCRIPTOR
    }

    fn open(&self, address: &str, values: &Values) -> Result<Box<dyn Source>, DriverError> {
        let sel = Selector::parse(address)?;
        let hooks = Arc::new(Hooks::default());
        let ctx = Arc::new(Ctx {
            driver: self.clone(),
            wanted: Mutex::new(sel),
            hooks: hooks.clone(),
        });
        let c = ctx.clone();
        let opener: Opener<UsrpRadio> = Arc::new(move |values, abort, notices| open_radio(&c, values, abort, notices));
        let cfg = RunnerConfig {
            reconnect_gap: self.timing.reconnect_gap,
            hooks: Some(hooks),
            ..RunnerConfig::new(format!("USRP {address}"), USB_ADVICE)
        };
        Ok(Box::new(StreamRunner::open(cfg, opener, values)?))
    }

    fn settings_at(&self, address: &str) -> Result<Vec<sdrkit_core::SettingDecl>, DriverError> {
        Selector::parse(address).map(|_| Vec::new())
    }
}

/// What the openings of one source share.
struct Ctx {
    driver: UsrpDriver,
    wanted: Mutex<Selector>,
    hooks: Arc<Hooks>,
}

/// The error of a missing image file.
fn needed(model: Option<Model>, kind: ImageKind) -> UsrpError {
    let (file, setting) = match (kind, model) {
        (ImageKind::Firmware, _) => ("usrp_b200_fw.hex", FIRMWARE.key()),
        (ImageKind::Fpga, Some(m)) => (m.fpga_image(), FPGA_IMAGE.key()),
        (ImageKind::Fpga, None) => ("usrp_b2x0_fpga.bin", FPGA_IMAGE.key()),
    };
    UsrpError::ImageNeeded {
        model: model.map_or("board", Model::name),
        kind,
        file,
        setting,
    }
}

impl Ctx {
    fn timing(&self) -> &Timing {
        &self.driver.timing
    }

    /// The bytes of the file that `setting` names, or the error that says which file `model` needs.
    fn file(
        &self,
        values: &Values,
        setting: &Setting<field::Text>,
        id: UsrpSetting,
        kind: ImageKind,
        model: Option<Model>,
    ) -> Result<Vec<u8>, DriverError> {
        let name = values.get(setting);
        if name.is_empty() {
            return Err(needed(model, kind).into());
        }
        let storage = self.driver.storage.as_ref().ok_or(UsrpError::NoStorage)?;
        let path = StorePath::new(name).map_err(|_| DriverError::Refused { id: own_id(id) })?;
        storage
            .read(&path)
            .map_err(|source| DriverError::Storage { path, source })
    }

    fn firmware(&self, values: &Values) -> Result<Firmware, DriverError> {
        let bytes = self.file(values, &FIRMWARE, UsrpSetting::Firmware, ImageKind::Firmware, None)?;
        Ok(Firmware::parse(&bytes)?)
    }

    fn fpga(&self, values: &Values, model: Model) -> Result<Fpga, DriverError> {
        let bytes = self.file(
            values,
            &FPGA_IMAGE,
            UsrpSetting::FpgaImage,
            ImageKind::Fpga,
            Some(model),
        )?;
        Ok(Fpga::check(bytes.into(), self.driver.fpga_limits)?)
    }

    /// Waits for a board with its firmware at the bus position `path`.
    fn wait_for_firmware(&self, path: &str, abort: &Abort) -> Result<UsbDeviceInfo, UsrpError> {
        let t = self.timing();
        std::thread::sleep(t.firmware_settle);
        let end = Instant::now() + t.firmware_search;
        loop {
            if let Ok(list) = self.driver.bus.devices() {
                let found = list.iter().find(|d| {
                    d.path() == path && matches!(state(d), Some(DeviceState::Running | DeviceState::Unknown))
                });
                if let Some(d) = found {
                    return Ok(d.clone());
                }
            }
            if abort.fired() || Instant::now() >= end {
                return Err(UsrpError::NotBack);
            }
            std::thread::sleep(t.ready_poll);
        }
    }
}

/// Opens the board that the selector of `ctx` names, then pins the selector to its serial number (or position).
fn open_radio(ctx: &Ctx, values: &Values, abort: &Arc<Abort>, notices: &Notices) -> Result<UsrpRadio, DriverError> {
    let sel = lock(&ctx.wanted).clone();
    let list = ctx.driver.bus.devices().map_err(UsrpError::from)?;
    let found = select::find(&list, &sel)?;
    let first = sel == Selector::First;
    let mut last = UsrpError::NotFound;
    for info in found {
        match open_one(ctx, &info, values, abort, notices) {
            Ok(link) => {
                *lock(&ctx.wanted) = Selector::pinned(&link.info);
                return Ok(UsrpRadio::new(Arc::new(link), ctx.hooks.clone()));
            }
            Err(OpenFail::Usrp(e @ UsrpError::Usb(sdrkit_driver_usb::UsbError::Busy))) if first => last = e,
            Err(OpenFail::Usrp(e)) => return Err(e.into()),
            Err(OpenFail::Driver(e)) => return Err(e),
        }
    }
    Err(last.into())
}

enum OpenFail {
    Usrp(UsrpError),
    Driver(DriverError),
}

impl From<UsrpError> for OpenFail {
    fn from(e: UsrpError) -> Self {
        OpenFail::Usrp(e)
    }
}

impl From<DriverError> for OpenFail {
    fn from(e: DriverError) -> Self {
        OpenFail::Driver(e)
    }
}

impl From<sdrkit_driver_usb::UsbError> for OpenFail {
    fn from(e: sdrkit_driver_usb::UsbError) -> Self {
        OpenFail::Usrp(e.into())
    }
}

/// Loads the firmware into the controller of `info` and waits for the board to come back with it.
fn load_firmware(
    ctx: &Ctx,
    info: &UsbDeviceInfo,
    usb: Option<Box<dyn UsbDevice>>,
    values: &Values,
    abort: &Abort,
    notices: &Notices,
) -> Result<UsbDeviceInfo, OpenFail> {
    let fw = ctx.firmware(values)?;
    let mut usb = match usb {
        Some(u) => u,
        None => ctx.driver.bus.open(info.id)?,
    };
    usb.claim(proto::BOOT_INTERFACE)?;
    fw.load(&mut UsbEp0 { usb: usb.as_mut() }, &ctx.timing().ep0)?;
    drop(usb);
    notices.log("USRP: firmware loaded; waiting for the board");
    Ok(ctx.wait_for_firmware(&info.path(), abort)?)
}

/// Opens `info`: the firmware for a controller without it, the checks of the firmware and the EEPROM, the FPGA
/// image, the endpoints, and the bring-up of the board.
fn open_one(
    ctx: &Ctx,
    info: &UsbDeviceInfo,
    values: &Values,
    abort: &Arc<Abort>,
    notices: &Notices,
) -> Result<Link, OpenFail> {
    let t = ctx.timing().clone();
    let mut info = info.clone();
    let mut usb = match state(&info) {
        Some(DeviceState::Bootloader | DeviceState::Generic) => {
            info = load_firmware(ctx, &info, None, values, abort, notices)?;
            ctx.driver.bus.open(info.id)?
        }
        _ => ctx.driver.bus.open(info.id)?,
    };
    let compat = image::check_firmware(&mut UsbEp0 { usb: usb.as_mut() }, &t.ep0);
    match compat {
        Ok(_) => {}
        // No manufacturer string in the listing, and the request fails: the bootloader.
        Err(UsrpError::Usb(_)) if state(&info) == Some(DeviceState::Unknown) => {
            info = load_firmware(ctx, &info, Some(usb), values, abort, notices)?;
            usb = ctx.driver.bus.open(info.id)?;
            image::check_firmware(&mut UsbEp0 { usb: usb.as_mut() }, &t.ep0)?;
        }
        Err(e) => return Err(e.into()),
    }
    for i in proto::INTERFACES {
        usb.claim(i)?;
    }
    let eeprom = image::read_eeprom(&mut UsbEp0 { usb: usb.as_mut() }, &t.ep0)?;
    let model = image::model_of(info.product_id, eeprom.as_ref())?;
    if let Some(serial) = eeprom.as_ref().map(|e| e.serial.clone()).filter(|s| !s.is_empty()) {
        if info.serial.as_deref().is_none_or(str::is_empty) {
            info.serial = Some(serial);
        }
    }
    let fpga = ctx.fpga(values, model)?;
    let mut ep0 = UsbEp0 { usb: usb.as_mut() };
    if image::load_fpga(&mut ep0, &t.ep0, &fpga)? {
        notices.log(format!("USRP: FPGA image loaded on the {}", model.name()));
    }
    let usb3 = image::speed(&mut ep0, &t.ep0)? == 3;
    let mut responses = usb.bulk_in(proto::EP_CTRL_IN, 64, 4)?;
    radio::drain(responses.as_mut(), t.drain);
    let mut board = Board::new(model, eeprom.as_ref().map_or(0, |e| e.board_rev));
    let mut reads = usb.bulk_in(proto::EP_RX, t.read_size, t.reads_queued)?;
    radio::drain(reads.as_mut(), t.drain);
    let r = {
        let mut w = UsbWire {
            usb: usb.as_mut(),
            responses: responses.as_mut(),
            timing: &t,
        };
        let r = board.bring_up(&mut w, &t.board);
        if let Err(e) = &r {
            if !matches!(e, UsrpError::Usb(_) | UsrpError::NoResponse) {
                let _ = board.shutdown(&mut w);
            }
        }
        r
    };
    r?;
    for w in board.warnings.drain(..) {
        notices.warn(format!("USRP: {w}"));
    }
    let ctl = Ctl {
        usb: Some(usb),
        responses: Some(responses),
        board,
    };
    Ok(Link::new(info, usb3, t, ctl, reads))
}

#[cfg(test)]
mod tests;
