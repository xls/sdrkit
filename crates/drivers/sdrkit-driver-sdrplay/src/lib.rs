//! The SDRplay RSPduo driver over USB: one tuner at a time (tuner A on its 50 ohm or Hi-Z port, or tuner B), zero
//! IF, 2 to 10 MS/s, delivered as 16-bit I/Q.
//!
//! Addresses: `sdrplay:` (the first free RSPduo), `sdrplay:<serial>` (the serial number or its last characters),
//! `sdrplay:#<n>` (the n-th RSPduo of the bus listing, from 0), `sdrplay:@<bus>-<port path>`. The scheme `usb:sdrplay:`
//! is taken too.
//!
//! A device without firmware gets its firmware when it opens. The host gives the image to [`SdrplayDriver::new`], or
//! the setting [`FIRMWARE`] names a file in the storage of the host. [`bundled_firmware`] is the image of the maker
//! that the feature `bundled-firmware` builds in; it is not under the licence of this crate (`firmware/NOTICE.md`).

#![warn(missing_docs)]

pub mod control;
mod error;
pub mod firmware;
pub mod proto;
mod radio;
mod select;
pub mod unpack;

pub use error::{firmware_sha256_text, SdrplayError};
pub use radio::{split_gain, GAIN_TOP_DB};
pub use select::{is_rspduo, state, DeviceState, Selector};

use crate::firmware::Firmware;
use crate::radio::{lock, Link, SdrplayRadio};
use sdrkit_core::publish::field;
use sdrkit_core::{Declare, Field, Setting, SettingSet, Storage, StorePath, Values};
use sdrkit_driver_core::runner::{Notices, Opener, RunnerConfig, RunnerHooks, StreamRunner};
use sdrkit_driver_core::{
    form, own_id, AddressPart, DriverDescriptor, DriverError, Source, SourceDriver, StreamFormat, Syntax,
};
use sdrkit_driver_usb::{UsbBus, UsbDeviceInfo, UsbFamily};
use sdrkit_graph::stream::{Kind, SampleType};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The key of the driver kind.
pub const KEY: &str = "sdrplay";

/// The timings and transfer sizes of the driver.
#[derive(Clone, Debug, PartialEq)]
pub struct Timing {
    /// The longest wait of one bulk read; the read loop looks for a stop between reads.
    pub read_slice: Duration,
    /// No packet for this long ends the stream: "the device stopped streaming".
    pub watchdog: Duration,
    /// The wait after a stop request before the queued reads are cancelled.
    pub stop_wait: Duration,
    /// The timeout of a control request.
    pub control: Duration,
    /// How often the bus is listed while the driver waits for a device after an upload or a restart.
    pub ready_poll: Duration,
    /// How long the driver waits for that device.
    pub ready_wait: Duration,
    /// The gap between attempts to open the device again after it left.
    pub reconnect_gap: Duration,
    /// The size of one bulk read, a multiple of 1024 bytes.
    pub read_size: usize,
    /// The bulk reads kept queued.
    pub reads_queued: usize,
}

impl Default for Timing {
    /// Reads of 50 ms, a watchdog of 1 s, 120 ms after a stop, requests of 1 s, a poll every 100 ms for at most 5 s,
    /// a reopen every second, 16 queued reads of 32 KiB.
    fn default() -> Self {
        Timing {
            read_slice: Duration::from_millis(50),
            watchdog: Duration::from_secs(1),
            stop_wait: Duration::from_millis(120),
            control: Duration::from_secs(1),
            ready_poll: Duration::from_millis(100),
            ready_wait: Duration::from_secs(5),
            reconnect_gap: Duration::from_secs(1),
            read_size: 32_768,
            reads_queued: 16,
        }
    }
}

// ---- Settings ----

