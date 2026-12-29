//! Receive on the scripted bus: the claims of the family, a whole session (bring-up, start, samples, a retune, a gain
//! change, the stop and the shutdown), a sequence gap and an overflow as lost samples, and a missing FPGA image.

mod common;

use common::*;
use sdrkit_core::{MemStorage, SettingSet, Storage, StorePath, Value};
use sdrkit_driver_core::{Retuned, Source, SourceDriver};
use sdrkit_driver_usb::{BulkItem, FakeUsb, Script, UsbBus, UsbId};
use sdrkit_driver_usrp::board::{Board, RxSettings};
use sdrkit_driver_usrp::proto::{self, Model, RxAntenna, Target};
use sdrkit_driver_usrp::{UsrpDriver, FAMILY};
use std::sync::Arc;

/// The device line of a B210 with its firmware running.
const DEVICE: &str = "device 1 2500:0020 bus=\"1\" ports=2 manufacturer=\"Ettus Research LLC\" serial=\"3XYZ0001\"";

/// A made-up FPGA image of 64 KiB that the board holds already.
fn image() -> Vec<u8> {
    (0..65_536u32).map(|i| (i * 31 + 7) as u8).collect()
}

/// The settings of the open: 100 MHz, 1 MS/s from a master clock of 32 MHz, gain 30, RX2.
fn first() -> RxSettings {
    RxSettings {
        master_clock: 32e6,
        decimation: 32,
        freq: 100e6,
        gain: 30,
        bandwidth: 32e6,
        antenna: RxAntenna::Rx2,
    }
}

fn first_values() -> sdrkit_core::Values {
    values(&[
        ("centre_hz", Value::Hz(100e6)),
        ("rate", Value::Hz(1e6)),
        ("gain", Value::F64(30.0)),
        ("fpga_image", Value::Text("fpga.bin".into())),
    ])
}

/// A B210 at board revision 4 after its bring-up and the settings of the open, on the model.
fn opened() -> (FpgaModel, Board) {
    let mut m = FpgaModel::new(Model::B210, TICKS);
    let mut b = Board::new(Model::B210, 4);
    b.bring_up(&mut m, &timing().board).unwrap();
    b.apply(&mut m, &first()).unwrap();
    (m, b)
}

/// The script of the open and of everything the model was sent, with the data packets `data` on endpoint 0x86.
fn script(m: &FpgaModel, data: Vec<Vec<u8>>) -> FakeUsb {
    let (control, responses) = m.lines(1, 0);
    let text = format!(
        "sdrkit-usb 1\nmode strict\n{DEVICE}\n{}{}{control}",
        open_lines(1, 2, 4),
        fpga_loaded_lines(1, &image(), 3)
    );
    let mut script = Script::parse(&text).unwrap();
    for r in responses {
        script.bulk(BulkItem::data(UsbId(1), proto::EP_CTRL_IN, r));
    }
    for d in data {
        script.bulk(BulkItem::data(UsbId(1), proto::EP_RX, d));
    }
    FakeUsb::new(script)
}

fn open(bus: &FakeUsb) -> Box<dyn Source> {
    let storage = Arc::new(MemStorage::new());
    storage.write(&StorePath::new("fpga.bin").unwrap(), &image()).unwrap();
    UsrpDriver::new(Arc::new(bus.clone()))
        .with_storage(storage)
        .with_timing(timing())
        .open("usrp:", &first_values())
        .unwrap()
}

