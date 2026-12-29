//! The model of a board and the script builders, the timings of the tests, and readers of the ring.

#![allow(dead_code)]

use sdrkit_driver_usrp as usrp;
include!("build.rs");

use sdrkit_core::{Value, Values};
use sdrkit_driver_core::{ring, RingReader, SourceDriver};
use std::time::Instant;
use usrp::board::BoardTiming;
use usrp::image::Ep0Timing;
use usrp::{Timing, UsrpDriver};

/// Test timings: no polls or drains, a time self test of 1 ms, a watchdog that does not end a test.
pub fn timing() -> Timing {
    Timing {
        ep0: Ep0Timing {
            poll: Duration::ZERO,
            ..Ep0Timing::default()
        },
        board: BoardTiming {
            loopback: Duration::ZERO,
            time_test: Duration::from_millis(1),
        },
        firmware_settle: Duration::ZERO,
        ready_poll: Duration::from_millis(2),
        drain: Duration::ZERO,
        watchdog: Duration::from_secs(30),
        reconnect_gap: Duration::from_millis(20),
        ..Timing::default()
    }
}

/// The time self test reads 1 ms at 16 MHz.
pub const TICKS: u64 = 16_000;

/// The values of a radio: the defaults of the kind, then `set` by key.
pub fn values(set: &[(&str, Value)]) -> Values {
    let d = UsrpDriver::new(std::sync::Arc::new(sdrkit_driver_usb::NoUsb));
    let schema = d.descriptor().decl().schema().clone();
    let mut v = Values::defaults(&schema);
    for (k, x) in set {
        v.set(schema.id(k).unwrap(), x).unwrap();
    }
    v
}

/// A ring for the samples of a board.
pub fn ring_cs16() -> (sdrkit_driver_core::RingWriter, RingReader) {
    ring(1 << 22, sdrkit_graph::stream::SampleType::Cs16)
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