sdrkit_core::choice_enum! {
    /// The tuner and its input.
    pub enum Antenna {
        /// Tuner A on its 50 ohm port.
        TunerA = ("a", "Tuner A, 50 ohm"),
        /// Tuner A on its high-impedance port (below 60 MHz; above, the 50 ohm path is used).
        TunerAHiZ = ("a_hiz", "Tuner A, Hi-Z"),
        /// Tuner B on its 50 ohm port.
        TunerB = ("b", "Tuner B"),
    }
}

/// The LNA state by hand. -1 follows the gain.
pub const LNA_STATE: Setting<field::I64> = form::follows_gain(form::lna_state(form::STAGE_FOLLOWS, 9.0)).help(
    "The LNA state by hand, 0 for the most gain. -1 follows the gain. The bands have 5 to 10 states: below 60 MHz \
     7 (Hi-Z port 5), 60 to 1000 MHz 10, above 1000 MHz 9. A state the band does not have is refused.",
);
/// The IF gain reduction by hand. -1 follows the gain.
pub const IF_REDUCTION: Setting<field::I64> =
    form::follows_gain(form::if_reduction(form::STAGE_FOLLOWS, 0.0, proto::MAX_GR as f64))
        .help("The IF gain reduction by hand, 0 to 59 dB. -1 follows the gain, which keeps it between 20 and 59 dB.");
/// The frequency correction.
pub const PPM: Setting<field::F64> = form::PPM;
/// The DC calibration mode.
pub const DC_MODE: Setting<field::I64> = Setting::new("dc_mode", "DC calibration mode", "", 3)
    .range(0.0, 5.0, 1.0)
    .section(form::CORRECTIONS_SECTION)
    .advanced()
    .help("The DC calibration mode of the tuner, 0 to 5. It goes out with the next gain change.");
/// The DC calibration speed-up.
pub const DC_SPEED_UP: Setting<field::Bool> = Setting::new("dc_speed_up", "DC calibration speed-up", "", false)
    .section(form::CORRECTIONS_SECTION)
    .advanced();
/// The DC calibration track time.
pub const DC_TRACK: Setting<field::I64> = Setting::new("dc_track", "DC track time", "", 1)
    .range(1.0, 63.0, 1.0)
    .section(form::CORRECTIONS_SECTION)
    .advanced();
/// The DC calibration refresh rate.
pub const DC_REFRESH: Setting<field::I64> = Setting::new("dc_refresh", "DC refresh rate", "", 2048)
    .range(1.0, 2048.0, 1.0)
    .section(form::CORRECTIONS_SECTION)
    .advanced();
/// The tuner and its input.
pub const ANTENNA: Setting<field::Choice<Antenna>> = form::antenna(Antenna::TunerA).help(
    "Tuner A on its 50 ohm port, tuner A on its Hi-Z port (1 kHz to 60 MHz), or tuner B. A change of tuner restarts \
     the stream; a change of port on tuner A does not.",
);
/// The broadcast FM notch.
pub const FM_NOTCH: Setting<field::Bool> = Setting::new("fm_notch", "FM notch", "", false)
    .section(form::ANTENNA_SECTION)
    .help("Cuts strong broadcast FM signals that overload the tuner. Leave off to receive broadcast FM.");
/// The DAB notch.
pub const DAB_NOTCH: Setting<field::Bool> = Setting::new("dab_notch", "DAB notch", "", false)
    .section(form::ANTENNA_SECTION)
    .help("Cuts strong DAB band III signals that overload the tuner. Leave off to receive DAB.");
/// The AM notch of tuner A.
pub const AM_NOTCH: Setting<field::Bool> = Setting::new("am_notch", "AM notch", "", false)
    .section(form::ANTENNA_SECTION)
    .help("Cuts strong MW broadcast signals on tuner A, for use with the Hi-Z port. Tuner B refuses it.");
/// The clock output connector.
pub const CLOCK_OUT: Setting<field::Bool> = form::CLOCK_OUT
    .help("The clock of the device on its output connector, to lock another device. Only with tuner A.");
