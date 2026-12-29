//! The acceptance tests of section 9 of the specification on a logging wire: set-up, retune, band change, gain,
//! bandwidth, rate, correction, synchronous mode, notches, outputs, DC calibration, Hi-Z port, close and refusals.

mod common;

use common::*;
use sdrkit_driver_sdrplay::control::{Control, Refusal, Settings};
use sdrkit_driver_sdrplay::proto::{self, format, IfMode, Mode, ALT_BULK, ALT_ISO};
use sdrkit_driver_sdrplay::SdrplayError;

fn refused(r: Result<(), SdrplayError>) -> Refusal {
    match r {
        Err(SdrplayError::Refused(r)) => r,
        other => panic!("not refused: {other:?}"),
    }
}

/// Applies `f` to a copy of the settings of `c` and returns the requests.
fn change(c: &mut Control, rec: &mut Rec, f: impl FnOnce(&mut Settings)) -> Vec<String> {
    let mut s = c.settings().clone();
    f(&mut s);
    c.apply(rec, &s).unwrap();
    rec.take()
}

#[test]
fn test_3_set_up_of_tuner_1() {
    let mut c = Control::new(test_3()).unwrap();
    let mut rec = Rec::default();
    c.setup(&mut rec, ALT_BULK).unwrap();
    assert_eq!(rec.take(), list(&test_3_list()));
    assert_eq!(c.ports(), [0xa6, 0x7f, 0xff, 0xfb]);
}

#[test]
fn test_4_set_up_of_tuner_2() {
    let mut c = Control::new(single(Mode::Tuner2, tuner(100_900_000, 5, 40))).unwrap();
    let mut rec = Rec::default();
    c.setup(&mut rec, ALT_BULK).unwrap();
    let want = test_3_list()
        .replace("4A 137F 0040, 4A 0000", "4A 13FF 0040, 4A 0000")
        .replace(
            "4A 12A4 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13FF 0040",
            "4A 123F 0040, 4A 13C8 0040, 4B 12FF 0040, 4B 13FF 0040",
        )
        .replace(
            "4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040",
            "4B 13FF 0040, 4A 13CC 0040, 4B 13DF 0040",
        );
    assert_eq!(rec.take(), list(&want));
}

#[test]
fn test_5_set_up_at_low_if_on_alternate_setting_1() {
    let mut s = single(Mode::Tuner1, tuner(100_000_000, 0, 59));
    s.if_mode = IfMode::Low1620;
    s.rate_hz = 6e6;
    let mut c = Control::new(s).unwrap();
    let mut rec = Rec::default();
    c.setup(&mut rec, ALT_ISO).unwrap();
    let want = format!(
        "{}, ALT 1, 41 0C05 0000, 41 0E09 0000, 41 0000 0002, 41 0102 0048, 41 8509 28BB, 41 9407 0004, \
         41 1609 2000, 41 2009 04D4, 4A 12A4 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13FF 0040, 41 F309 00FF, \
         41 3209 21A1, 41 0D09 0000, 41 0E09 0000, 41 B109 00C3, 4B 12DF 0040, 4A 12A4 0040, 4B 13FF 0040, \
         41 0004 0000, 41 0B03 0159",
        setup_head("7F")
    );
    assert_eq!(rec.take(), list(&want));
}

/// The dual set-up of section 7.5 at `rate`.
fn dual(rate: f64, if_mode: IfMode) -> Vec<String> {
    let t = tuner(100_900_000, 5, 40);
    let s = Settings {
        mode: Mode::Dual,
        if_mode,
        rate_hz: rate,
        tuners: [t, t],
        ..Settings::default()
    };
    let mut c = Control::new(s).unwrap();
    let mut rec = Rec::default();
    c.setup(&mut rec, ALT_BULK).unwrap();
    rec.take()
}

const DUAL_6: &str = "41 0C05 0000, 41 0E09 0000, 41 0000 0002, 41 0102 0048, 41 8509 28BB, 41 9407 0000, \
    41 1609 2000, 41 2009 04D4, 4A 12A4 0040, 4A 1388 0040, 4B 12FF 0040, 4B 13FF 0040, 41 F309 00FF, 41 F209 221D, \
    41 0D09 0000, 41 0E09 0000, 4A 1348 0040, 41 8109 00C2, 4B 12DF 0040, 4A 12A6 0040, 4B 13FB 0040, 4A 13C8 0040, \
    41 8109 00C2, 4B 13FA 0040, 4A 13CC 0040, 4B 13DA 0040, 41 0004 0000, 41 0B03 0159";

