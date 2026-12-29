# sdrkit-driver-usrp

USB driver for the Ettus USRP B200, B210, B200mini and B205mini (key `usrp`, address `usb:usrp:<selector>`).

Experimental: built from the specification of the USB protocol, never run on a radio.

## What works

- Receive on one channel (radio 0) as 16-bit I/Q, 50 MHz to 6 GHz, about 4 kS/s to 61.44 MS/s.
- Cold start: the firmware load into a controller without firmware, and the FPGA image load unless the firmware
  reports that it holds the image.
- The settings sample rate, centre frequency, gain (0 to 76 dB, the index of the gain table of the chip), bandwidth,
  antenna (RX2 or TX/RX) and master clock (0 chooses it from the rate).
- Loss of samples from gaps in the packet sequence and from overflows; after an overflow the stream starts again.
- At every close the stream stops and the front end is switched off.

## What is left out

- Transmit. The driver declares no transmit ability and never enables a transmit chain or amplifier. The chip
  calibrations that run the transmit path (transmit synthesizer, transmit filters, transmit quadrature) are not run.
- The second channel of the B210, the external clock and PPS inputs, the GPSDO, and the front-panel GPIO.
- The automatic gain control of the chip and its FIR filters.

## Image files

The images are files of the maker and are not in this repository. Put them in the storage of the host and name them in
the settings:

| Setting | File |
|---|---|
| `firmware` | `usrp_b200_fw.hex` (all models) |
| `fpga_image` | `usrp_b200_fpga.bin` (B200), `usrp_b210_fpga.bin` (B210), `usrp_b200mini_fpga.bin` (B200mini), `usrp_b205mini_fpga.bin` (B205mini and B206mini) |

The firmware is needed only for a board without firmware. A missing file causes an error that names the file and the
setting.