/// The firmware file in the storage of the host.
pub const FIRMWARE: Setting<field::Text> = Setting::new("firmware", "Firmware file", "", "")
    .section(form::OTHER_SECTION)
    .help(
        "A file in the storage of the host with the firmware of the RSPduo (6115 bytes), used in place of the firmware \
         that the program has. A device without firmware gets it when it opens. Empty takes the firmware of the \
         program.",
    );

sdrkit_core::settings! {
    /// The own settings of the RSPduo driver.
    pub enum SdrplaySetting {
        /// [`LNA_STATE`].
        LnaState = LNA_STATE,
        /// [`IF_REDUCTION`].
        IfReduction = IF_REDUCTION,
        /// [`PPM`].
        Ppm = PPM,
        /// [`DC_MODE`].
        DcMode = DC_MODE,
        /// [`DC_SPEED_UP`].
        DcSpeedUp = DC_SPEED_UP,
        /// [`DC_TRACK`].
        DcTrack = DC_TRACK,
        /// [`DC_REFRESH`].
        DcRefresh = DC_REFRESH,
        /// [`ANTENNA`].
        Antenna = ANTENNA,
        /// [`FM_NOTCH`].
        FmNotch = FM_NOTCH,
        /// [`DAB_NOTCH`].
        DabNotch = DAB_NOTCH,
        /// [`AM_NOTCH`].
        AmNotch = AM_NOTCH,
        /// [`CLOCK_OUT`].
        ClockOut = CLOCK_OUT,
        /// [`FIRMWARE`].
        Firmware = FIRMWARE,
    }
}

// ---- Readings ----

/// The values at full scale counted since the open: the only overload indication of the stream.
pub const CLIPPED: Field<field::I64> = Field::new("clipped", "Clipped values", "");

/// The readings of an RSPduo.
pub const READINGS: &[&dyn Declare] = &[&form::LNA_STATE_NOW, &form::IF_REDUCTION_NOW, &CLIPPED];

