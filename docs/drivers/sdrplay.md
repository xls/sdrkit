<!-- generated: begin. The docs test writes the part down to the end line. Write your text below the end line. -->
# SDRplay RSPduo (USB)

An SDRplay RSPduo on a USB port of this computer. sdrkit loads the firmware of its maker when the radio opens.

Driver key: `sdrplay`.

## Address

- `sdrplay:`: the first free RSPduo.
- `sdrplay:<serial>`: or its last characters.
- `sdrplay:#<n>`: the n-th RSPduo, from 0.
- `sdrplay:@<bus>-<port path>`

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
| `lna_state` | LNA state | whole number | -1 | 0 to 9 | The LNA state by hand, 0 for the most gain. -1 follows the gain. The bands have 5 to 10 states: below 60 MHz 7 (Hi-Z port 5), 60 to 1000 MHz 10, above 1000 MHz 9. A state the band does not have is refused. |
| `if_reduction` | IF gain reduction | whole number (dB) | -1 | 0 to 59 | The IF gain reduction by hand, 0 to 59 dB. -1 follows the gain, which keeps it between 20 and 59 dB. |
| `ppm` | Frequency correction | number (ppm) | 0 | -200 to 200 | The clock error in ppm, positive if the clock runs fast (signals show up a little low). |
| `dc_mode` | DC calibration mode | whole number | 3 | 0 to 5 | The DC calibration mode of the tuner, 0 to 5. It goes out with the next gain change. |
| `dc_speed_up` | DC calibration speed-up | yes or no | false |  |  |
| `dc_track` | DC track time | whole number | 1 | 1 to 63 |  |
| `dc_refresh` | DC refresh rate | whole number | 2048 | 1 to 2048 |  |
| `antenna` | Antenna | choice | `a` | `a` (Tuner A, 50 ohm), `a_hiz` (Tuner A, Hi-Z), `b` (Tuner B) | Tuner A on its 50 ohm port, tuner A on its Hi-Z port (1 kHz to 60 MHz), or tuner B. A change of tuner restarts the stream; a change of port on tuner A does not. |
| `fm_notch` | FM notch | yes or no | false |  | Cuts strong broadcast FM signals that overload the tuner. Leave off to receive broadcast FM. |
| `dab_notch` | DAB notch | yes or no | false |  | Cuts strong DAB band III signals that overload the tuner. Leave off to receive DAB. |
| `am_notch` | AM notch | yes or no | false |  | Cuts strong MW broadcast signals on tuner A, for use with the Hi-Z port. Tuner B refuses it. |
| `clock_out` | Clock output | yes or no | false |  | The clock of the device on its output connector, to lock another device. Only with tuner A. |
| `firmware` | Firmware file | text | empty |  | A file in the storage of the host with the firmware of the RSPduo (6115 bytes), used in place of the firmware that the program has. A device without firmware gets it when it opens. Empty takes the firmware of the program. |

The radio can add settings when it opens, such as the gain of each stage. `show radio` lists them on the console of `run`.

## Streams it produces

| Kind | Sample | Rates | Channels |
|---|---|---|---|
| Iq | Cs16 | 2 MHz to 10 MHz | 1 |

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
| `lna_state` | LNA state | whole number |
| `if_reduction` | IF gain reduction | whole number (dB) |
| `clipped` | Clipped values | whole number |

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

They work before any radio is open. Run one with `sdrkit call kind:driver:sdrplay <command>`.

| Key | Label | Arguments | Reply | Help |
|---|---|---|---|---|
| `address` | Build an address | `device` (text, default empty) | `address` (text) | Returns the address of a radio of this kind, made from its parts. It connects to nothing. |

## Try it

```sh
sdrkit run fm --source usb:sdrplay:
```
<!-- generated: end -->
