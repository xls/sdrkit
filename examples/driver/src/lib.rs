//! An example of a driver that lives outside sdrkit: the receive-only kind `toy` for a made-up USB radio that sends a
//! tone 10 kHz above its centre. A program adds it with [`drivers`] and `sdrkit_cli::run_with`, or puts [`ToyDriver`]
//! and [`FAMILY`] in the `Outside` value that it gives to `sdrkit_host_engine::Engine::with_drivers`.
//! Its addresses are `toy:` (the first toy radio), `toy:<serial>` and `toy:@<bus>-<port path>`; the engine also reads
//! `usb:toy:<selector>` through [`FAMILY`].

#![warn(missing_docs)]

use sdrkit_core::{Complex32, Hz, Values};
use sdrkit_driver_core::paced::{PacedWriter, Pacing};
use sdrkit_driver_core::{
    AddressPart, Capabilities, DriverDescriptor, DriverError, Link, Opens, RateLimits, Retuned,
    RingWriter, Source, SourceDriver, Started, StreamFormat, Syntax, Unavailable, CENTRE, RATE,
};
use sdrkit_driver_usb::{UsbBus, UsbDevice, UsbDeviceInfo, UsbError, UsbFamily};
use sdrkit_graph::stream::{Kind, SampleType};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

/// The driver key, the scheme of its addresses.
pub const KEY: &str = "toy";
/// The vendor id of the toy radio. The id is made up: no real device has it.
pub const VENDOR_ID: u16 = 0xF055;
/// The product id of the toy radio, made up as the vendor id is.
pub const PRODUCT_ID: u16 = 0x0001;
/// The interface that the driver claims.
pub const INTERFACE: u8 = 0;
/// The offset of the tone from the centre.
pub const TONE_HZ: Hz = 10e3;
/// The amplitude of the tone.
pub const AMPLITUDE: f32 = 0.5;
/// The rate when the setting `rate` is 0 (Automatic).
pub const DEFAULT_RATE_HZ: Hz = 1e6;
/// The lowest rate.
pub const MIN_RATE_HZ: Hz = 48e3;
/// The highest rate.
pub const MAX_RATE_HZ: Hz = 10e6;

/// The family of the toy radios: the address `usb:toy:<selector>` and the rows of the engine table `devices`.
pub const FAMILY: UsbFamily = UsbFamily {
    family: "toy",
    driver: KEY,
    serial_suffix: false,
    name: "Toy radio",
    claims,
};

/// True for a toy radio.
pub fn is_toy(info: &UsbDeviceInfo) -> bool {
    info.vendor_id == VENDOR_ID && info.product_id == PRODUCT_ID
}

/// The address that opens `info`, `toy:<serial>` or `toy:@<bus>-<port path>` for a device without a serial number;
/// `None` for a device that is not a toy radio. It reads only the listing.
fn claims(info: &UsbDeviceInfo, _all: &[UsbDeviceInfo]) -> Option<String> {
    is_toy(info).then(|| match info.serial.as_deref().filter(|s| !s.is_empty()) {
        Some(serial) => format!("{KEY}:{serial}"),
        None => format!("{KEY}:@{}", info.path()),
    })
}

/// The drivers of this crate for `sdrkit_cli::run_with`: the toy driver on the USB bus of the engine, and its family.
pub fn drivers() -> sdrkit_cli::Drivers {
    sdrkit_cli::Drivers {
        make: Box::new(|_facilities, _net, usb| {
            vec![Box::new(ToyDriver::new(Arc::clone(usb))) as Box<dyn SourceDriver>]
        }),
        usb_families: vec![FAMILY],
    }
}