static DESCRIPTOR: DriverDescriptor = DriverDescriptor {
    key: KEY,
    name: "SDRplay RSPduo (USB)",
    opens: sdrkit_driver_core::Opens::Once,
    addresses: &[
        "sdrplay: (the first free RSPduo)",
        "sdrplay:<serial> (or its last characters)",
        "sdrplay:#<n> (the n-th RSPduo, from 0)",
        "sdrplay:@<bus>-<port path>",
    ],
    address: &[AddressPart::text("device", "Device", "", Syntax::Name).help(
        "Empty for the first free RSPduo, a serial number or its last characters, #n for the n-th RSPduo from 0, \
         or @bus-ports for a bus position.",
    )],
    settings: &[SdrplaySetting::SETTINGS],
    commands: &[],
    readings: READINGS,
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
pub const USB_ADVICE: &str = "use a USB 2.0 port of the computer itself, without a hub, or a lower sample rate";

/// The address that opens `info` among the devices of a bus, if it is an RSPduo: `sdrplay:<serial>`, or
/// `sdrplay:@<bus>-<port path>` for a device without a serial number. It reads only the listing.
pub fn claims(info: &UsbDeviceInfo, _all: &[UsbDeviceInfo]) -> Option<String> {
    is_rspduo(info).then(|| Selector::pinned(info).address())
}

/// The family of the RSPduo for a host that lists USB radios.
pub const FAMILY: UsbFamily = UsbFamily {
    family: "sdrplay",
    driver: KEY,
    serial_suffix: true,
    name: "SDRplay RSPduo",
    claims,
};

/// The RSPduo driver.
#[derive(Clone)]
pub struct SdrplayDriver {
    bus: Arc<dyn UsbBus>,
    image: Option<Arc<[u8]>>,
    storage: Option<Arc<dyn Storage>>,
    timing: Timing,
    /// The size and SHA-256 that an image must have; a test sets its own.
    expect: (usize, [u8; 32]),
}

impl SdrplayDriver {
    /// A driver for the devices of `bus`. `firmware` is the firmware image for a device without firmware; it is
    /// checked when it is needed.
    pub fn new(bus: Arc<dyn UsbBus>, firmware: Option<Arc<[u8]>>) -> Self {
        SdrplayDriver {
            bus,
            image: firmware,
            storage: None,
            timing: Timing::default(),
            expect: (proto::FIRMWARE_SIZE, proto::FIRMWARE_SHA256),
        }
    }

    /// The same driver, reading the file of the setting [`FIRMWARE`] from `storage`.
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

    /// The same driver taking images of `size` bytes with the SHA-256 `sha`, for tests with a made-up image.
    #[cfg(test)]
    pub(crate) fn expecting(mut self, size: usize, sha: [u8; 32]) -> Self {
        self.expect = (size, sha);
        self
    }

    /// A driver for the USB bus of this system, with the firmware image that the build has.
    pub fn platform() -> Self {
        Self::new(sdrkit_driver_usb::platform_bus(), bundled_firmware())
    }
}

/// The firmware of the RSPduo that the feature `bundled-firmware` builds in, or `None` without the feature. It is a
/// file of SDRplay Limited, distributed with its permission and not under the licence of this crate. A build for an
/// iPhone or iPad, which has no USB radio, never has it.
pub fn bundled_firmware() -> Option<Arc<[u8]>> {
    #[cfg(all(feature = "bundled-firmware", not(target_os = "ios")))]
    {
        Some(Arc::from(&include_bytes!("../firmware/rspduo.bin")[..]))
    }
    #[cfg(not(all(feature = "bundled-firmware", not(target_os = "ios"))))]
    {
        None
    }
}

impl SourceDriver for SdrplayDriver {
    fn descriptor(&self) -> &'static DriverDescriptor {
        &DESCRIPTOR
    }

    fn open(&self, address: &str, values: &Values) -> Result<Box<dyn Source>, DriverError> {
        let sel = Selector::parse(address)?;
        let hooks = Arc::new(Hooks::default());
        let ctx = Arc::new(Ctx {
            driver: self.clone(),
            wanted: Mutex::new(sel),
            restarted: Arc::new(Mutex::new(None)),
            recovering: Arc::default(),
            hooks: hooks.clone(),
        });
        let c = ctx.clone();
        let opener: Opener<SdrplayRadio> =
            Arc::new(move |values, abort, notices| open_radio(&c, values, abort, notices));
        let cfg = RunnerConfig {
            reconnect_gap: self.timing.reconnect_gap,
            hooks: Some(hooks),
            ..RunnerConfig::new(format!("RSPduo {address}"), USB_ADVICE)
        };
        Ok(Box::new(StreamRunner::open(cfg, opener, values)?))
    }

    fn settings_at(&self, address: &str) -> Result<Vec<sdrkit_core::SettingDecl>, DriverError> {
        Selector::parse(address).map(|_| Vec::new())
    }
}

/// The runner hooks: a change of tuner needs a new set-up.
#[derive(Debug, Default)]
struct Hooks {
    tuner: Mutex<Option<bool>>,
}

impl RunnerHooks for Hooks {
    fn restart_needed(&self, values: &Values) -> bool {
        let b = values.get(&ANTENNA) == Antenna::TunerB;
        lock(&self.tuner).is_some_and(|now| now != b)
    }
}

/// What the openings of one source share.
struct Ctx {
    driver: SdrplayDriver,
    wanted: Mutex<Selector>,
    /// When the driver last restarted the device: the next open waits for it.
    restarted: Arc<Mutex<Option<Instant>>>,
    /// The device was restarted for a stall and no stream has given data since.
    recovering: Arc<std::sync::atomic::AtomicBool>,
    hooks: Arc<Hooks>,
}

