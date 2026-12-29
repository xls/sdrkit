//! A logging wire for the sequences of the specification, and script builders for the tests on the scripted bus.

#![allow(dead_code)]

use sdrkit_core::{Value, Values};
use sdrkit_driver_core::{ring, RingReader, Source, SourceDriver};
use sdrkit_driver_sdrplay::control::{Control, Settings, TunerSettings, Wire};
use sdrkit_driver_sdrplay::proto::{IfMode, Mode, Shape};
use sdrkit_driver_sdrplay::{SdrplayDriver, SdrplayError, Timing};
use sdrkit_driver_usb::FakeUsb;
use sdrkit_graph::stream::SampleType;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A made-up serial number.
pub const SERIAL: &str = "0000A1B2";

/// Records each request in the exchange notation of the specification: `41 8008 00EA`, `ALT 3`, `C0 42`, and
/// `CANCEL` and `QUEUE` for the reads. Request 0x42 gets `reply`.
#[derive(Default)]
pub struct Rec {
    pub log: Vec<String>,
    pub reply: [u8; 4],
}

impl Wire for Rec {
    fn out(&mut self, request: u8, value: u16, index: u16) -> Result<(), SdrplayError> {
        self.log.push(format!("{request:02X} {value:04X} {index:04X}"));
        Ok(())
    }
    fn out_data(&mut self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<(), SdrplayError> {
        self.log.push(format!("{request:02X} {value:04X} {index:04X} +{}", data.len()));
        Ok(())
    }
    fn read_tuner(&mut self) -> Result<[u8; 4], SdrplayError> {
        self.log.push("C0 42".into());
        Ok(self.reply)
    }
    fn alt(&mut self, alt: u8) -> Result<(), SdrplayError> {
        self.log.push(format!("ALT {alt}"));
        Ok(())
    }
    fn cancel_reads(&mut self) -> Result<(), SdrplayError> {
        self.log.push("CANCEL".into());
        Ok(())
    }
    fn queue_reads(&mut self, _: Shape) -> Result<(), SdrplayError> {
        self.log.push("QUEUE".into());
        Ok(())
    }
}

impl Rec {
    /// The requests without the read cancels and queues; the log is emptied.
    pub fn take(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
            .into_iter()
            .filter(|e| e != "CANCEL" && e != "QUEUE")
            .collect()
    }

