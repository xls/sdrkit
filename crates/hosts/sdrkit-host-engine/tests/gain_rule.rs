//! The gain of a radio set as the stack of the session wants it, without hardware: a scripted HackRF (a gain of 0 to
//! 102 dB, an RF amplifier, no automatic gain) and a scripted dongle (an automatic gain) on a fake USB bus, read by a
//! stack whose noise and level follow the gain of the radio.

mod common;

use common::*;
use sdrkit_core::net::FakeTransport;
use sdrkit_core::publish::keys;
use sdrkit_core::{
    AutoGain, Clock, Complex32, ConfigError, Facilities, InputInfo, MemStorage, Output, Owner,
    Published, Random, Receiver, Results, ResultsDecl, SettingError, SettingId, StackDescriptor,
    Value, Values,
};
use sdrkit_driver_usb::{BulkItem, FakeUsb, Script, UsbBus, UsbId};
use sdrkit_host_engine::{
    Engine, Input, OwnerRef, RadioId, SessionId, Setup, GAIN_BY_STACK, GAIN_NOTE,
};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The tests share the radio that the stack reads, so they run one at a time.
static ALONE: Mutex<()> = Mutex::new(());
/// The radio whose gain makes the noise and the level of the stack.
static WORLD: Mutex<Option<(Arc<Engine>, RadioId)>> = Mutex::new(None);
/// What the RF amplifier adds to the noise, dB.
static AMP_NOISE_DB: AtomicI64 = AtomicI64::new(0);
/// The stack waits in its first block while this is set.
static HOLD: AtomicBool = AtomicBool::new(false);

/// The rate of the radios, and the samples of one bulk transfer.
const RATE: f64 = 2e6;

/// The gain and the amplifier of the radio of [`WORLD`].
fn radio_now() -> Option<(f64, bool)> {
    let world = WORLD.lock().unwrap().clone();
    let (e, r) = world?;
    e.owner(OwnerRef::Radio(r), |o| {
        let v = o.values()?;
        let amp = v
            .schema()
            .id("amp")
            .ok()
            .and_then(|id| v.value(id).cloned());
        Some((
            v.get(&sdrkit_driver_core::GAIN),
            amp == Some(Value::Bool(true)),
        ))
    })
    .ok()?
}

/// The noise at `gain`: flat at -28 dBFS up to 65 dB, the steps of the converter, then 1 dB for each dB, and the
/// amplifier on top.
fn noise_at(gain: f64, amp: bool) -> f64 {
    let amp = if amp {
        AMP_NOISE_DB.load(Ordering::Relaxed) as f64
    } else {
        0.0
    };
    -28.0 + (gain - 65.0).max(0.0) + amp
}

/// The level that the stack measures, whatever the gain: a second step of a held gain would move the gain again.
const LEVEL_DBFS: f32 = -40.0;

/// A stack that measures the noise and the level that the gain of the radio gives.
struct Probe {
    results: Published,
    values: Values,
    noise: bool,
}

impl Receiver for Probe {
    fn configure(&mut self, _: &InputInfo) -> Result<(), ConfigError> {
        Ok(())
    }
    fn feed(&mut self, _: &[Complex32], _: &mut Output) {
        while HOLD.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let Some((gain, amp)) = radio_now() else {
            return;
        };
        if self.noise {
            self.results.set(&keys::NOISE_DBFS, noise_at(gain, amp));
        }
        self.results.results_mut().update_status(|s| {
            let c = s.level_dbfs != Some(LEVEL_DBFS);
            s.level_dbfs = Some(LEVEL_DBFS);
            c
        });
    }
}

impl Owner for Probe {
    fn schema(&self) -> &Arc<sdrkit_core::Schema> {
        self.values.schema()
    }
    fn values(&self) -> Option<&Values> {
        Some(&self.values)
    }
    fn apply(&mut self, id: SettingId, value: &Value) -> Result<(), SettingError> {
        self.values.set(id, value)
    }
    fn results_decl(&self) -> &Arc<ResultsDecl> {
        self.results.results().decl()
    }
    fn results(&self) -> &Results {
        self.results.results()
    }
}

