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