#[test]
fn a_session_streams_retunes_changes_gain_and_shuts_down() {
    let (mut m, mut b) = opened();
    b.start(&mut m).unwrap();
    let retuned = RxSettings { freq: 2.4e9, ..first() };
    b.apply(&mut m, &retuned).unwrap();
    let louder = RxSettings { gain: 40, ..retuned };
    b.apply(&mut m, &louder).unwrap();
    b.stop(&mut m).unwrap();
    b.shutdown(&mut m).unwrap();

    // What the bring-up sent, by the rules of the specification.
    let writes = m.writes();
    let outputs: Vec<u32> = writes
        .iter()
        .filter(|w| w.0 == Target::Core && w.1 == proto::CORE_OUTPUTS)
        .map(|w| w.2)
        .collect();
    assert_eq!(
        outputs,
        [0x148, 0x14C, 0x148, 0x150],
        "band pins, chip reset, retune to band B"
    );
    let fe = writes
        .iter()
        .filter(|w| w.0 == Target::Radio0 && (12..=15).contains(&w.1));
    assert!(
        fe.clone().all(|w| w.2 & 0x80 == 0),
        "a front-end state with the transmit amplifier"
    );
    assert_eq!(
        fe.map(|w| w.2).collect::<Vec<_>>(),
        [0x48, 0x4C, 0x48, 0x4C, 0x48, 0x48, 0x48, 0x48]
    );
    assert_eq!(m.chip[&0x002] & 0xC0, 0, "a transmit chain is on");
    assert_eq!(m.chip[&0x003] & 0xC0, 0x80, "radio 0 of a B210 is chip channel 2");
    assert!(writes.contains(&(
        Target::Radio0,
        proto::RADIO_RX_DECIM,
        proto::decimation_word(32).unwrap()
    )));

    let packets: Vec<Vec<u8>> = (0..3)
        .map(|k| data_packet(k, u64::from(k) * 3200, 100 * k as i16, 100))
        .collect();
    let bus = script(&m, packets);
    let mut src = open(&bus);
    assert_eq!(
        sdrkit_driver_core::form::check_capabilities(src.capabilities()),
        Vec::<String>::new()
    );
    assert!(src.capabilities().transmit.is_none());
    let (w, mut r) = ring_cs16();
    let started = src.start(w).unwrap();
    assert_eq!(started.rate_hz, 1e6);
    assert_eq!(started.centre_hz, 100e6);
    let want: Vec<u8> = (0..3).flat_map(|k| iq_of(100 * k, 100)).collect();
    assert!(read_bytes(&mut r, want.len()) == want, "the samples differ");

    let mut v = first_values();
    v.set(sdrkit_driver_core::RadioSetting::Centre.id(), &Value::Hz(2.4e9))
        .unwrap();
    assert!(matches!(src.apply(&v), Ok(Retuned::Live(_))));
    v.set(sdrkit_driver_core::RadioSetting::Gain.id(), &Value::F64(40.0))
        .unwrap();
    assert!(matches!(src.apply(&v), Ok(Retuned::Live(_))));
    src.stop();
    drop(src);
    bus.check().unwrap();
}

#[test]
fn a_sequence_gap_is_reported_as_lost_samples() {
    let (mut m, mut b) = opened();
    b.start(&mut m).unwrap();
    b.stop(&mut m).unwrap();
    b.shutdown(&mut m).unwrap();
    let packets = [0u16, 1, 3]
        .iter()
        .map(|&k| data_packet(k, u64::from(k) * 3200, 0, 100))
        .collect();
    let bus = script(&m, packets);
    let mut src = open(&bus);
    let (w, mut r) = ring_cs16();
    src.start(w).unwrap();
    read_bytes(&mut r, 3 * 400);
    wait_for("the loss report", || src.loss().is_some_and(|l| l.radio_lost == 100));
    src.stop();
    drop(src);
    bus.check().unwrap();
}

#[test]
fn an_overflow_starts_the_stream_again_and_counts_the_samples_it_lost() {
    let (mut m, mut b) = opened();
    b.start(&mut m).unwrap();
    b.restart(&mut m).unwrap();
    b.stop(&mut m).unwrap();
    b.shutdown(&mut m).unwrap();
    // 100 samples at 32 ticks each, the overflow, then a packet 50 samples after the end of the first.
    let packets = vec![
        data_packet(0, 0, 0, 100),
        error_packet(0, 3200, proto::RX_ERR_OVERFLOW),
        data_packet(1, 4800, 0, 100),
    ];
    let bus = script(&m, packets);
    let mut src = open(&bus);
    let (w, mut r) = ring_cs16();
    src.start(w).unwrap();
    read_bytes(&mut r, 2 * 400);
    wait_for("the loss report", || src.loss().is_some_and(|l| l.radio_lost == 50));
    src.stop();
    drop(src);
    bus.check().unwrap();
}

#[test]
fn a_missing_fpga_image_names_the_file_of_the_model() {
    let text = format!(
        "sdrkit-usb 1\nmode strict\n{}\n{}",
        DEVICE.replace("2500:0020", "2500:0022"),
        open_lines(1, 4, 1)
    );
    let bus = FakeUsb::from_text(&text).unwrap();
    let e = UsrpDriver::new(Arc::new(bus.clone()))
        .with_timing(timing())
        .open("usrp:", &values(&[("centre_hz", Value::Hz(100e6))]))
        .err()
        .unwrap()
        .to_string();
    assert!(
        e.contains("USRP B205mini") && e.contains("usrp_b205mini_fpga.bin") && e.contains("fpga_image"),
        "{e}"
    );
    bus.check().unwrap();
}