fn probe(noise: bool, cfg: &sdrkit_core::StackConfig) -> Box<dyn Receiver> {
    let decl = if noise {
        ResultsDecl::new().with_fields(&[&keys::NOISE_DBFS])
    } else {
        ResultsDecl::new()
    };
    Box::new(Probe {
        results: Published::from_decl(Arc::new(decl)),
        values: cfg.settings.clone(),
        noise,
    })
}

static HIGH: StackDescriptor = StackDescriptor {
    id: "high",
    name: "High",
    submodes: &[],
    signal_types: &[],
    make_receiver: |cfg| Ok(probe(true, cfg)),
    auto_gain: AutoGain::High,
    benchmarks: None,
    ..METER_DESC
};

static HIGH_BLIND: StackDescriptor = StackDescriptor {
    id: "high_blind",
    name: "High without noise",
    submodes: &[],
    signal_types: &[],
    make_receiver: |cfg| Ok(probe(false, cfg)),
    auto_gain: AutoGain::High,
    benchmarks: None,
    ..METER_DESC
};

static HOLDS: StackDescriptor = StackDescriptor {
    id: "holds",
    name: "Holds",
    submodes: &[],
    signal_types: &[],
    make_receiver: |cfg| Ok(probe(false, cfg)),
    auto_gain: AutoGain::Hold,
    benchmarks: None,
    ..METER_DESC
};

static AGC: StackDescriptor = StackDescriptor {
    id: "agc",
    name: "Radio AGC",
    submodes: &[],
    signal_types: &[],
    make_receiver: |cfg| Ok(probe(false, cfg)),
    auto_gain: AutoGain::Radio,
    benchmarks: None,
    ..METER_DESC
};

/// An engine with the stacks of the tests on the USB bus `usb`, on a clock that runs.
fn engine_with(net: &FakeTransport, usb: Arc<dyn UsbBus>) -> Arc<Engine> {
    let t0 = std::time::Instant::now();
    let e = Engine::with_usb(
        Setup {
            facilities: Facilities {
                storage: Arc::new(MemStorage::new()),
                clock: Clock::new(move || 1.7e9 + t0.elapsed().as_secs_f64()),
                random: Random::fixed(7),
                codecs: Arc::default(),
            },
            transport: Arc::new(net.clone()),
            stacks: vec![&HIGH, &HIGH_BLIND, &HOLDS, &AGC],
            families: Vec::new(),
            components: sdrkit_graph::Registry::standard(),
        },
        usb,
    )
    .unwrap();
    assert!(e.settle(Duration::from_secs(5)));
    Arc::new(e)
}

/// A scripted HackRF One that answers every LNA and VGA step `rounds` times over, and streams four seconds of signal
/// at [`RATE`] in each second, for a minute.
fn hackrf_bus(rounds: usize) -> FakeUsb {
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let desc = [
        0x12, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x40, 0x50, 0x1d, 0x89, 0x60, 0x04, 0x01, 0x01,
        0x02, 0x04, 0x01,
    ];
    let mut text = format!(
        "sdrkit-usb 1\nmode lenient\n\
         device 1 1d50:6089 bus=\"1\" ports=2 manufacturer=\"Great Scott Gadgets\" product=\"HackRF One\" serial=\"0002\"\n\
         in 1 80 06 0100 0000 18 -> {}\n\
         in 1 c0 0e 0000 0000 1 -> 02\n\
         in 1 c0 0f 0000 0000 255 -> {}\n",
        hex(&desc),
        hex(b"2026.01.3")
    );
    // A call takes the next step with its fields: each set of the gain takes the steps of one round.
    for _ in 0..rounds {
        for db in (0..=40).step_by(8) {
            text.push_str(&format!("in 1 c0 13 0000 {db:04x} 1 -> 01\n"));
        }
        for db in (0..=62).step_by(2) {
            text.push_str(&format!("in 1 c0 14 0000 {db:04x} 1 -> 01\n"));
        }
    }
    let mut s = Script::parse(&text).unwrap();
    let data: Vec<u8> = (0..16_384u32).map(|i| (i * 37 % 251) as u8).collect();
    s.bulk(BulkItem {
        after: Duration::from_millis(1),
        repeat: 60_000,
        ..BulkItem::data(UsbId(1), 0x81, data)
    });
    FakeUsb::new(s)
}

