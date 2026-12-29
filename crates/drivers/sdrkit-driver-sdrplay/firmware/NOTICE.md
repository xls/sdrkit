# Firmware of the SDRplay RSPduo

`rspduo.bin` is the firmware that an SDRplay RSPduo needs after it is plugged in. It is the property of SDRplay Limited
and is not under the MIT licence of sdrkit. SDRplay Limited permits its distribution in this repository and in programs
built from it, to load it into an RSPduo.

- Size: 6115 bytes.
- SHA-256: `f2a9451acd81fd8f09c5a0e506335d5d1ec9ab2c4ed53dd98de5cfff2a249387`.

The file is not changed. For any other use of it, ask SDRplay Limited.

A build without the file: turn the feature `bundled-firmware` of `sdrkit-driver-sdrplay` off. The radio then takes the
file that the setting `firmware` names.