#[test]
fn test_6_dual_set_up_at_6_ms() {
    let want = format!("{}, ALT 3, {DUAL_6}", setup_head("BF"));
    assert_eq!(dual(6e6, IfMode::Low1620), list(&want));
}

#[test]
fn test_7_dual_set_up_at_8_ms() {
    let body = DUAL_6
        .replace("41 9407 0000", "41 8507 0000")
        .replace("41 2009 04D4", "41 2009 04C4")
        .replace("41 F209 221D", "41 3209 2238")
        .replace("41 0B03 0159", "41 0703 0198");
    let want = format!("{}, ALT 3, {body}", setup_head("BF"));
    assert_eq!(dual(8e6, IfMode::Low2048), list(&want));
}

#[test]
fn test_8_retune_in_the_same_row() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    let got = change(&mut c, &mut rec, |s| s.tuners[0].freq_hz = 100_000_000);
    assert_eq!(got, list("41 F309 00FF, 41 7209 213E"));
}

#[test]
fn test_9_to_11_band_changes() {
    for (freq, want) in [
        (
            1_000_000,
            "41 1009 04FE, 4A 12A0 0040, 4A 137F 0040, 4B 12FE 0040, 4B 13FB 0040, 41 F309 00FF, 41 3209 141F, \
             41 0D09 0000, 41 0E09 0000, 41 8109 00CE, 4B 12FE 0040, 4A 12A0 0040, 4B 13EF 0040",
        ),
        (
            420_000_000,
            "41 8009 04F4, 4A 12A4 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13FB 0040, 41 F309 00FF, 41 B209 115D, \
             41 0D09 0000, 41 0E09 0000, 41 8109 00E2, 4B 12FF 0040, 4A 12A6 0040, 4B 13FF 0040",
        ),
        (
            1_000_000_000,
            "41 0009 04F5, 4A 12B4 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13FB 0040, 41 F309 00FF, 41 3209 149C, \
             41 0D09 0000, 41 0E09 0000, 41 8109 00C2, 4B 12FF 0040, 4A 12B6 0040, 4B 13F7 0040",
        ),
    ] {
        let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
        let got = change(&mut c, &mut rec, |s| s.tuners[0].freq_hz = freq);
        assert_eq!(got, list(want), "{freq} Hz");
    }
}

#[test]
fn test_12_band_change_with_calibration() {
    let (mut c, mut rec) = after_setup(single(Mode::Tuner1, tuner(300_000_000, 5, 40)), ALT_BULK);
    rec.reply = [0x0f, 0x88, 0x29, 0x0e];
    let got = change(&mut c, &mut rec, |s| s.tuners[0].freq_hz = 379_900_000);
    let want = "41 1009 04FE, 4A 12A8 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13FB 0040, 41 F309 00FF, 41 5209 273B, \
        41 1C09 0000, 41 0009 0000, C0 42, 41 1009 02FE, 41 F309 00FF, 41 5209 273B, 41 FD09 0001, 41 8E09 6A30, \
        41 8109 00C2, 4B 12FF 0040, 4A 12AA 0040, 4B 13FB 0040";
    assert_eq!(got, list(want));
}

#[test]
fn test_13_and_14_gain_changes() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    let got = change(&mut c, &mut rec, |s| s.tuners[0].gr = 25);
    assert_eq!(got, list("41 9109 00C1, 4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040"));

    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    let b13 = ["FF", "FB", "F7", "EF", "FF", "FB", "F7", "EF", "EF", "EF"];
    for (state, b13) in b13.iter().enumerate() {
        let got = change(&mut c, &mut rec, |s| {
            s.tuners[0].lna_state = state as u8;
            s.tuners[0].gr = 39;
        });
        assert_eq!(got.len(), 4);
        let got = change(&mut c, &mut rec, |s| s.tuners[0].gr = 40);
        let word = match state {
            8 => "41 8109 00D2",
            9 => "41 8109 00E2",
            _ => "41 8109 00C2",
        };
        let (b12, a12) = if state < 4 { ("DF", "A4") } else { ("FF", "A6") };
        let want = format!("{word}, 4B 12{b12} 0040, 4A 12{a12} 0040, 4B 13{b13} 0040");
        assert_eq!(got, list(&want), "state {state}");
    }
}