/// The value of setting `key` of owner `r`.
fn value(e: &Engine, r: OwnerRef, key: &str) -> Option<Value> {
    e.owner(r, |o| {
        let v = o.values()?;
        v.schema().id(key).ok().and_then(|id| v.value(id).cloned())
    })
    .unwrap()
}

fn gain(e: &Engine, r: RadioId) -> f64 {
    match value(e, OwnerRef::Radio(r), "gain") {
        Some(Value::F64(g)) => g,
        v => panic!("the radio has the gain {v:?}"),
    }
}

fn amp(e: &Engine, r: RadioId) -> bool {
    value(e, OwnerRef::Radio(r), "amp") == Some(Value::Bool(true))
}

/// The note of session `s` about the gain.
fn note(e: &Engine, s: SessionId) -> Option<String> {
    e.owner(OwnerRef::Session(s), |o| {
        o.results().fields().get(&GAIN_NOTE).map(str::to_owned)
    })
    .unwrap()
}

/// The seconds of signal that session `s` was fed.
fn signal_s(e: &Engine, s: SessionId) -> f64 {
    number(e, OwnerRef::Session(s), "session.samples") / RATE
}

/// Waits until session `s` was fed `seconds` more of signal, and the control thread has seen it.
fn pass(e: &Engine, s: SessionId, seconds: f64) {
    let until = signal_s(e, s) + seconds;
    let passed = wait_for(30.0, || (signal_s(e, s) >= until).then_some(()));
    assert!(passed.is_some(), "the radio delivered no {seconds} s of signal");
    assert!(e.settle(Duration::from_secs(5)));
}

/// What a test holds: the engine, the HackRF opened with `gain`, and the lock of the tests.
struct Bench {
    e: Arc<Engine>,
    radio: RadioId,
    _alone: MutexGuard<'static, ()>,
}

impl Drop for Bench {
    fn drop(&mut self) {
        HOLD.store(false, Ordering::Release);
        *WORLD.lock().unwrap() = None;
    }
}

/// An engine with the scripted HackRF open at [`RATE`] with the gain `gain`, the amplifier off.
fn bench(gain: f64) -> Bench {
    bench_with(gain, 24)
}

/// As [`bench`], with a HackRF that takes the gain `rounds` times.
fn bench_with(gain: f64, rounds: usize) -> Bench {
    let alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
    AMP_NOISE_DB.store(0, Ordering::Relaxed);
    HOLD.store(false, Ordering::Release);
    let e = engine_with(&FakeTransport::new(), Arc::new(hackrf_bus(rounds)));
    let mut v = defaults(&e, e.find("driver.hackrf").unwrap());
    for (key, value) in [("gain", Value::F64(gain)), ("rate", Value::Hz(RATE))] {
        v.set(v.schema().id(key).unwrap(), &value).unwrap();
    }
    let radio = e.open_radio("hackrf", "", &v).unwrap();
    *WORLD.lock().unwrap() = Some((Arc::clone(&e), radio));
    Bench {
        e,
        radio,
        _alone: alone,
    }
}

impl Bench {
    fn start(&self, stack: &StackDescriptor) -> SessionId {
        self.e
            .start_stack(
                stack.id,
                None,
                &Values::defaults(&(stack.settings)()),
                Input::Radio(self.radio),
                Some(100e6),
            )
            .unwrap()
    }

    /// Waits up to `seconds` of signal of session `s` for the gain `db` of the radio.
    fn wait_gain(&self, s: SessionId, db: f64, seconds: f64) {
        let until = signal_s(&self.e, s) + seconds;
        let got = wait_for(30.0, || {
            (gain(&self.e, self.radio) == db || signal_s(&self.e, s) >= until).then_some(())
        });
        assert!(got.is_some(), "the radio delivered no {seconds} s of signal");
        assert_eq!(gain(&self.e, self.radio), db);
    }
}

