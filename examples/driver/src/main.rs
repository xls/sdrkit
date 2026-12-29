//! The `sdrkit` program with the toy driver added.

use std::process::ExitCode;

fn main() -> ExitCode {
    sdrkit_cli::main_with(&sdrkit_example_driver::drivers())
}