    /// The whole log; the log is emptied.
    pub fn take_all(&mut self) -> Vec<String> {
        std::mem::take(&mut self.log)
    }
}

/// A list in the exchange notation, entries apart by commas or semicolons.
pub fn list(s: &str) -> Vec<String> {
    s.split([',', ';'])
        .map(|e| e.trim().to_uppercase())
        .filter(|e| !e.is_empty())
        .collect()
}

/// Set-up steps 1 to 10 with selector `sel`.
pub fn setup_head(sel: &str) -> String {
    format!(
        "41 8008 00EA, 4A 129F 0040, 4A 13FF 0040, 4A 13{sel} 0040, 4A 0000 0040, 4A 0100 0040, 4B 12FF 0040, \
         4B 13FF 0040, 4B 0000 0040, 4B 0100 0040"
    )
}

/// The expected list of section 9, test 3 (alternate setting 3).
pub fn test_3_list() -> String {
    format!(
        "{}, ALT 3, 41 0C05 0000, 41 0E09 0000, 41 0000 0002, 41 0102 0048, 41 8509 28BB, 41 1407 0000, \
         41 1609 2000, 41 2009 04F4, 4A 12A4 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13FF 0040, 41 F309 00FF, \
         41 B209 2176, 41 0D09 0000, 41 0E09 0000, 41 8109 00C2, 4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040, \
         41 0004 0000, 41 1F03 0118",
        setup_head("7F")
    )
}

/// The power-down list of section 5.8, steps 1 to 21.
pub const POWER_DOWN: &str = "41 0009 0730, 41 0109 0140, 41 8209 2019, 41 0309 0000, 41 0409 0000, 41 0509 289C, \
    41 1609 2000, 4A 00DF 0040, 4A 01FF 0040, 4B 00FF 0040, 4B 01FF 0040, 41 1C09 0000, 41 0009 0000, C0 42, \
    41 0D09 0000, 41 0E09 0000, 41 0009 0630, 41 0E09 0080, 41 0003 0913, 41 0405 0000, ALT 0";

/// One tuner at `freq_hz`, 1.536 MHz, LNA state `lna`, GR `gr`.
pub fn tuner(freq_hz: u64, lna: u8, gr: u8) -> TunerSettings {
    TunerSettings {
        freq_hz,
        lna_state: lna,
        gr,
        ..TunerSettings::default()
    }
}

/// The settings of test 3: tuner 1, 100.9 MHz, zero IF, 2 MS/s, 1.536 MHz, GR 40, LNA state 5.
pub fn test_3() -> Settings {
    single(Mode::Tuner1, tuner(100_900_000, 5, 40))
}

/// One tuner of `mode` with `t`, zero IF, 2 MS/s.
pub fn single(mode: Mode, t: TunerSettings) -> Settings {
    let mut s = Settings {
        mode,
        if_mode: IfMode::Zero,
        rate_hz: 2e6,
        ..Settings::default()
    };
    s.tuners[usize::from(mode == Mode::Tuner2)] = t;
    s
}

/// A control after the set-up of `s` on alternate setting `alt`, with an empty log.
pub fn after_setup(s: Settings, alt: u8) -> (Control, Rec) {
    let mut c = Control::new(s).unwrap();
    let mut rec = Rec::default();
    c.setup(&mut rec, alt).unwrap();
    rec.log.clear();
    (c, rec)
}

/// Script lines for a list in the exchange notation on device `dev`. `QUEUE` is the clear of the halt of endpoint 0x81
/// (the queue itself is no step); `CANCEL` is no step; `C0 42` gets `reply`.
pub fn script_lines(dev: u64, exchanges: &str, reply: &str) -> String {
    let mut s = String::new();
    for e in list(exchanges) {
        let p: Vec<&str> = e.split(' ').collect();
        match p.as_slice() {
            ["QUEUE"] => {
                let _ = writeln!(s, "halt {dev} 81");
            }
            ["CANCEL"] => {}
            ["ALT", n] => {
                let _ = writeln!(s, "out {dev} 01 0b {:04x} 0000 -", n.parse::<u16>().unwrap());
            }
            ["C0", "42"] => {
                let _ = writeln!(s, "in {dev} c0 42 0000 0010 4 -> {reply}");
            }
            [r, v, i] => {
                let _ = writeln!(s, "out {dev} 40 {} {} {} -", r.to_lowercase(), v.to_lowercase(), i.to_lowercase());
            }
            _ => panic!("not an exchange: {e}"),
        }
    }
    s
}

/// The start of section 5.3 in the notation of [`script_lines`].
pub const START: &str = "QUEUE, 45 0000 0000, CANCEL, QUEUE, 43 0000 0000, 45 0000 0000, CANCEL, QUEUE, 43 0000 0000";

/// The `device` line of a ready RSPduo with id `id` and device version `release`.
pub fn device_line(id: u64, release: &str) -> String {
    format!("device {id} 1df7:3020 bus=\"1\" ports=2 serial=\"{SERIAL}\" release={release}")
}

/// Test timings: quick polls, a watchdog that does not end a test, a short wait after a stop.
pub fn timing() -> Timing {
    Timing {
        watchdog: Duration::from_secs(30),
        stop_wait: Duration::from_millis(5),
        ready_poll: Duration::from_millis(2),
        reconnect_gap: Duration::from_millis(20),
        ..Timing::default()
    }
}

/// The values of a radio: the defaults of the kind, then `set` by key.
pub fn values(set: &[(&str, Value)]) -> Values {
    let d = SdrplayDriver::new(Arc::new(sdrkit_driver_usb::NoUsb), None);
    let schema = d.descriptor().decl().schema().clone();
    let mut v = Values::defaults(&schema);
    for (k, x) in set {
        v.set(schema.id(k).unwrap(), x).unwrap();
    }
    v
}

/// The values of test 3.
pub fn test_3_values() -> Values {
    values(&[
        ("centre_hz", Value::Hz(100.9e6)),
        ("rate", Value::Hz(2e6)),
        ("lna_state", Value::I64(5)),
        ("if_reduction", Value::I64(40)),
    ])
}

/// Opens the first RSPduo of `bus` with `v`.
pub fn open(bus: &FakeUsb, v: &Values) -> Box<dyn Source> {
    SdrplayDriver::new(Arc::new(bus.clone()), None)
        .with_timing(timing())
        .open("sdrplay:", v)
        .unwrap()
}

/// A ring for the samples of an RSPduo.
pub fn ring_cs16() -> (sdrkit_driver_core::RingWriter, RingReader) {
    ring(1 << 22, SampleType::Cs16)
}

/// A 14-bit stream packet with `counter` whose values are `first`, `first` + 1, ...
pub fn packet_14(counter: u32, first: i16) -> Vec<u8> {
    let mut p = vec![0u8; 1024];
    p[..4].copy_from_slice(&counter.to_le_bytes());
    p[4] = 40;
    for k in 0..504 {
        let v = first.wrapping_add(k as i16);
        p[16 + 2 * k..18 + 2 * k].copy_from_slice(&v.to_le_bytes());
    }
    p
}

/// The values of [`packet_14`] at the 16-bit scale, as little-endian bytes.
pub fn cs16_of_14(first: i16) -> Vec<u8> {
    (0..504).flat_map(|k| (first.wrapping_add(k as i16) << 2).to_le_bytes()).collect()
}

/// Waits until `f` holds, at most 5 s.
pub fn wait_for(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Reads `n` bytes of samples from `r`, waiting at most 5 s.
pub fn read_bytes(r: &mut RingReader, n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(n);
    let end = Instant::now() + Duration::from_secs(5);
    while out.len() < n {
        assert!(Instant::now() < end, "only {} of {n} bytes arrived", out.len());
        let want = (n - out.len()) / 4;
        if r.read_with(want, |b| out.extend_from_slice(b)) == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    out
}