#[test]
fn a_high_gain_is_raised_through_the_flat_stretch_to_the_noise_target_and_the_amplifier_goes_off_at_the_stop() {
    let b = bench(20.0);
    let (e, r) = (&b.e, b.radio);
    let s = b.start(&HIGH);
    b.wait_gain(s, 50.0, 2.0);
    assert!(amp(e, r));
    assert_eq!(
        note(e, s).as_deref(),
        Some("Weak signals: the RF amplifier of the radio is on while this stack runs.")
    );
    // -28 dBFS up to 65 dB: 5 dB a round. At 70 dB the noise is -23 dBFS, within the target.
    for db in [55.0, 60.0, 65.0, 70.0] {
        b.wait_gain(s, db, 4.0);
    }
    pass(e, s, 6.0);
    assert_eq!(gain(e, r), 70.0);
    assert!(amp(e, r));
    e.stop_session(s).unwrap();
    assert!(!amp(e, r), "the amplifier is off as the session stops");
    assert_eq!(gain(e, r), 70.0);
    assert_eq!(note(e, s), None, "the note goes with the rule");
}

#[test]
fn a_gain_that_the_host_sets_before_the_first_step_ends_the_rule() {
    let b = bench(20.0);
    let (e, r) = (&b.e, b.radio);
    // The stack waits in its first block: the rule has not begun when the host sets the gain.
    HOLD.store(true, Ordering::Release);
    let s = b.start(&HIGH);
    e.set(OwnerRef::Radio(r), "gain", 40.0).unwrap();
    HOLD.store(false, Ordering::Release);
    pass(e, s, 6.0);
    assert_eq!(gain(e, r), 40.0);
    assert!(!amp(e, r));
    assert_eq!(note(e, s), None);
}

#[test]
fn the_rule_set_off_switches_the_amplifier_off_and_set_on_begins_again() {
    let b = bench(20.0);
    let (e, r) = (&b.e, b.radio);
    let s = b.start(&HIGH_BLIND);
    b.wait_gain(s, 50.0, 2.0);
    assert!(amp(e, r));
    e.set(OwnerRef::Session(s), GAIN_BY_STACK.field.key, false)
        .unwrap();
    let off = wait_for(10.0, || (!amp(e, r)).then_some(()));
    assert!(off.is_some(), "the amplifier stayed on");
    assert!(e.settle(Duration::from_secs(5)));
    assert_eq!(note(e, s), None);
    // The gain that the host sets while the rule is off does not count against the rule that begins after it.
    e.set(OwnerRef::Radio(r), "gain", 30.0).unwrap();
    e.set(OwnerRef::Session(s), GAIN_BY_STACK.field.key, true)
        .unwrap();
    b.wait_gain(s, 50.0, 4.0);
    let on = wait_for(10.0, || amp(e, r).then_some(()));
    assert!(on.is_some(), "the amplifier stayed off");
}

#[test]
fn an_amplifier_that_overloads_the_radio_goes_off_and_the_gain_stays() {
    let b = bench(20.0);
    let (e, r) = (&b.e, b.radio);
    // With the amplifier the noise at 50 dB is -8 dBFS.
    AMP_NOISE_DB.store(20, Ordering::Relaxed);
    let s = b.start(&HIGH);
    b.wait_gain(s, 50.0, 2.0);
    assert!(amp(e, r));
    let off = wait_for(30.0, || (!amp(e, r)).then_some(()));
    assert!(off.is_some(), "the amplifier stayed on");
    assert!(e.settle(Duration::from_secs(5)));
    assert_eq!(
        note(e, s).as_deref(),
        Some("The RF amplifier overloaded the radio and is off again.")
    );
    // No raise follows, though the noise without the amplifier is below the target.
    pass(e, s, 6.0);
    assert_eq!(gain(e, r), 50.0);
    assert!(!amp(e, r));
}

