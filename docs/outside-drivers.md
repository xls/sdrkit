# A driver that sdrkit does not keep

sdrkit keeps its drivers in this repository under the MIT licence. A driver can also live in another repository, under the
licence of its owner. A program adds such a driver when it makes the engine. The program then has the driver beside the
drivers of sdrkit: in the table `drivers`, in the list of the attached USB devices, in the addresses and in every command.

[examples/driver](../examples/driver) is a complete example: a driver for a made-up USB radio, the `sdrkit` program with
that driver added, and tests on a scripted USB bus.

## What the driver crate has

1. A type with the trait `SourceDriver` of `sdrkit-driver-core`. Its descriptor has a key that no other driver has.
   `open` returns a `Source`, the open radio.
2. For a USB radio, a `UsbFamily` of `sdrkit-driver-usb`: the family word of the address `usb:<family>:<selector>`, the
   key of the driver, and the function `claims`. `claims` gets an attached device as the bus lists it and returns the
   address that opens it, or nothing for a device of another kind. `claims` must not open or write to a device.

The standard settings of a radio (centre, rate, gain and the others) are part of every driver. The descriptor does not
list them again.

The driver crate needs `sdrkit-core`, `sdrkit-driver-core` and, for a USB radio, `sdrkit-driver-usb`. It does not need
the command line: the program is another package, so the driver crate does not build every stack.

### Rules a driver keeps

- The address that `claims` returns starts with the key of the driver, then `:` and the serial number in lower case,
  or `@<bus>-<port path>` for a device without one. `open` takes the same text.
- A file that the driver needs (firmware, an image for the device) comes from the storage of the host: the function
  that makes the drivers gets the facilities, and the setting of the driver names the file in the storage. The driver
  does not read the file system itself, so it works where a program keeps its files elsewhere.
- A radio that transmits gives a usable transmitter each time the engine asks for one. The engine closes a
  transmitter that does not start, or whose write failed, and asks the radio for a new one at the next burst; that is
  also how a transmitter comes back after the radio was lost and opened again.
- A driver never keys a transmitter by itself. The engine opens and starts a transmitter only while its setting
  `transmit_allowed` is on.

### Tests without a radio

`sdrkit-driver-usb` with the feature `fake` has a scripted USB bus, `FakeUsb`: a text lists the attached devices and
the requests that the driver must make, in order, with the answers. A test opens the driver on that bus and checks at
the end that the script ran to its end. `examples/driver/tests` shows it.

### The page of the driver

The pages under `docs/drivers` of this repository are written by a test of this repository from the descriptors of its
own drivers. A driver in another repository writes its page by hand; `sdrkit drivers` and `sdrkit settings` of the
program with the driver print what the page must say.

## A program with the driver

The `sdrkit` program is one call. `Drivers` has a function that makes the drivers on the facilities, the network and the
USB bus of the engine, and the families of the USB radios:

```rust
fn main() -> std::process::ExitCode {
    sdrkit_cli::main_with(&sdrkit_cli::Drivers {
        make: Box::new(|_facilities, _net, usb| vec![Box::new(MyDriver::new(usb.clone())) as _]),
        usb_families: vec![my_driver::FAMILY],
    })
}
```

A program of its own makes the engine with `Engine::with_drivers` and an `Outside` value that has the same two parts.
The engine refuses a driver whose key another driver has, and a family whose word another family has
(`EngineError::DriverNotAdded`). `split_address` reads an address with the families of `Engine::usb_families`.

## Licences

A program is under the licences of all its parts. A program that includes a driver under a copyleft licence is under
that licence as a whole; the sdrkit crates in it stay MIT. This repository takes no code under a copyleft licence, and
the C library for apps has no call that adds a driver.