#[test]
fn test_15_gain_out_of_range_is_refused() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    for f in [|s: &mut Settings| s.tuners[0].gr = 60, |s: &mut Settings| s.tuners[0].lna_state = 10] {
        let mut s = c.settings().clone();
        f(&mut s);
        let r = refused(c.apply(&mut rec, &s));
        assert!(matches!(r, Refusal::Gain | Refusal::LnaState));
        assert!(rec.log.is_empty());
    }
    assert_eq!(c.settings(), &test_3());
}

#[test]
fn test_16_bandwidth() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    let got = change(&mut c, &mut rec, |s| s.tuners[0].bandwidth_hz = 200_000);
    let want = "41 2009 0434, 4A 12A4 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13FB 0040, 41 F309 00FF, 41 B209 2176, \
        41 8109 00C2, 4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040";
    assert_eq!(got, list(want));
}

#[test]
fn test_17_to_19_rate_changes() {
    let gain = "41 8109 00C2, 4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040";
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    c.start(&mut rec).unwrap();
    rec.log.clear();
    c.set_rate(&mut rec, 2e6).unwrap();
    assert_eq!(rec.take(), list("41 0004 0000, 41 1F03 0108"));
    c.set_rate(&mut rec, 3e6).unwrap();
    let want = format!(
        "45 0000 0000, CANCEL, 41 0003 0113, 41 9407 0000, 41 0004 0000, 41 1703 0109, QUEUE, 43 0000 0000, {gain}"
    );
    assert_eq!(rec.take_all(), list(&want));

    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    c.start(&mut rec).unwrap();
    rec.log.clear();
    c.set_rate(&mut rec, 2.048e6).unwrap();
    let want = format!(
        "45 0000 0000, 41 0003 0113, 41 0507 0000, 41 DD04 0624, 41 1F03 0108, 43 0000 0000, {gain}"
    );
    assert_eq!(rec.take(), list(&want));
    c.set_rate(&mut rec, 2.4e6).unwrap();
    assert_eq!(rec.take(), list("41 3304 0333, 41 9F03 0109"));
    assert_eq!(refused(c.set_rate(&mut rec, 10.04e6)), Refusal::Rate);
    assert!(rec.log.is_empty());

    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    c.start(&mut rec).unwrap();
    rec.log.clear();
    c.set_rate(&mut rec, 10e6).unwrap();
    let want = format!(
        "45 0000 0000, 41 0003 0113, 41 9407 000C, 41 0004 0000, 41 0703 01CA, 43 0000 0000, {gain}"
    );
    assert_eq!(rec.take(), list(&want));
}

#[test]
fn test_20_and_21_frequency_correction() {
    for (ppm, want) in [
        (1.0, "41 2309 00E6, 41 B209 2176, 41 EF04 0FFF, 41 9F03 0117"),
        (-10.0, "41 4309 0002, 41 D209 2176, 41 A804 0000, 41 1F03 0118"),
    ] {
        let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
        let got = change(&mut c, &mut rec, |s| s.ppm = ppm);
        assert_eq!(got, list(want), "{ppm} ppm");
    }
}

#[test]
fn test_22_synchronous_updates() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    let got = change(&mut c, &mut rec, |s| s.sync_period = 200_000);
    assert_eq!(got, list("41 4012 830D, 41 0013 0000, 41 0014 0000"));
    let got = change(&mut c, &mut rec, |s| s.tuners[0].gr = 45);
    assert_eq!(got, list("41 D129 00C2, 4B 12FF 0040, 4A 12A6 0040, 4B 13FB 0040"));
    let got = change(&mut c, &mut rec, |s| s.tuners[0].freq_hz = 101_900_000);
    assert_eq!(got, list("41 F329 00FF, 41 3229 21B5"));
}

#[test]
fn test_23_and_24_notch_and_clock_output() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    assert_eq!(change(&mut c, &mut rec, |s| s.tuners[0].fm_notch = true), list("4B 12EF 0040"));
    assert_eq!(change(&mut c, &mut rec, |s| s.tuners[0].fm_notch = false), list("4B 12FF 0040"));
    assert_eq!(change(&mut c, &mut rec, |s| s.clock_out = true), list("4A 1286 0040"));
    assert_eq!(change(&mut c, &mut rec, |s| s.clock_out = false), list("4A 12A6 0040"));
}