#[test]
fn a_gain_that_the_host_sets_ends_the_rule_and_leaves_the_amplifier() {
    let b = bench(20.0);
    let (e, r) = (&b.e, b.radio);
    let s = b.start(&HIGH);
    b.wait_gain(s, 55.0, 6.0);
    e.set(OwnerRef::Radio(r), "gain", 40.0).unwrap();
    pass(e, s, 6.0);
    assert_eq!(gain(e, r), 40.0);
    assert!(amp(e, r), "the amplifier stays as the host found it");
    e.stop_session(s).unwrap();
    assert!(amp(e, r), "the stop restores nothing after the host took the gain");
    assert_eq!(gain(e, r), 40.0);
}

#[test]
fn a_session_with_the_rule_off_leaves_the_radio_alone() {
    let b = bench(20.0);
    let (e, r) = (&b.e, b.radio);
    // The stack waits in its first block: the session was fed no signal when the host sets the rule off.
    HOLD.store(true, Ordering::Release);
    let s = b.start(&HIGH);
    e.set(OwnerRef::Session(s), GAIN_BY_STACK.field.key, false)
        .unwrap();
    HOLD.store(false, Ordering::Release);
    pass(e, s, 6.0);
    assert_eq!(gain(e, r), 20.0);
    assert!(!amp(e, r));
    assert_eq!(note(e, s), None);
}

#[test]
fn a_high_gain_of_a_stack_without_a_noise_field_is_set_once() {
    let b = bench(20.0);
    let (e, r) = (&b.e, b.radio);
    let s = b.start(&HIGH_BLIND);
    b.wait_gain(s, 50.0, 2.0);
    pass(e, s, 6.0);
    assert_eq!(gain(e, r), 50.0);
    assert!(amp(e, r));
}

#[test]
fn a_held_gain_is_set_once_from_the_level() {
    let b = bench(20.0);
    let (e, r) = (&b.e, b.radio);
    let s = b.start(&HOLDS);
    // The level is -40 dBFS, 15 dB below the target. It stays there: a second step would give 50 dB.
    b.wait_gain(s, 35.0, 4.0);
    pass(e, s, 6.0);
    assert_eq!(gain(e, r), 35.0);
    assert!(!amp(e, r));
}

#[test]
fn a_stack_that_wants_the_gain_of_the_radio_gets_its_automatic_gain() {
    let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
    let e = engine_with(&FakeTransport::new(), Arc::new(dongle_bus()));
    let mut v = defaults(&e, e.find("driver.rtlusb").unwrap());
    v.set(v.schema().id("agc").unwrap(), &Value::Bool(false))
        .unwrap();
    let radio = e.open_radio("rtlusb", "", &v).unwrap();
    assert_eq!(
        value(&e, OwnerRef::Radio(radio), "agc"),
        Some(Value::Bool(false))
    );
    let s = e
        .start_stack(
            AGC.id,
            None,
            &Values::defaults(&(AGC.settings)()),
            Input::Radio(radio),
            Some(100e6),
        )
        .unwrap();
    let on = wait_for(20.0, || {
        (value(&e, OwnerRef::Radio(radio), "agc") == Some(Value::Bool(true))).then_some(())
    });
    assert!(on.is_some(), "the automatic gain of the radio stayed off");
    e.stop_session(s).unwrap();
}

/// The scripted HackRF answers the gain steps of the open and no others: it refuses the first gain of the rule and
/// keeps the gain that it has. The rule stops there, before the amplifier, with no note.
#[test]
fn a_radio_that_does_not_take_the_gain_ends_the_rule_without_a_note() {
    let b = bench_with(20.0, 1);
    let (e, r) = (&b.e, b.radio);
    let s = b.start(&HIGH);
    pass(e, s, 8.0);
    assert_eq!(gain(e, r), 20.0);
    assert!(!amp(e, r));
    assert_eq!(note(e, s), None);
    e.stop_session(s).unwrap();
    assert_eq!(gain(e, r), 20.0);
}