impl Ctx {
    fn timing(&self) -> &Timing {
        &self.driver.timing
    }

    /// The firmware to upload: the file of the setting, else the image of the host.
    fn firmware(&self, values: &Values) -> Result<Firmware, DriverError> {
        let (size, sha) = &self.driver.expect;
        let check = |image: Arc<[u8]>| Firmware::check_against(image, *size, sha);
        let name = values.get(&FIRMWARE);
        if !name.is_empty() {
            let storage = self.driver.storage.as_ref().ok_or(SdrplayError::NoStorage)?;
            let path = StorePath::new(name).map_err(|_| DriverError::Refused {
                id: own_id(SdrplaySetting::Firmware),
            })?;
            let bytes = storage
                .read(&path)
                .map_err(|source| DriverError::Storage { path, source })?;
            return Ok(check(bytes.into())?);
        }
        match &self.driver.image {
            Some(image) => Ok(check(image.clone())?),
            None => Err(SdrplayError::FirmwareNeeded.into()),
        }
    }

    /// Waits for a device that `sel` selects, polling the bus. A device without firmware counts.
    fn wait_for(&self, sel: &Selector, abort: &sdrkit_driver_core::net::Abort) -> Result<UsbDeviceInfo, SdrplayError> {
        let t = self.timing();
        let end = Instant::now() + t.ready_wait;
        loop {
            if let Ok(list) = self.driver.bus.devices() {
                if let Some(d) = list.iter().find(|d| is_rspduo(d) && sel.matches(d)) {
                    return Ok(d.clone());
                }
            }
            if abort.fired() || Instant::now() >= end {
                return Err(SdrplayError::NotBack);
            }
            std::thread::sleep(t.ready_poll);
        }
    }
}

/// Opens the device that the selector of `ctx` names. A device without firmware gets its upload first, and the
/// driver waits for it to come back. The selector is then pinned to the serial number (or the bus position).
fn open_radio(
    ctx: &Ctx,
    values: &Values,
    abort: &Arc<sdrkit_driver_core::net::Abort>,
    notices: &Notices,
) -> Result<SdrplayRadio, DriverError> {
    let sel = lock(&ctx.wanted).clone();
    let list = ctx.driver.bus.devices().map_err(SdrplayError::from)?;
    let recent = lock(&ctx.restarted).is_some_and(|at| at.elapsed() < ctx.timing().ready_wait * 2);
    let found = match select::find(&list, &sel) {
        Ok(v) => v,
        Err(SdrplayError::NotFound) if recent => vec![ctx.wait_for(&sel, abort)?],
        Err(e) => return Err(e.into()),
    };
    let first = sel == Selector::First;
    let mut last = SdrplayError::NotFound;
    for info in found {
        match open_one(ctx, &info, values, abort, notices) {
            Ok(link) => {
                *lock(&ctx.wanted) = Selector::pinned(&link.info);
                *lock(&ctx.restarted) = None;
                *lock(&ctx.hooks.tuner) = Some(values.get(&ANTENNA) == Antenna::TunerB);
                return Ok(SdrplayRadio::new(Arc::new(link)));
            }
            Err(OpenFail::Sdrplay(e @ SdrplayError::Usb(sdrkit_driver_usb::UsbError::Busy))) if first => last = e,
            Err(OpenFail::Sdrplay(e)) => return Err(e.into()),
            Err(OpenFail::Driver(e)) => return Err(e),
        }
    }
    Err(last.into())
}

enum OpenFail {
    Sdrplay(SdrplayError),
    Driver(DriverError),
}

impl From<SdrplayError> for OpenFail {
    fn from(e: SdrplayError) -> Self {
        OpenFail::Sdrplay(e)
    }
}