#[test]
fn test_25_and_26_bias_tee() {
    let (mut c, mut rec) = after_setup(single(Mode::Tuner2, tuner(100_900_000, 5, 40)), ALT_BULK);
    assert_eq!(change(&mut c, &mut rec, |s| s.bias_tee = true), list("4B 12FD 0040"));
    assert_eq!(change(&mut c, &mut rec, |s| s.bias_tee = false), list("4B 12FF 0040"));

    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    let mut s = c.settings().clone();
    s.bias_tee = true;
    assert_eq!(refused(c.apply(&mut rec, &s)), Refusal::BiasTee);
    assert!(rec.log.is_empty());
}

#[test]
fn test_27_dc_calibration() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    assert_eq!(change(&mut c, &mut rec, |s| s.dc.track = 20), list("41 4609 2001"));
}

#[test]
fn test_28_high_impedance_port() {
    let (mut c, mut rec) = after_setup(single(Mode::Tuner1, tuner(7_000_000, 2, 40)), ALT_BULK);
    let got = change(&mut c, &mut rec, |s| s.tuners[0].hi_z = true);
    let want = "41 1009 04F6, 4A 12A2 0040, 4A 137F 0040, 4B 12FF 0040, 4B 13F7 0040, 41 F309 00FF, 41 3209 151F, \
        41 0D09 0000, 41 0E09 0000, 41 8109 00CA, 4B 12FF 0040, 4A 12A2 0040, 4B 13FF 0040";
    assert_eq!(got, list(want));

    let (mut c, mut rec) = after_setup(single(Mode::Tuner1, tuner(7_000_000, 5, 40)), ALT_BULK);
    let mut s = c.settings().clone();
    s.tuners[0].hi_z = true;
    assert_eq!(refused(c.apply(&mut rec, &s)), Refusal::LnaState);
    assert!(rec.log.is_empty());
}

#[test]
fn test_29_close() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    c.start(&mut rec).unwrap();
    rec.log.clear();
    c.stop(&mut rec).unwrap();
    c.power_down(&mut rec).unwrap();
    let want = format!("45 0000 0000, CANCEL, 4B 12FF 0040, 4B 12FF 0040, {POWER_DOWN}");
    assert_eq!(rec.take_all(), list(&want));
    assert!(!c.is_set_up());
}

#[test]
fn test_30_calibration_replies() {
    assert_eq!(proto::calibration([0x0f, 0x88, 0x29, 0x0e]), Some((0x0001fd, 0x6a308e)));
    assert_eq!(proto::calibration([0x13, 0x50, 0x31, 0x0e]), Some((0x00027d, 0x6c290e)));
    assert_eq!(proto::calibration([0x0f, 0xbe, 0xe1, 0x0c]), Some((0x0001fd, 0x3833ee)));
    assert_eq!(proto::calibration([0, 0, 0, 0]), None);
}

#[test]
fn a_calibration_reply_outside_the_rule_sends_no_calibration_words() {
    let (mut c, mut rec) = after_setup(single(Mode::Tuner1, tuner(300_000_000, 5, 40)), ALT_BULK);
    let mut s = c.settings().clone();
    s.tuners[0].freq_hz = 379_900_000;
    assert_eq!(c.apply(&mut rec, &s), Err(SdrplayError::Calibration([0; 4])));
    assert_eq!(rec.log.last().map(String::as_str), Some("C0 42"));
}

#[test]
fn test_31_values_outside_the_ranges_are_refused() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    for (f, want) in [
        (500, Refusal::Frequency),
        (2_100_000_000, Refusal::Frequency),
    ] {
        let mut s = c.settings().clone();
        s.tuners[0].freq_hz = f;
        assert_eq!(refused(c.apply(&mut rec, &s)), want);
    }
    assert_eq!(refused(c.set_rate(&mut rec, 11e6)), Refusal::Rate);
    let mut s = test_3();
    s.if_mode = IfMode::Low450;
    assert!(matches!(Control::new(s), Err(SdrplayError::Refused(Refusal::IfMode))));
    assert!(rec.log.is_empty());
    assert_eq!(c.settings(), &test_3());
}

#[test]
fn test_39_low_if_counter_step() {
    let (_, shape) = format(Mode::Tuner1, IfMode::Low1620, 6e6).unwrap();
    assert_eq!(shape.step(), 504);
}

#[test]
fn start_is_the_double_start() {
    let (mut c, mut rec) = after_setup(test_3(), ALT_BULK);
    c.start(&mut rec).unwrap();
    assert_eq!(rec.take_all(), list(START));
    assert!(c.is_streaming());
}
