# sdrkit-driver-sdrplay

Driver `sdrplay` for the SDRplay RSPduo (USB id 1df7:3020), receive only. Built from the specification of its USB
wire protocol and of its behaviour.

## What works

- One tuner at a time at zero IF: tuner A on its 50 ohm port, tuner A on its Hi-Z port (below 60 MHz), or tuner B.
  The setting `antenna` selects it; a change of tuner needs a new start, a change of port on tuner A is live.
- 1 kHz to 2000 MHz over the 15 rows of the band table, with the first-oscillator calibration at 144 and 168 MHz.
- 2 to 10 MS/s on the bulk alternate setting, in all four packings (14, 12, 10 with shift codes, 8 bits), delivered
  as 16-bit I/Q. Rate changes that need it stop and start the stream inside the driver.
- The eight IF bandwidths (0 takes the widest one that fits the rate).
- One total `gain` (0 to 103 dB on a relative scale) split into LNA state and IF gain reduction; `lna_state` and
  `if_reduction` set either part by hand. States outside the table of the band are refused.
- Frequency correction, DC calibration (mode, speed-up, track time, refresh), FM, DAB and AM notches, the bias tee
  (tuner B), the clock output (tuner A).
- The double start, the stop, and the power-down at every close. A stream that stalls at its start restarts the
  device and opens it again.
- Loss from the packet counters (`Source::loss`), and a count of clipped values (reading `clipped`).
- The family `sdrplay` (`FAMILY`) claims devices with and without firmware. Listing never writes to a device.

## Firmware

A device without firmware (device version 0x0200) gets it when it opens, not when it is listed. The image is, in this
order:

- the file that the setting `firmware` names, in the storage that `SdrplayDriver::with_storage` gives;
- the image of `SdrplayDriver::new(bus, Some(image))`. `bundled_firmware()` is the image in `firmware/rspduo.bin`,
  built in by the feature `bundled-firmware` (on by default).

`firmware/rspduo.bin` is a file of SDRplay Limited, distributed with its permission. It is not under the MIT licence
(`firmware/NOTICE.md`).

The file must have 6115 bytes and the SHA-256
`f2a9451acd81fd8f09c5a0e506335d5d1ec9ab2c4ed53dd98de5cfff2a249387`; any other file is refused before a request is
sent. Without an image the open fails with a message that names the size and the hash. After the upload the driver
looks for the device every 100 ms, for at most 5 s.

## Left out

- Isochronous streaming (alternate settings 1 and 2): the USB transport has no isochronous transfers.
- Low IF and the two-tuner (dual) mode in the source: they give real values that need a mix-down, and dual mode needs
  two streams. Both exist in the public `control` module, which sends their set-up and changes as the specification
  lists them, but the source does not use them. The direction of the low-IF spectrum is not confirmed.
- Master and slave mode: the selector value of master mode is not known, slave mode is not described.
- The first-oscillator choice, an IF mode change while open, leaving synchronous mode, the external clock input:
  never tried on a device.
- AGC: it is host work on this device; the engine can do it on the samples.
- Synchronous updates are in the `control` module only.
- Other SDRplay models: their protocol is not known.

## Never run on a device

Nothing in this crate ran on a real RSPduo; all tests use the scripted USB bus. The specification itself marks as
untested: the bias tee and the clock output, the Hi-Z port in dual mode, every host other than Windows 11, whether a
restart keeps the firmware, the meaning of the first counter after a start, and the 10-bit shift code 2.
