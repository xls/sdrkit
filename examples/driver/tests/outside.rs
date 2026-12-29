//! The toy driver added from outside sdrkit, on a scripted USB bus with one toy radio and one HackRF: an engine lists
//! and opens the toy radio and runs a stack on it, a key or a family word that is taken is refused, and the command line
//! lists the toy radio. No USB device of the computer and no network is used.

use sdrkit_cli::{run_with, Io};
use sdrkit_core::net::FakeTransport;
use sdrkit_core::{Facilities, MemStorage, Random, Value, Values};
use sdrkit_driver_core::SourceDriver;
use sdrkit_driver_usb::{FakeUsb, UsbBus, UsbFamily};
use sdrkit_example_driver::{ToyDriver, FAMILY};
use sdrkit_host_engine::{
    split_address, DeviceRow, Engine, EngineError, Input, Outside, OwnerRef, Setup, DEVICES,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The serial number of the toy radio of the bus.
const SERIAL: &str = "T0001";

/// A bus with a toy radio and a HackRF. Only the listing and the claim of the toy radio are used.
fn bus() -> Arc<dyn UsbBus> {
    let text = "sdrkit-usb 1\nmode lenient\n\
        device 1 f055:0001 bus=\"3\" ports=2 manufacturer=\"Example\" product=\"Toy radio\" serial=\"T0001\"\n\
        device 2 1d50:6089 bus=\"2\" ports=1.4 product=\"HackRF One\" serial=\"0000000000000000a1b2c3d4e5f60718\"\n";
    Arc::new(FakeUsb::from_text(text).unwrap())
}

/// An engine with the FM stack, memory storage and no network, with the drivers and families of `outside`.
fn engine(usb: Arc<dyn UsbBus>, outside: Outside) -> Result<Engine, EngineError> {
    let fm = &sdrkit_stack_fm::DESCRIPTOR;
    Engine::with_drivers(
        Setup {
            facilities: Facilities {
                storage: Arc::new(MemStorage::new()),
                clock: sdrkit_host_engine::system_clock(),
                random: Random::fixed(7),
                codecs: Arc::default(),
            },
            transport: Arc::new(FakeTransport::new()),
            stacks: vec![fm],
            families: Vec::new(),
            components: sdrkit_stack_fm::graph::registry(),
        },
        usb,
        outside,
    )
}

/// One toy driver on `usb`.
fn toy(usb: &Arc<dyn UsbBus>) -> Box<dyn SourceDriver> {
    Box::new(ToyDriver::new(Arc::clone(usb)))
}

/// The value of field `key` of owner `r`.
fn field(e: &Engine, r: OwnerRef, key: &str) -> Option<Value> {
    e.owner(r, |o| {
        let res = o.results();
        let id = res.decl().field_id(key)?;
        res.fields().value(id).cloned()
    })
    .ok()
    .flatten()
    .filter(|v| !v.is_none())
}

/// The number in field `key` of owner `r`, 0 when it has none.
fn number(e: &Engine, r: OwnerRef, key: &str) -> f64 {
    match field(e, r, key) {
        Some(Value::I64(n)) => n as f64,
        Some(Value::F64(x) | Value::Hz(x)) => x,
        _ => 0.0,
    }
}

#[test]
fn the_engine_lists_opens_and_runs_the_toy_radio_beside_the_hackrf() {
    let usb = bus();
    let outside = Outside {
        drivers: vec![toy(&usb)],
        usb_families: vec![FAMILY],
    };
    let e = engine(Arc::clone(&usb), outside).unwrap();
    assert!(e.settle(Duration::from_secs(5)));
    // The drivers table has a row for the kind.
    let listed = e
        .owner(OwnerRef::Engine, |o| {
            let res = o.results();
            let t = res.table(res.decl().table_id("drivers").unwrap()).unwrap();
            t.row("toy").is_some()
        })
        .unwrap();
    assert!(listed, "no row toy in the table drivers");
    // The devices table has the toy radio and the HackRF, each with its address.
    let rows: Vec<(String, String, String)> = e
        .owner(OwnerRef::Engine, |o| {
            let mut v: Vec<_> = DEVICES
                .rows::<DeviceRow<'_>>(o.results())
                .map(|(_, r)| (r.path.to_owned(), r.address.to_owned(), r.driver.to_owned()))
                .collect();
            v.sort();
            v
        })
        .unwrap();
    let address = format!("usb:toy:{SERIAL}");
    let row = |p: &str, a: &str, d: &str| (p.to_owned(), a.to_owned(), d.to_owned());
    assert_eq!(
        rows,
        [
            row(
                "2-1.4",
                "usb:hackrf:0000000000000000a1b2c3d4e5f60718",
                "hackrf"
            ),
            row("3-2", &address, "toy"),
        ]
    );
    // The address opens the radio, and a stack on it is fed the tone without loss.
    let (driver, selector) = split_address(&address, e.usb_families());
    assert_eq!((driver, selector), ("toy", SERIAL));
    let kind = e.find("driver.toy").unwrap();
    let values = e.owner(kind, |o| Values::defaults(o.schema())).unwrap();
    let radio = e.open_radio(driver, selector, &values).unwrap();
    let fm = &sdrkit_stack_fm::DESCRIPTOR;
    let s = e
        .start_stack(
            fm.id,
            None,
            &Values::defaults(&(fm.settings)()),
            Input::Radio(radio),
            Some(100e6),
        )
        .unwrap();
    let session = OwnerRef::Session(s);
    let t = Instant::now();
    while number(&e, session, "session.samples") < 200_000.0 {
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "the stack was fed no samples"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(field(&e, session, "session.problem"), None);
    assert_eq!(number(&e, session, "session.dropped"), 0.0);
    e.stop_session(s).unwrap();
    e.close_session(s).unwrap();
    e.close_radio(radio).unwrap();
}

#[test]
fn a_driver_key_or_a_family_word_that_is_taken_is_refused() {
    let usb = bus();
    let twice = Outside {
        drivers: vec![toy(&usb), toy(&usb)],
        usb_families: vec![FAMILY],
    };
    assert!(matches!(
        engine(Arc::clone(&usb), twice),
        Err(EngineError::DriverNotAdded { key, .. }) if key == "toy"
    ));
    let rtl = Outside {
        drivers: vec![toy(&usb)],
        usb_families: vec![UsbFamily {
            family: "rtl",
            ..FAMILY
        }],
    };
    assert!(matches!(
        engine(usb, rtl),
        Err(EngineError::DriverNotAdded { key, .. }) if key == "rtl"
    ));
}

#[test]
fn the_command_line_lists_the_toy_radio_with_its_address() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_with(
        ["sdrkit", "devices"].map(Into::into),
        Some(Arc::new(MemStorage::new())),
        Io {
            out: &mut out,
            err: &mut err,
            redraw: false,
            lines: None,
        },
        bus(),
        &sdrkit_cli::Drivers {
            make: Box::new(|_facilities, _net, usb| vec![Box::new(ToyDriver::new(Arc::clone(usb))) as _]),
            usb_families: vec![FAMILY],
        },
    );
    let (out, err) = (String::from_utf8_lossy(&out), String::from_utf8_lossy(&err));
    assert_eq!(code, 0, "{err}");
    let line = |text: &str| out.lines().find(|l| l.contains(text)).map(str::to_owned);
    let toy =
        line(&format!("usb:toy:{SERIAL}")).unwrap_or_else(|| panic!("no toy radio in:\n{out}"));
    assert!(toy.contains("3-2") && toy.contains("Free"), "{toy}");
    assert!(line("usb:hackrf:").is_some(), "no HackRF in:\n{out}");
}
