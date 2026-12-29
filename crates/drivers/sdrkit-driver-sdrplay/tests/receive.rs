//! Receive on the scripted bus: open, set-up, double start, samples unpacked to 16-bit I/Q, a retune and a gain change
//! while streaming, loss from the packet counters, the stop and power-down, and the refusals of the firmware rules.

mod common;

use common::*;
use sdrkit_core::{Choice, MemStorage, SettingSet, Storage, StorePath, Value};
use sdrkit_driver_core::{DriverError, Link, Retuned, SourceDriver};
use sdrkit_driver_sdrplay::{Antenna, SdrplayDriver, FAMILY};
use sdrkit_driver_usb::{BulkItem, FakeUsb, Script, UsbBus, UsbId};
use std::sync::Arc;

/// Open, claim, the set-up of test 3, the start, `middle`, then the stop and the power-down of test 29.
fn session(middle: &str) -> String {
    format!(
        "sdrkit-usb 1\nmode strict\n{}\nopen 1\nclaim 1 0\n{}{}{}",
        device_line(1, "0208"),
        script_lines(1, &format!("{}, {START}", test_3_list()), ""),
        middle,
        script_lines(1, &format!("45 0000 0000, 4B 12FF 0040, 4B 12FF 0040, {POWER_DOWN}"), "00000000"),
    )
}

#[test]
fn a_session_streams_retunes_changes_gain_and_powers_down() {
    let middle = script_lines(
        1,
        "41 F309 00FF, 41 7209 213E, 41 9109 00C1, 4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040",
        "",
    );
    let mut script = Script::parse(&session(&middle)).unwrap();
    for (i, first) in [-8192i16, 100, 7000].iter().enumerate() {
        script.bulk(BulkItem::data(UsbId(1), 0x81, packet_14(252 * i as u32, *first)));
    }
    let bus = FakeUsb::new(script);
    let mut src = open(&bus, &test_3_values());
    assert_eq!(sdrkit_driver_core::form::check_capabilities(src.capabilities()), Vec::<String>::new());
    let (w, mut r) = ring_cs16();
    let started = src.start(w).unwrap();
    assert_eq!(started.rate_hz, 2e6);
    assert_eq!(started.centre_hz, 100.9e6);
    let want: Vec<u8> = [-8192i16, 100, 7000].iter().flat_map(|&f| cs16_of_14(f)).collect();
    assert!(read_bytes(&mut r, want.len()) == want, "the samples differ");

    let mut v = test_3_values();
    v.set(sdrkit_driver_core::RadioSetting::Centre.id(), &Value::Hz(100.0e6)).unwrap();
    assert!(matches!(src.apply(&v), Ok(Retuned::Live(_))));
    let schema = SdrplayDriver::new(Arc::new(bus.clone()), None).descriptor().decl().schema().clone();
    v.set(schema.id("if_reduction").unwrap(), &Value::I64(25)).unwrap();
    assert!(matches!(src.apply(&v), Ok(Retuned::Live(_))));
    // A change of tuner needs a new set-up: nothing is sent.
    v.set(schema.id("antenna").unwrap(), &Value::Choice(Antenna::TunerB.index())).unwrap();
    assert_eq!(src.apply(&v).ok(), Some(Retuned::NeedsRestart));
    src.stop();
    assert_eq!(src.link(), Link::Stopped);
    bus.check().unwrap();
}

#[test]
fn a_rate_change_that_needs_it_stops_and_starts_the_device_inside_the_driver() {
    // Test 19 through the source: the runner adds no stop or start of its own.
    let middle = script_lines(
        1,
        "45 0000 0000, CANCEL, 41 0003 0113, 41 9407 000C, 41 0004 0000, 41 0703 01CA, QUEUE, 43 0000 0000, \
         41 8109 00C2, 4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040",
        "",
    );
    let bus = FakeUsb::from_text(&session(&middle)).unwrap();
    let mut v = test_3_values();
    // A fixed bandwidth: with 0 it follows the rate, and a band write would follow the rate change.
    v.set(sdrkit_driver_core::RadioSetting::Bandwidth.id(), &Value::Hz(1.536e6)).unwrap();
    let mut src = open(&bus, &v);
    let (w, _r) = ring_cs16();
    src.start(w).unwrap();
    v.set(sdrkit_driver_core::RadioSetting::Rate.id(), &Value::Hz(10e6)).unwrap();
    match src.apply(&v) {
        Ok(Retuned::Live(s)) => assert_eq!(s.rate_hz, 10e6),
        other => panic!("{other:?}"),
    }
    src.stop();
    bus.check().unwrap();
}

