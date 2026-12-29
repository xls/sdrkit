<!-- generated: begin. The docs test writes the part down to the end line. Write your text below the end line. -->
# Ettus USRP B200 family (USB)

An Ettus USRP B200, B210, B200mini or B205mini on a USB port of this computer. Experimental: receive on one channel, never run on a radio.

Driver key: `usrp`.

## Address

- `usrp:`: the first free board.
- `usrp:<serial>`: or its last characters.
- `usrp:#<n>`: the n-th board, from 0.
- `usrp:@<bus>-<port path>`

The device has one receiver: one radio of an address is open at a time, and the sessions share it.

## Radio settings

Every radio has these. Give one as `--set key=value`. If the stack has a setting with the same key, write `radio.key=value`.

| Key | Label | Kind | Default | Range or options | Help |
|---|---|---|---|---|---|
| `centre_hz` | Centre frequency | frequency | 100 MHz | 0 Hz to 1000 GHz |  |
| `gain` | Gain | number (dB) | 30 | -100 to 200 |  |
| `agc` | Automatic gain | yes or no | true |  |  |
| `rate` | Sample rate | frequency | 0 Hz | 0 Hz to 1 GHz | The rate of the samples from the radio. On Automatic the radio takes the least rate at or above what the stack needs; a rate that is set stays, and a stack that needs more is refused. Write 0 to return to Automatic. |
| `bandwidth` | Bandwidth | frequency | 0 Hz | 0 Hz to 1 GHz | The width of the analogue filter of the radio. Without a width, the driver chooses one that fits the sample rate. |
| `rate_exact` | Exact rate | yes or no | false |  | Sends the rate as it is, even outside the rates the driver picks. |
| `bias_tee` | Bias tee | yes or no | false |  |  |

## Driver settings

Only this driver has these.

| Key | Label | Kind | Default | Range or options | Help |
|---|---|---|---|---|---|
| `master_clock` | Master clock | frequency | 0 Hz | 0 Hz to 61.44 MHz | The rate at which the radio chip delivers samples, 2.083 to 61.44 MHz; the FPGA divides it down to the sample rate. 0 chooses the highest clock that is the rate times a power of 2. A change at the same sample rate opens the board again. |
| `antenna` | Antenna | choice | `rx2` | `rx2` (RX2), `txrx` (TX/RX) | The RX2 connector or the TX/RX connector of radio 0. The driver only receives on either one. |
| `firmware` | Firmware file | text | empty |  | A file in the storage of the host with the firmware of the USB controller of the maker, usrp_b200_fw.hex. A board without firmware gets it when it opens. |
| `fpga_image` | FPGA image file | text | empty |  | A file in the storage of the host with the FPGA image of the maker for the model: usrp_b200_fpga.bin, usrp_b210_fpga.bin, usrp_b200mini_fpga.bin or usrp_b205mini_fpga.bin (also for the B206mini). |

The radio can add settings when it opens, such as the gain of each stage. `show radio` lists them on the console of `run`.

## Streams it produces

| Kind | Sample | Rates | Channels |
|---|---|---|---|
| Iq | Cs16 | 4.069012 kHz to 61.44 MHz | 1 |

## Readings

| Key | Label | Kind |
|---|---|---|
| `state` | Link | choice |
| `rate_hz` | Sample rate | frequency |
| `centre_hz` | Centre | frequency |
| `samples` | Samples | whole number |
| `dropped` | Dropped | whole number |
| `buffer_pct` | Buffer | number (%) |
| `radio_lost` | Lost by the radio | whole number |
| `link_down` | Lost while away | whole number |
| `delivered_pct` | Delivered | number (%) |
| `problem` | Problem | text |

## Events

| Kind | Label | Fields |
|---|---|---|
| `radio.connected` | Radio connected | `source` (text), `text` (text), `family` (choice) |
| `radio.lost` | Radio lost | `source` (text), `text` (text), `family` (choice) |
| `radio.overflow` | Samples dropped | `source` (text), `text` (text), `family` (choice) |
| `radio.restart` | Restart needed | `source` (text), `text` (text), `family` (choice) |

## Commands of an open radio

| Key | Label | Arguments | Reply | Help |
|---|---|---|---|---|
| `reconnect` | Reconnect |  |  |  |

## Commands of the driver

They work before any radio is open. Run one with `sdrkit call kind:driver:usrp <command>`.

| Key | Label | Arguments | Reply | Help |
|---|---|---|---|---|
| `address` | Build an address | `device` (text, default empty) | `address` (text) | Returns the address of a radio of this kind, made from its parts. It connects to nothing. |

## Try it

```sh
sdrkit run fm --source usb:usrp:
```
<!-- generated: end -->