// The settings of the kind are the standard settings of every radio (centre, gain, rate, bandwidth and the others);
// `DriverDescriptor::decl` puts them first, so the descriptor lists none of them again. The capabilities of the open
// radio limit them.
static DESCRIPTOR: DriverDescriptor = DriverDescriptor {
    key: KEY,
    name: "Toy radio (USB)",
    opens: Opens::Once,
    addresses: &[
        "toy: (the first toy radio)",
        "toy:<serial> (the toy radio with this serial number)",
        "toy:@<bus>-<port path> (the toy radio at this USB port)",
    ],
    address: &[AddressPart::text("device", "Device", "", Syntax::Name)
        .help("Empty for the first toy radio, a serial number, or @bus-ports for a USB port.")],
    settings: &[],
    commands: &[],
    readings: &[],
    produces: &[StreamFormat {
        kind: Kind::Iq,
        sample: SampleType::Cf32,
        min_rate_hz: MIN_RATE_HZ,
        max_rate_hz: MAX_RATE_HZ,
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

/// The toy driver: opens toy radios on one USB bus.
pub struct ToyDriver {
    bus: Arc<dyn UsbBus>,
}

impl ToyDriver {
    /// A driver for the toy radios of `bus`.
    pub fn new(bus: Arc<dyn UsbBus>) -> Self {
        ToyDriver { bus }
    }
}

/// The error of the driver for an error of the bus.
fn usb_error(e: UsbError) -> DriverError {
    match e {
        UsbError::Busy => DriverError::Busy,
        e => e
            .unavailable()
            .and_then(|u| Unavailable::error_of_key(u.key()))
            .unwrap_or_else(|| DriverError::driver(e)),
    }
}

/// True if `selector` (empty, a serial number or `@<bus>-<port path>`) names `info`.
fn selects(selector: &str, info: &UsbDeviceInfo) -> bool {
    match selector.strip_prefix('@') {
        _ if selector.is_empty() => true,
        Some(path) => info.path() == path,
        None => info.serial.as_deref() == Some(selector),
    }
}

impl SourceDriver for ToyDriver {
    fn descriptor(&self) -> &'static DriverDescriptor {
        &DESCRIPTOR
    }

    /// Opens the first toy radio that `address` selects and claims its interface. With an empty selector a busy device
    /// is passed over for the next one.
    fn open(&self, address: &str, values: &Values) -> Result<Box<dyn Source>, DriverError> {
        let selector = address.trim();
        let selector = selector.strip_prefix("toy:").unwrap_or(selector);
        if selector.contains(char::is_whitespace) {
            return Err(DriverError::Address);
        }
        let list = self.bus.devices().map_err(usb_error)?;
        let mut last = DriverError::Unavailable {
            why: Unavailable::NotFound,
        };
        for info in list.iter().filter(|d| is_toy(d) && selects(selector, d)) {
            let opened = self.bus.open(info.id).and_then(|mut dev| {
                dev.claim(INTERFACE)?;
                Ok(dev)
            });
            match opened {
                Ok(device) => return Ok(Box::new(ToySource::new(device, info, values))),
                Err(UsbError::Busy) if selector.is_empty() => last = DriverError::Busy,
                Err(e) => return Err(usb_error(e)),
            }
        }
        Err(last)
    }
}

/// An open toy radio: the claimed device and the thread that writes the tone.
struct ToySource {
    caps: Capabilities,
    /// Held so that the interface stays claimed while the radio is open.
    _device: Box<dyn UsbDevice>,
    values: Values,
    /// The rate the thread writes at; `None` when it does not run.
    running: Option<Hz>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ToySource {
    fn new(device: Box<dyn UsbDevice>, info: &UsbDeviceInfo, values: &Values) -> Self {
        let caps = Capabilities {
            name: info.product.clone().unwrap_or_else(|| FAMILY.name.into()),
            rates: RateLimits {
                min_hz: MIN_RATE_HZ,
                max_hz: MAX_RATE_HZ,
                ..RateLimits::default()
            },
            min_freq_hz: 1e6,
            max_freq_hz: 6e9,
            realtime: true,
            common_rates_hz: vec![250e3, 1e6, 2e6, 5e6, 10e6],
            ..Capabilities::default()
        };
        ToySource {
            caps,
            _device: device,
            values: values.clone(),
            running: None,
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }

    /// The rate that the settings ask for.
    fn rate(&self) -> Hz {
        match self.values.get(&RATE) {
            r if r > 0.0 => r,
            _ => DEFAULT_RATE_HZ,
        }
    }

    fn started(&self) -> Started {
        Started {
            rate_hz: self.rate(),
            centre_hz: self.values.get(&CENTRE),
        }
    }
}

/// Writes the tone at `rate` into `sink` in real time until `stop` is set or the reader is gone.
fn write_tone(sink: RingWriter, rate: Hz, stop: &AtomicBool) {
    let mut out = PacedWriter::new(sink, rate, Pacing::RealTime(1.0));
    let step = std::f64::consts::TAU * TONE_HZ / rate;
    let mut block = vec![Complex32::default(); (rate / 50.0).ceil() as usize];
    let mut phase = 0.0f64;
    loop {
        for s in &mut block {
            *s = Complex32::from_polar(AMPLITUDE, phase as f32);
            phase = (phase + step) % std::f64::consts::TAU;
        }
        if !out.push_iq(&block, stop) {
            return;
        }
    }
}

impl Source for ToySource {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    fn start(&mut self, sink: RingWriter) -> Result<Started, DriverError> {
        self.stop();
        self.stop.store(false, Ordering::Release);
        let (rate, stop) = (self.rate(), Arc::clone(&self.stop));
        let thread = std::thread::Builder::new()
            .name("toy-radio".into())
            .spawn(move || write_tone(sink, rate, &stop))
            .map_err(DriverError::driver)?;
        self.thread = Some(thread);
        self.running = Some(rate);
        Ok(self.started())
    }

    /// A new centre applies at once; a new rate needs the stream started again.
    fn apply(&mut self, values: &Values) -> Result<Retuned, DriverError> {
        self.values = values.clone();
        match self.running {
            Some(rate) if rate != self.rate() => Ok(Retuned::NeedsRestart),
            _ => Ok(Retuned::Live(self.started())),
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.running = None;
    }

    fn sample_type(&self) -> SampleType {
        SampleType::Cf32
    }

    fn link(&self) -> Link {
        if self.thread.is_some() {
            Link::Up
        } else {
            Link::Idle
        }
    }
}

impl Drop for ToySource {
    fn drop(&mut self) {
        self.stop();
    }
}