#[test]
fn the_family_claims_the_ids_of_the_maker_only() {
    let text = "sdrkit-usb 1\n\
        device 1 2500:0020 bus=\"1\" ports=2 manufacturer=\"Ettus Research LLC\" serial=\"3XYZ0001\"\n\
        device 2 2500:0022 bus=\"1\" ports=3 manufacturer=\"Cypress\" serial=\"0000000004BE\"\n\
        device 3 04b4:00f3 bus=\"1\" ports=4 manufacturer=\"Cypress\"\n\
        device 4 3923:7814 bus=\"2\" ports=1.4 manufacturer=\"National Instruments Corp.\" serial=\"3ABC0002\"\n\
        device 5 04b4:00f0 bus=\"1\" ports=5\n\
        device 6 0bda:2838 bus=\"1\" ports=6\n";
    let bus = FakeUsb::from_text(text).unwrap();
    let list = bus.devices().unwrap();
    let claims: Vec<Option<String>> = list.iter().map(|d| (FAMILY.claims)(d, &list)).collect();
    assert_eq!(
        claims,
        [
            Some("usrp:3xyz0001".into()),
            Some("usrp:@1-3".into()),
            None,
            Some("usrp:3abc0002".into()),
            None,
            None
        ]
    );
    assert_eq!((FAMILY.family, FAMILY.driver), ("usrp", "usrp"));
    // The first-device and index selectors take only the ids of the maker; a bus position also takes the generic ids.
    use sdrkit_driver_usrp::{is_usrp, state, DeviceState, Selector};
    assert_eq!(list.iter().filter(|d| is_usrp(d)).count(), 3);
    assert_eq!(state(&list[2]), Some(DeviceState::Generic));
    assert_eq!(state(&list[1]), Some(DeviceState::Bootloader));
    assert!(!Selector::First.matches(&list[2]));
    assert!(Selector::Path("1-4".into()).matches(&list[2]));
    bus.check().unwrap();
}

#[test]
fn the_board_steps_follow_the_order_of_the_specification() {
    // The model run, then the control packets without the SPI transfers of the chip and the reference PLL.
    let (mut m, mut b) = opened();
    b.start(&mut m).unwrap();
    b.apply(&mut m, &RxSettings { freq: 2.4e9, ..first() }).unwrap();
    b.stop(&mut m).unwrap();
    b.shutdown(&mut m).unwrap();
    let spi = |w: &(Target, u32, u32)| w.0 == Target::Core && matches!((w.1, w.2), (8..=10, _) | (32, 1));
    let got: Vec<(Target, u32, u32)> = m.writes().into_iter().filter(|w| !spi(w)).collect();

    let (core, radio) = (Target::Core, Target::Radio0);
    let mut want = vec![
        (core, 32, 0),     // signature and compatibility
        (core, 16, 0x148), // band pins of 800 MHz with the swap bit
        (core, 32, 2),     // reference clock lock and GPSDO status
        (core, 16, 0x14C), // chip reset
        (core, 16, 0x148),
    ];
    for i in 0..100 {
        want.extend([(radio, 21, sdrkit_driver_usrp::board::test_word(i)), (radio, 32, 0)]);
    }
    want.extend([
        (radio, 17, 0),
        (radio, 100, 2040),
        (radio, 101, 0xA0),
        (radio, 147, 0),
        (radio, 144, 0),
    ]);
    for i in 0..100 {
        want.extend([
            (radio, 22, sdrkit_driver_usrp::board::test_word(i) & 0xFFF0_FFF0),
            (radio, 32, 3),
        ]);
    }
    want.extend([
        (radio, 22, 0),
        (radio, 128, 0), // time self test
        (radio, 129, 0),
        (radio, 130, 1),
        (radio, 32, 1),
        (core, 48, 2), // PPS from the internal generator
        (radio, 146, 0x320),
        (radio, 145, 0x9B57),
        // The settings of the open: decimation 32 (two half-bands, CIC 8).
        (radio, 146, 0x308),
        (radio, 145, proto::rx_scale(8)),
        // The start of section 11.4 after the stream set-up and the front end of RX2.
        (radio, 136, 0),
        (radio, 100, 2040),
        (radio, 101, 0xA0),
        (radio, 12, 0x48),
        (radio, 13, 0x4C),
        (radio, 14, 0x48),
        (radio, 15, 0x4C),
        (radio, 96, 0xE000_0001),
        (radio, 97, 0),
        (radio, 98, 0),
        (core, 16, 0x150), // the retune to 2.4 GHz: band B
        (radio, 96, 0x9000_0000),
        (radio, 97, 0),
        (radio, 98, 0),
        (core, 32, 0), // the shutdown: one readback, the front end off
        (radio, 12, 0x48),
        (radio, 13, 0x48),
        (radio, 14, 0x48),
        (radio, 15, 0x48),
    ]);
    assert_eq!(got, want);
}
