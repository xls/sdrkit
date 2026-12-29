//! The `sdrkit` program: the command line on the standard streams, with Ctrl-C and the console lines of `run`.

use std::process::ExitCode;

fn main() -> ExitCode {
    sdrkit_cli::main_with(&sdrkit_cli::Drivers::default())
}