#[test]
fn a_session_on_tuner_b_with_the_bias_tee() {
    let set_up = test_3_list()
        .replace("4A 137F 0040, 4A 0000", "4A 13FF 0040, 4A 0000")
        .replace(
            "4A 12A4 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13FF 0040",
            "4A 123F 0040, 4A 13C8 0040, 4B 12FF 0040, 4B 13FF 0040",
        )
        .replace("4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040", "4B 13FF 0040, 4A 13CC 0040, 4B 13DF 0040");
    // Close of section 5.8 with tuner 2 alone: B12 with the bias tee off, B13 with bits 0 and 1 set.
    let text = format!(
        "sdrkit-usb 1\nmode strict\n{}\nopen 1\nclaim 1 0\n{}{}",
        device_line(1, "0208"),
        script_lines(1, &format!("{set_up}, 4B 12FD 0040, {START}, 45 0000 0000"), ""),
        script_lines(1, &format!("4B 12FF 0040, 4B 13DF 0040, {POWER_DOWN}"), "00000000"),
    );
    let bus = FakeUsb::from_text(&text).unwrap();
    let schema = SdrplayDriver::new(Arc::new(bus.clone()), None).descriptor().decl().schema().clone();
    let mut v = test_3_values();
    v.set(schema.id("antenna").unwrap(), &Value::Choice(Antenna::TunerB.index())).unwrap();
    v.set(sdrkit_driver_core::RadioSetting::BiasTee.id(), &Value::Bool(true)).unwrap();
    let mut src = open(&bus, &v);
    assert!(src.capabilities().has_bias_tee);
    let (w, _r) = ring_cs16();
    src.start(w).unwrap();
    src.stop();
    bus.check().unwrap();
}

#[test]
fn the_firmware_setting_reads_the_file_of_the_storage() {
    let text = format!("sdrkit-usb 1\nmode strict\n{}\n", device_line(1, "0200"));
    let bus = FakeUsb::from_text(&text).unwrap();
    let storage = Arc::new(MemStorage::new());
    storage.write(&StorePath::new("wrong.bin").unwrap(), &[0u8; 6115]).unwrap();
    let schema = SdrplayDriver::new(Arc::new(bus.clone()), None).descriptor().decl().schema().clone();
    let with = |name: &str| {
        let mut v = values(&[]);
        v.set(schema.id("firmware").unwrap(), &Value::Text(name.into())).unwrap();
        v
    };
    let open_with = |storage: Option<Arc<MemStorage>>, name: &str| {
        let d = SdrplayDriver::new(Arc::new(bus.clone()), None).with_timing(timing());
        let d = match storage {
            Some(s) => d.with_storage(s),
            None => d,
        };
        d.open("sdrplay:", &with(name)).err().unwrap()
    };
    let e = open_with(Some(storage.clone()), "wrong.bin");
    assert!(e.to_string().contains("not the RSPduo firmware"), "{e}");
    assert!(matches!(open_with(Some(storage), "missing.bin"), DriverError::Storage { .. }));
    assert!(open_with(None, "wrong.bin").to_string().contains("no storage"));
    bus.check().unwrap();
}

#[test]
fn a_counter_gap_is_reported_as_lost_samples() {
    let mut script = Script::parse(&session("")).unwrap();
    for c in [0u32, 252, 756, 1008] {
        script.bulk(BulkItem::data(UsbId(1), 0x81, packet_14(c, 0)));
    }
    let bus = FakeUsb::new(script);
    let mut src = open(&bus, &test_3_values());
    let (w, mut r) = ring_cs16();
    src.start(w).unwrap();
    read_bytes(&mut r, 4 * 1008);
    wait_for("the loss report", || src.loss().is_some_and(|l| l.radio_lost == 252));
    src.stop();
    bus.check().unwrap();
}

#[test]
fn a_stall_at_the_start_restarts_the_device_and_the_stream_comes_back() {
    let set_up_and_start = |dev| script_lines(dev, &format!("{}, {START}", test_3_list()), "");
    let text = format!(
        "sdrkit-usb 1\nmode strict\n{}\nopen 1\nclaim 1 0\n{}out 1 40 41 8008 0000 -\n\
         out 1 40 40 0001 0000 - -> !unplugged\nunplug 1\nplug {}\nopen 2\nclaim 2 0\n{}{}",
        device_line(1, "0208"),
        set_up_and_start(1),
        device_line(2, "0208").trim_start_matches("device "),
        set_up_and_start(2),
        script_lines(2, &format!("45 0000 0000, 4B 12FF 0040, 4B 12FF 0040, {POWER_DOWN}"), "00000000"),
    );
    let mut script = Script::parse(&text).unwrap();
    script.bulk(BulkItem {
        kind: sdrkit_driver_usb::BulkKind::Error(sdrkit_driver_usb::UsbError::Stall),
        ..BulkItem::data(UsbId(1), 0x81, Vec::new())
    });
    script.bulk(BulkItem::data(UsbId(2), 0x81, packet_14(0, 5)));
    let bus = FakeUsb::new(script);
    let mut src = open(&bus, &test_3_values());
    let (w, mut r) = ring_cs16();
    src.start(w).unwrap();
    assert!(read_bytes(&mut r, 4 * 252) == cs16_of_14(5), "the samples differ");
    src.stop();
    bus.check().unwrap();
}

