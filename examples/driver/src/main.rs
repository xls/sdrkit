//! The `sdrkit` program with the toy driver added. The library names nothing of the command line: in a repository of
//! its own, the driver crate and the program are two packages, and the driver crate does not build the program.

use std::process::ExitCode;
use std::sync::Arc;

use sdrkit_example_driver::{ToyDriver, FAMILY};

fn main() -> ExitCode {
    sdrkit_cli::main_with(&sdrkit_cli::Drivers {
        make: Box::new(|_facilities, _net, usb| vec![Box::new(ToyDriver::new(Arc::clone(usb))) as _]),
        usb_families: vec![FAMILY],
    })
}