/// Opens `info`: the upload and the wait for a device without firmware, then the open and the claim, tried again
/// until the device is bound after an upload.
fn open_one(
    ctx: &Ctx,
    info: &UsbDeviceInfo,
    values: &Values,
    abort: &Arc<sdrkit_driver_core::net::Abort>,
    notices: &Notices,
) -> Result<Link, OpenFail> {
    let t = ctx.timing().clone();
    let mut info = info.clone();
    let mut uploaded = false;
    if state(&info) == Some(DeviceState::Cold) {
        let fw = ctx.firmware(values).map_err(OpenFail::Driver)?;
        let mut usb = ctx.driver.bus.open(info.id).map_err(SdrplayError::from)?;
        usb.claim(proto::INTERFACE).map_err(SdrplayError::from)?;
        firmware::upload(&mut radio::UsbWire::bare(usb.as_mut(), &t), &fw)?;
        drop(usb);
        notices.log("RSPduo: firmware loaded; waiting for the device");
        let pinned = Selector::pinned(&info);
        let end = Instant::now() + t.ready_wait;
        loop {
            let d = ctx.wait_for(&pinned, abort)?;
            if state(&d) != Some(DeviceState::Cold) {
                info = d;
                break;
            }
            if abort.fired() || Instant::now() >= end {
                return Err(SdrplayError::NotBack.into());
            }
            std::thread::sleep(t.ready_poll);
        }
        uploaded = true;
    }
    let end = Instant::now() + t.ready_wait;
    loop {
        let r = ctx
            .driver
            .bus
            .open(info.id)
            .and_then(|mut usb| usb.claim(proto::INTERFACE).map(|()| usb));
        match r {
            Ok(usb) => return Ok(Link::new(usb, info, t, ctx.restarted.clone(), ctx.recovering.clone())),
            Err(_) if uploaded && !abort.fired() && Instant::now() < end => std::thread::sleep(t.ready_poll),
            Err(e) => return Err(SdrplayError::from(e).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdrkit_driver_usb::FakeUsb;

    fn payload(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn a_device_without_firmware_gets_it_and_opens_when_it_is_back() {
        let image: Vec<u8> = (0..proto::FIRMWARE_SIZE).map(|i| (i * 7) as u8).collect();
        let dev = "1df7:3020 bus=\"1\" ports=2 serial=\"0000A1B2\"";
        let text = format!(
            "sdrkit-usb 1\nmode strict\ndevice 1 {dev} release=0200\nopen 1\nclaim 1 0\n\
             out 1 40 44 0000 0000 {}\nout 1 40 44 1000 0000 {}\nout 1 40 41 8008 0000 -\n\
             out 1 40 40 0001 0000 - -> !unplugged\nunplug 1\nplug 2 {dev} release=0208\nopen 2\nclaim 2 0\n",
            payload(&image[..4096]),
            payload(&image[4096..])
        );
        let bus = FakeUsb::from_text(&text).unwrap();
        let timing = Timing {
            ready_poll: Duration::from_millis(2),
            ..Timing::default()
        };
        let storage = Arc::new(sdrkit_core::MemStorage::new());
        storage.write(&StorePath::new("rspduo.bin").unwrap(), &image).unwrap();
        let driver = SdrplayDriver::new(Arc::new(bus.clone()), None)
            .with_storage(storage)
            .expecting(image.len(), firmware::sha256(&image))
            .with_timing(timing);
        let schema = driver.descriptor().decl().schema().clone();
        let mut v = Values::defaults(&schema);
        v.set(own_id(SdrplaySetting::Firmware), &sdrkit_core::Value::Text("rspduo.bin".into())).unwrap();
        let src = driver.open("sdrplay:", &v).unwrap();
        drop(src);
        bus.check().unwrap();
    }

    #[test]
    fn the_settings_and_capabilities_follow_the_form() {
        let driver = SdrplayDriver::new(Arc::new(sdrkit_driver_usb::NoUsb), None);
        assert_eq!(form::check(driver.descriptor().decl().schema()), Vec::<String>::new());
    }
}