#[test]
fn a_second_stall_after_the_restart_does_not_restart_the_device_again() {
    let set_up_and_start = |dev| script_lines(dev, &format!("{}, {START}", test_3_list()), "");
    // The script has one restart, of the first device. A restart of the second one would be a request that the strict
    // script does not have.
    let text = format!(
        "sdrkit-usb 1\nmode strict\n{}\nopen 1\nclaim 1 0\n{}out 1 40 41 8008 0000 -\n\
         out 1 40 40 0001 0000 - -> !unplugged\nunplug 1\nplug {}\nopen 2\nclaim 2 0\n{}{}",
        device_line(1, "0208"),
        set_up_and_start(1),
        device_line(2, "0208").trim_start_matches("device "),
        set_up_and_start(2),
        script_lines(2, &format!("45 0000 0000, 4B 12FF 0040, 4B 12FF 0040, {POWER_DOWN}"), "00000000"),
    );
    let mut script = Script::parse(&text).unwrap();
    for id in [1, 2] {
        script.bulk(BulkItem {
            kind: sdrkit_driver_usb::BulkKind::Error(sdrkit_driver_usb::UsbError::Stall),
            ..BulkItem::data(UsbId(id), 0x81, Vec::new())
        });
    }
    let bus = FakeUsb::new(script);
    let mut src = open(&bus, &test_3_values());
    let (w, _r) = ring_cs16();
    src.start(w).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    src.stop();
    drop(src);
    // The source may open the device once more to try again; it must not send the restart.
    if let Err(e) = bus.check() {
        let text = format!("{e:?}");
        assert!(text.contains("open 2") && !text.contains("8008"), "{text}");
    }
}

#[test]
fn a_device_without_firmware_needs_the_file() {
    let text = format!("sdrkit-usb 1\nmode strict\n{}\n", device_line(1, "0200"));
    let bus = FakeUsb::from_text(&text).unwrap();
    let e = SdrplayDriver::new(Arc::new(bus.clone()), None)
        .with_timing(timing())
        .open("sdrplay:", &values(&[]))
        .err()
        .unwrap();
    let text = e.to_string();
    assert!(text.contains("6115 bytes"), "{text}");
    assert!(text.contains("f2a9451acd81fd8f09c5a0e506335d5d1ec9ab2c4ed53dd98de5cfff2a249387"), "{text}");

    // A wrong file is refused before any request.
    for image in [vec![0u8; 6115], vec![0u8; 100]] {
        let e = SdrplayDriver::new(Arc::new(bus.clone()), Some(image.into()))
            .with_timing(timing())
            .open("sdrplay:", &values(&[]))
            .err()
            .unwrap();
        assert!(matches!(e, DriverError::Driver(_)), "{e:?}");
    }
    bus.check().unwrap();
}

#[test]
fn the_family_claims_both_states_and_pins_the_serial_or_the_position() {
    let text = format!(
        "sdrkit-usb 1\n{}\n{}\ndevice 3 1df7:3020 bus=\"2\" ports=1.4 release=0208\ndevice 4 0bda:2838 bus=\"1\" ports=3\n",
        device_line(1, "0200"),
        device_line(2, "0208").replace("serial=\"0000A1B2\"", "serial=\"0000C3D4\"")
    );
    let bus = FakeUsb::from_text(&text).unwrap();
    let list = bus.devices().unwrap();
    let claims: Vec<Option<String>> = list.iter().map(|d| (FAMILY.claims)(d, &list)).collect();
    assert_eq!(
        claims,
        [
            Some("sdrplay:0000a1b2".into()),
            Some("sdrplay:0000c3d4".into()),
            Some("sdrplay:@2-1.4".into()),
            None
        ]
    );
    assert_eq!(FAMILY.family, "sdrplay");
    assert_eq!(FAMILY.driver, "sdrplay");
    bus.check().unwrap();
}

#[cfg(feature = "bundled-firmware")]
#[test]
fn the_firmware_of_the_build_is_the_firmware_of_the_rspduo() {
    let image = sdrkit_driver_sdrplay::bundled_firmware().unwrap();
    assert!(sdrkit_driver_sdrplay::firmware::Firmware::check(image).is_ok());
}
