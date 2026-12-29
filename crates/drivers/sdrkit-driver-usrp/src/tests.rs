//! The cold start on the scripted bus with made-up images, and the form of the settings.

use super::*;
use sdrkit_core::{MemStorage, Value};
use sdrkit_driver_core::RadioSetting;
use sdrkit_driver_usb::{BulkItem, FakeUsb, Script, UsbId};

#[allow(dead_code)]
pub(crate) mod build {
    use crate as usrp;
    include!("../tests/common/build.rs");
}
use build::*;

fn quick() -> Timing {
    Timing {
        ep0: Ep0Timing {
            poll: Duration::ZERO,
            ..Ep0Timing::default()
        },
        board: BoardTiming {
            loopback: Duration::ZERO,
            time_test: Duration::from_millis(1),
        },
        firmware_settle: Duration::ZERO,
        ready_poll: Duration::from_millis(2),
        drain: Duration::ZERO,
        ..Timing::default()
    }
}

#[test]
fn a_board_without_firmware_gets_its_firmware_and_fpga_image() {
    let fw_text = image::intel_hex(
        &[
            (0x4000_3000, &[1, 2, 3, 4, 5, 6, 7, 8]),
            (0x4000_3008, &[9, 10, 11, 12]),
        ],
        0x4000_3000,
    );
    let fpga: Vec<u8> = (0..200u32).map(|i| (i * 13) as u8).collect();
    let storage = Arc::new(MemStorage::new());
    storage
        .write(&StorePath::new("fw.hex").unwrap(), fw_text.as_bytes())
        .unwrap();
    storage.write(&StorePath::new("fpga.bin").unwrap(), &fpga).unwrap();

    // The model run: the bring-up of a B200 at board revision 5, then the settings of the open.
    let mut m = FpgaModel::new(Model::B200, 16_000);
    let mut b = Board::new(Model::B200, 5);
    b.bring_up(&mut m, &quick().board).unwrap();
    let s = board::RxSettings {
        master_clock: 32e6,
        decimation: 32,
        freq: 100e6,
        gain: 30,
        bandwidth: 32e6,
        antenna: proto::RxAntenna::Rx2,
    };
    b.apply(&mut m, &s).unwrap();
    b.shutdown(&mut m).unwrap();
    let (control, responses) = m.lines(2, 0);

    let boot = "device 1 2500:0020 bus=\"1\" ports=2 manufacturer=\"Cypress\" serial=\"0000000004BE\"";
    let text = format!(
        "sdrkit-usb 1\nmode strict\n{boot}\nopen 1\nclaim 1 0\nout 1 40 a0 3000 4000 0102030405060708\n\
         out 1 40 a0 3008 4000 090a0b0c\nout 1 40 a0 3000 4000 - -> !unplugged\nunplug 1\n\
         plug 2 2500:0020 bus=\"1\" ports=2 manufacturer=\"Ettus Research LLC\" serial=\"{SERIAL}\"\n{}{}{control}",
        open_lines(2, 1, 5),
        fpga_load_lines(2, &fpga),
    );
    let mut script = Script::parse(&text).unwrap();
    for r in responses {
        script.bulk(BulkItem::data(UsbId(2), proto::EP_CTRL_IN, r));
    }
    let bus = FakeUsb::new(script);
    let driver = UsrpDriver::new(Arc::new(bus.clone()))
        .with_storage(storage)
        .with_timing(quick())
        .expecting(FpgaLimits { min: 100, max: 1000 });
    let schema = driver.descriptor().decl().schema().clone();
    let mut v = Values::defaults(&schema);
    v.set(own_id(UsrpSetting::Firmware), &Value::Text("fw.hex".into()))
        .unwrap();
    v.set(own_id(UsrpSetting::FpgaImage), &Value::Text("fpga.bin".into()))
        .unwrap();
    v.set(RadioSetting::Centre.id(), &Value::Hz(100e6)).unwrap();
    v.set(RadioSetting::Rate.id(), &Value::Hz(1e6)).unwrap();
    v.set(RadioSetting::Gain.id(), &Value::F64(30.0)).unwrap();
    let src = driver.open("usrp:", &v).unwrap();
    drop(src);
    bus.check().unwrap();
}

#[test]
fn a_missing_image_names_the_file_for_the_model() {
    let e = needed(Some(Model::B210), ImageKind::Fpga).to_string();
    assert!(e.contains("usrp_b210_fpga.bin") && e.contains("fpga_image"), "{e}");
    let e = needed(None, ImageKind::Firmware).to_string();
    assert!(e.contains("usrp_b200_fw.hex") && e.contains("firmware"), "{e}");
}

#[test]
fn the_settings_follow_the_form() {
    let driver = UsrpDriver::new(Arc::new(sdrkit_driver_usb::NoUsb));
    assert_eq!(form::check(driver.descriptor().decl().schema()), Vec::<String>::new());
}
