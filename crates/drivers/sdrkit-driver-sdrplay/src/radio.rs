//! The open device as the runner drives it: the settings read from the values, the control side behind a lock, the
//! queued reads, and the read loop that unpacks the stream packets.

use crate::control::{restart, Control, Refusal, Settings, TunerSettings, Wire};
use crate::error::SdrplayError;
use crate::proto::{self, band_of, lna_table, IfMode, LnaStep, Mode, Path, Shape};
use crate::unpack::{self, Counter, Gap, HEADER, PACKET};
use crate::{
    Antenna, SdrplaySetting, Timing, AM_NOTCH, ANTENNA, CLIPPED, CLOCK_OUT, DAB_NOTCH, DC_MODE, DC_REFRESH,
    DC_SPEED_UP, DC_TRACK, FM_NOTCH, IF_REDUCTION, LNA_STATE, PPM,
};
use sdrkit_core::{Hz, Results, SettingId, SettingSet, Values};
use sdrkit_driver_core::net::Abort;
use sdrkit_driver_core::runner::{Radio, RadioStream, Sink, StreamCtx};
use sdrkit_driver_core::{
    form, own_id, Capabilities, DriverError, RadioSetting, RateLimits, BANDWIDTH, BIAS_TEE, CENTRE, GAIN, RATE,
};
use sdrkit_driver_usb::{BulkIn, Setup, UsbDevice, UsbDeviceInfo, UsbError};
use sdrkit_graph::stream::SampleType;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Locks `m`, also after a panic of another holder.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The top of the gain scale: `gain` is this minus the reduction of the LNA state minus the IF gain reduction. The
/// scale is relative; the absolute gain of the device is not known.
pub const GAIN_TOP_DB: f64 = 123.0;

/// The LNA state and IF gain reduction for a total `gain_db` with the states of `table`: the first state whose
/// reduction leaves an IF gain reduction of 59 dB or less, with the IF gain reduction kept between 20 and 59 dB.
pub fn split_gain(gain_db: f64, table: &[LnaStep]) -> (u8, u8) {
    let reduction = (GAIN_TOP_DB - gain_db).round().clamp(0.0, GAIN_TOP_DB) as i64;
    let max = i64::from(proto::MAX_GR);
    for (i, st) in table.iter().enumerate() {
        let gr = reduction - i64::from(st.db);
        if gr <= max {
            return (i as u8, gr.clamp(20, max) as u8);
        }
    }
    (table.len().saturating_sub(1) as u8, proto::MAX_GR)
}

/// The setting that a refusal names.
pub(crate) fn refusal_id(r: Refusal) -> SettingId {
    match r {
        Refusal::Frequency => RadioSetting::Centre.id(),
        Refusal::Rate | Refusal::IfMode | Refusal::Sync => RadioSetting::Rate.id(),
        Refusal::Bandwidth => RadioSetting::Bandwidth.id(),
        Refusal::LnaState => own_id(SdrplaySetting::LnaState),
        Refusal::Gain => own_id(SdrplaySetting::IfReduction),
        Refusal::HiZ | Refusal::Mode => own_id(SdrplaySetting::Antenna),
        Refusal::BiasTee => RadioSetting::BiasTee.id(),
        Refusal::ClockOut => own_id(SdrplaySetting::ClockOut),
        Refusal::AmNotch => own_id(SdrplaySetting::AmNotch),
        Refusal::Dc => own_id(SdrplaySetting::DcMode),
    }
}

/// The driver error of `e`: a refusal names its setting.
pub(crate) fn driver_error(e: SdrplayError) -> DriverError {
    match e {
        SdrplayError::Refused(r) => DriverError::Refused { id: refusal_id(r) },
        e => e.into(),
    }
}

/// The bandwidth for `asked` Hz at `rate` S/s: 0 takes the widest that fits the rate, else the narrowest that is at
/// least `asked`, or the widest of all.
pub(crate) fn bandwidth_for(asked: f64, rate: f64) -> u32 {
    let widths = proto::BANDWIDTHS_HZ;
    if asked <= 0.0 {
        return widths.iter().rev().copied().find(|&w| f64::from(w) <= rate).unwrap_or(widths[0]);
    }
    widths.iter().copied().find(|&w| f64::from(w) >= asked - 0.5).unwrap_or(widths[widths.len() - 1])
}

/// The settings of a session from the values of a radio: one tuner at zero IF.
///
/// # Errors
///
/// [`DriverError::Refused`] for a value the device does not take.
pub(crate) fn settings_of(v: &Values) -> Result<Settings, DriverError> {
    let refuse = |id| Err(DriverError::Refused { id });
    let centre = v.get(&CENTRE);
    if !(proto::MIN_FREQ_HZ as f64..=proto::MAX_FREQ_HZ as f64).contains(&centre) {
        return refuse(RadioSetting::Centre.id());
    }
    let freq_hz = centre.round() as u64;
    let rate_hz = match v.get(&RATE) {
        r if r > 0.0 => r,
        _ => proto::MIN_RATE_HZ,
    };
    let antenna = v.get(&ANTENNA);
    let t = usize::from(antenna == Antenna::TunerB);
    let hi_z = antenna == Antenna::TunerAHiZ;
    let band = band_of(freq_hz).ok_or(DriverError::Refused {
        id: RadioSetting::Centre.id(),
    })?;
    let table = lna_table(band.path, hi_z && band.path == Path::Am);
    let (mut lna_state, mut gr) = split_gain(v.get(&GAIN), table);
    match v.get(&LNA_STATE) {
        s if s < 0 => {}
        s if (s as usize) < table.len() => lna_state = s as u8,
        _ => return refuse(own_id(SdrplaySetting::LnaState)),
    }
    match v.get(&IF_REDUCTION) {
        g if g < 0 => {}
        g if g <= i64::from(proto::MAX_GR) => gr = g as u8,
        _ => return refuse(own_id(SdrplaySetting::IfReduction)),
    }
    let dc = proto::Dc {
        mode: u8::try_from(v.get(&DC_MODE)).unwrap_or(u8::MAX),
        speed_up: v.get(&DC_SPEED_UP),
        track: u8::try_from(v.get(&DC_TRACK)).unwrap_or(0),
        refresh: u16::try_from(v.get(&DC_REFRESH)).unwrap_or(0),
    };
    let tuner = TunerSettings {
        freq_hz,
        hi_z,
        bandwidth_hz: bandwidth_for(v.get(&BANDWIDTH), rate_hz),
        lna_state,
        gr,
        fm_notch: v.get(&FM_NOTCH),
        dab_notch: v.get(&DAB_NOTCH),
        am_notch: v.get(&AM_NOTCH),
    };
    let mut tuners = [TunerSettings::default(); 2];
    tuners[t] = tuner;
    let s = Settings {
        mode: if t == 1 { Mode::Tuner2 } else { Mode::Tuner1 },
        if_mode: IfMode::Zero,
        rate_hz,
        ppm: v.get(&PPM),
        tuners,
        dc,
        bias_tee: v.get(&BIAS_TEE),
        clock_out: v.get(&CLOCK_OUT),
        sync_period: 0,
    };
    s.validate().map_err(|r| DriverError::Refused { id: refusal_id(r) })?;
    Ok(s)
}

/// The control side: the device handle and the control state.
struct Ctl {
    usb: Option<Box<dyn UsbDevice>>,
    control: Control,
}

/// The queued reads of the stream endpoint. A new queue raises `generation`.
struct Reads {
    bulk: Option<Box<dyn BulkIn>>,
    shape: Shape,
    generation: u64,
}

/// One open device, shared by the radio and its read loop. Lock order: `ctl`, then `reads`.
pub(crate) struct Link {
    /// The device as it was listed.
    pub info: UsbDeviceInfo,
    timing: Timing,
    ctl: Mutex<Ctl>,
    reads: Mutex<Reads>,
    wake: Condvar,
    waiters: AtomicUsize,
    now: Mutex<Settings>,
    clipped: AtomicU64,
    restarted: Arc<Mutex<Option<Instant>>>,
    /// The device was restarted for a stall and no stream has given data since: a second stall restarts nothing.
    recovering: Arc<AtomicBool>,
    lost: AtomicBool,
    closed: AtomicBool,
}

impl Link {
    /// A link to the claimed device `usb`. `restarted` takes the time of a restart that the read loop makes, and
    /// `recovering` says that such a restart was made and no stream has given data since.
    pub fn new(
        usb: Box<dyn UsbDevice>,
        info: UsbDeviceInfo,
        timing: Timing,
        restarted: Arc<Mutex<Option<Instant>>>,
        recovering: Arc<AtomicBool>,
    ) -> Link {
        let s = Settings::default();
        let control = Control::new(s.clone()).unwrap_or_else(|e| panic!("default settings: {e}"));
        let shape = control.shape();
        Link {
            info,
            timing,
            ctl: Mutex::new(Ctl {
                usb: Some(usb),
                control,
            }),
            reads: Mutex::new(Reads {
                bulk: None,
                shape,
                generation: 0,
            }),
            wake: Condvar::new(),
            waiters: AtomicUsize::new(0),
            now: Mutex::new(s),
            clipped: AtomicU64::new(0),
            restarted,
            recovering,
            lost: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        }
    }

    fn gone(&self) -> bool {
        self.lost.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire)
    }

    fn note(&self, e: &SdrplayError) {
        if e.unplugged() {
            self.lost.store(true, Ordering::Release);
            self.wake.notify_all();
        }
    }

    /// Locks the reads for a caller other than the read loop, which gives way while such a caller waits.
    fn lock_reads(&self) -> MutexGuard<'_, Reads> {
        self.waiters.fetch_add(1, Ordering::AcqRel);
        let g = lock(&self.reads);
        self.waiters.fetch_sub(1, Ordering::AcqRel);
        g
    }

    /// Runs `f` with the wire and the control state. Errors mark an unplug.
    fn with<T>(&self, f: impl FnOnce(&mut dyn Wire, &mut Control) -> Result<T, SdrplayError>) -> Result<T, SdrplayError> {
        let mut ctl = lock(&self.ctl);
        let Ctl { usb, control } = &mut *ctl;
        let usb = usb.as_deref_mut().ok_or(SdrplayError::Usb(UsbError::NoDevice))?;
        let mut w = UsbWire {
            usb,
            timing: &self.timing,
            link: Some(self),
        };
        let r = f(&mut w, control);
        if let Err(e) = &r {
            self.note(e);
        }
        r
    }

    /// The restart of a device whose stream stalled at its start. The next open waits for the device to come back.
    fn restart_device(&self) {
        self.recovering.store(true, Ordering::Release);
        let _ = self.with(|w, _| restart(w));
        *lock(&self.restarted) = Some(Instant::now());
        self.lost.store(true, Ordering::Release);
    }

    /// Closes the link: the stream stops, the device powers down when it was set up, and the device is released.
    /// Nothing is sent afterwards.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.wake.notify_all();
        let mut ctl = lock(&self.ctl);
        if !self.lost.load(Ordering::Acquire) {
            let Ctl { usb, control } = &mut *ctl;
            if let Some(usb) = usb.as_deref_mut() {
                let mut w = UsbWire {
                    usb,
                    timing: &self.timing,
                    link: Some(self),
                };
                if control.is_streaming() {
                    let _ = control.stop(&mut w);
                }
                if control.is_set_up() {
                    let _ = control.power_down(&mut w);
                }
            }
        }
        lock(&self.reads).bulk = None;
        ctl.usb = None;
    }

    fn capabilities(&self) -> Capabilities {
        let widths: Vec<Hz> = proto::BANDWIDTHS_HZ.iter().map(|&w| f64::from(w)).collect();
        let tuner_b = lock(&self.now).mode == Mode::Tuner2;
        let serial = self.info.serial.clone().unwrap_or_default();
        let tail = &serial[serial.len().saturating_sub(8)..];
        Capabilities {
            name: if tail.is_empty() {
                "RSPduo".into()
            } else {
                format!("RSPduo {tail}")
            },
            rates: RateLimits {
                min_hz: proto::MIN_RATE_HZ,
                max_hz: proto::MAX_RATE_HZ,
                ranges: vec![(proto::MIN_RATE_HZ, proto::MAX_RATE_HZ)],
                steady_hz: None,
            },
            min_freq_hz: proto::MIN_FREQ_HZ as f64,
            max_freq_hz: proto::MAX_FREQ_HZ as f64,
            gain_db: Some((0.0, GAIN_TOP_DB - 20.0, 1.0)),
            bandwidth_hz: Some((widths[0], widths[widths.len() - 1])),
            has_agc: false,
            transmit: None,
            has_bias_tee: tuner_b,
            realtime: true,
            common_rates_hz: COMMON_RATES.to_vec(),
            common_bandwidths_hz: widths,
            gain_steps_db: Vec::new(),
        }
    }
}

/// The rates people normally use.
pub const COMMON_RATES: &[Hz] = &[2e6, 2.048e6, 2.4e6, 3e6, 4e6, 6e6, 8e6, 10e6];

/// The [`Wire`] of a USB device.
pub(crate) struct UsbWire<'a> {
    usb: &'a mut dyn UsbDevice,
    timing: &'a Timing,
    link: Option<&'a Link>,
}

impl<'a> UsbWire<'a> {
    /// A wire without a stream, for the firmware upload.
    pub fn bare(usb: &'a mut dyn UsbDevice, timing: &'a Timing) -> UsbWire<'a> {
        UsbWire {
            usb,
            timing,
            link: None,
        }
    }
}

impl Wire for UsbWire<'_> {
    fn out(&mut self, request: u8, value: u16, index: u16) -> Result<(), SdrplayError> {
        self.out_data(request, value, index, &[])
    }

    fn out_data(&mut self, request: u8, value: u16, index: u16, data: &[u8]) -> Result<(), SdrplayError> {
        Ok(self.usb.control_out(Setup::vendor(request, value, index), data, self.timing.control)?)
    }

    /// Request 0x42 with wIndex 0x0010 and 4 bytes.
    fn read_tuner(&mut self) -> Result<[u8; 4], SdrplayError> {
        let mut b = [0u8; 4];
        let setup = Setup::vendor(proto::REQ_READ_TUNER, 0, 0x0010).input();
        let n = self.usb.control_in(setup, &mut b, self.timing.control)?;
        if n < 4 {
            return Err(SdrplayError::ShortReply {
                request: proto::REQ_READ_TUNER,
                got: n,
            });
        }
        Ok(b)
    }

    fn alt(&mut self, alt: u8) -> Result<(), SdrplayError> {
        Ok(self
            .usb
            .set_alternate(proto::INTERFACE, alt, self.timing.control)?)
    }

    fn cancel_reads(&mut self) -> Result<(), SdrplayError> {
        std::thread::sleep(self.timing.stop_wait);
        if let Some(link) = self.link {
            let mut r = link.lock_reads();
            r.bulk = None;
            r.generation += 1;
            link.wake.notify_all();
        }
        Ok(())
    }

    fn queue_reads(&mut self, shape: Shape) -> Result<(), SdrplayError> {
        let link = self.link.ok_or(SdrplayError::Usb(UsbError::Other("no stream on this wire".into())))?;
        let mut r = link.lock_reads();
        r.bulk = None;
        self.usb.clear_halt(proto::EP_STREAM)?;
        r.bulk = Some(self.usb.bulk_in(proto::EP_STREAM, link.timing.read_size, link.timing.reads_queued)?);
        r.shape = shape;
        r.generation += 1;
        link.wake.notify_all();
        Ok(())
    }
}

/// The receive side of an open device, as the runner drives it.
pub(crate) struct SdrplayRadio {
    link: Arc<Link>,
}

impl SdrplayRadio {
    pub fn new(link: Arc<Link>) -> SdrplayRadio {
        SdrplayRadio { link }
    }
}

impl Radio for SdrplayRadio {
    type Stream = SdrplayStream;

    /// Before the set-up: stores the settings. After it: sends what changed (a rate change that needs it stops the
    /// stream around its writes).
    fn configure(&mut self, values: &Values, _live: bool) -> Result<String, DriverError> {
        let s = settings_of(values)?;
        self.link.with(|w, c| c.apply(w, &s)).map_err(driver_error)?;
        let t = &s.tuners[usize::from(s.mode == Mode::Tuner2)];
        let note = if t.hi_z && t.freq_hz >= 60_000_000 {
            "the Hi-Z port works below 60 MHz; above, tuner A uses its 50 ohm input"
        } else {
            ""
        };
        *lock(&self.link.now) = s;
        Ok(note.into())
    }

    /// The set-up (on the bulk alternate setting) if it was not sent yet, then the start.
    fn stream(&mut self, abort: &Arc<Abort>) -> Result<SdrplayStream, DriverError> {
        self.link
            .with(|w, c| {
                if !c.is_set_up() {
                    c.setup(w, proto::ALT_BULK)?;
                }
                c.start(w)
            })
            .map_err(driver_error)?;
        Ok(SdrplayStream::new(self.link.clone(), abort.clone()))
    }

    fn stream_ended(&mut self) {
        if self.link.gone() {
            return;
        }
        let _ = self.link.with(|w, c| if c.is_streaming() { c.stop(w) } else { Ok(()) });
        lock(&self.link.reads).bulk = None;
    }

    fn close(&mut self) {
        self.link.close();
    }

    fn rate_hz(&self) -> Hz {
        lock(&self.link.now).rate_hz
    }

    fn centre_hz(&self) -> Hz {
        let s = lock(&self.link.now);
        s.tuners[usize::from(s.mode == Mode::Tuner2)].freq_hz as Hz
    }

    fn capabilities(&self) -> Capabilities {
        self.link.capabilities()
    }

    fn sample_type(&self) -> SampleType {
        SampleType::Cs16
    }

    /// A rate change is sent while the stream runs; the driver stops and starts the device itself when the change
    /// needs it.
    fn live_rate_change(&self) -> bool {
        true
    }

    fn check(&self, values: &Values) -> Result<(), DriverError> {
        settings_of(values).map(|_| ())
    }

    fn status(&self) -> String {
        let s = lock(&self.link.now);
        let tuner = if s.mode == Mode::Tuner2 { "tuner B" } else { "tuner A" };
        let t = &s.tuners[usize::from(s.mode == Mode::Tuner2)];
        format!(
            "RSPduo, {tuner}, {} MS/s at {} MHz",
            sdrkit_driver_core::fmt_m(s.rate_hz),
            sdrkit_driver_core::fmt_m(t.freq_hz as f64)
        )
    }

    fn readings(&mut self, results: &mut Results) {
        let s = lock(&self.link.now).clone();
        let t = &s.tuners[usize::from(s.mode == Mode::Tuner2)];
        let mut r = results.fields_mut();
        r.set(&form::LNA_STATE_NOW, i64::from(t.lna_state));
        r.set(&form::IF_REDUCTION_NOW, i64::from(t.gr));
        r.set(&CLIPPED, i64::try_from(self.link.clipped.load(Ordering::Relaxed)).unwrap_or(i64::MAX));
    }
}

/// The read loop: whole 1024-byte packets, checked by their counters and unpacked to 16-bit I/Q.
pub(crate) struct SdrplayStream {
    link: Arc<Link>,
    abort: Arc<Abort>,
    counter: Counter,
    generation: u64,
    started: bool,
    paused: Option<Instant>,
    last: Instant,
    values: Vec<i16>,
    out: Vec<u8>,
    warned: bool,
}

impl SdrplayStream {
    fn new(link: Arc<Link>, abort: Arc<Abort>) -> SdrplayStream {
        let (shape, generation) = {
            let r = lock(&link.reads);
            (r.shape, r.generation)
        };
        SdrplayStream {
            link,
            abort,
            counter: Counter::new(shape.step()),
            generation,
            started: false,
            paused: None,
            last: Instant::now(),
            values: vec![0; unpack::PAYLOAD],
            out: Vec::new(),
            warned: false,
        }
    }

    /// Unpacks the whole packets of `data` into `self.out`, counting the gaps of their counters into `lost`.
    fn unpack(&mut self, shape: Shape, data: &[u8], lost: &mut u64) -> bool {
        self.out.clear();
        let mut jumped = false;
        for p in data.as_chunks::<PACKET>().0 {
            match self.counter.next(unpack::header(p).counter) {
                Gap::None => {}
                Gap::Missing(n) => *lost += n,
                Gap::Extra => jumped = true,
            }
            let n = unpack::values(shape.packing, &p[HEADER..], &mut self.values);
            let v = &self.values[..n];
            self.link.clipped.fetch_add(unpack::clipped(shape.packing, v) as u64, Ordering::Relaxed);
            unpack::to_cs16(shape.packing, v, &mut self.out);
        }
        jumped
    }
}

impl RadioStream for SdrplayStream {
    fn run(&mut self, sink: &mut Sink, ctx: &StreamCtx) -> Result<(), DriverError> {
        let link = self.link.clone();
        let slice = link.timing.read_slice;
        loop {
            if ctx.stopping() || self.abort.fired() || sink.closed() {
                return Ok(());
            }
            if link.gone() {
                return Err(SdrplayError::Usb(UsbError::Unplugged).into());
            }
            while link.waiters.load(Ordering::Acquire) > 0 && !ctx.stopping() {
                std::thread::sleep(Duration::from_micros(200));
            }
            let mut r = lock(&link.reads);
            if r.generation != self.generation {
                self.generation = r.generation;
                self.counter = Counter::new(r.shape.step());
            }
            let shape = r.shape;
            let Some(bulk) = r.bulk.as_mut() else {
                // Stopped for a rate change or between the two starts: no watchdog, the time is marked as a gap.
                self.paused.get_or_insert_with(Instant::now);
                self.last = Instant::now();
                let _ = link.wake.wait_timeout(r, slice).unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            };
            match bulk.next(slice) {
                Ok(data) => {
                    let mut lost = 0;
                    let jumped = self.unpack(shape, data, &mut lost);
                    drop(r);
                    if !self.started {
                        link.recovering.store(false, Ordering::Release);
                    }
                    self.started = true;
                    self.last = Instant::now();
                    if let Some(at) = self.paused.take() {
                        let rate = lock(&link.now).rate_hz;
                        sink.deliberate_gap(((at.elapsed().as_secs_f64() * rate).round() as u64).max(1));
                    }
                    if jumped && !self.warned {
                        self.warned = true;
                        ctx.notices.warn("RSPduo: a packet counter went back; the stream may hold repeated data");
                    }
                    sink.lost(lost);
                    sink.write(&self.out);
                }
                Err(UsbError::Timeout) => {
                    if self.last.elapsed() >= link.timing.watchdog {
                        return Err(SdrplayError::StoppedStreaming.into());
                    }
                }
                // One restart for a stall at the start. A device that stalls again after it is left as it is, so
                // that a fault that the restart does not cure does not restart the device at every start.
                Err(UsbError::Stall) if !self.started && !link.recovering.load(Ordering::Acquire) => {
                    drop(r);
                    ctx.notices.warn("RSPduo: the stream stalled at its start; restarting the device");
                    link.restart_device();
                    return Err(SdrplayError::Restarted.into());
                }
                Err(e) => {
                    let e = SdrplayError::Usb(e);
                    link.note(&e);
                    return Err(e.into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_splits_into_state_and_reduction() {
        assert_eq!(split_gain(103.0, &proto::LNA_VHF), (0, 20));
        assert_eq!(split_gain(30.0, &proto::LNA_VHF), (7, 55));
        assert_eq!(split_gain(0.0, &proto::LNA_VHF), (9, 59));
        assert_eq!(split_gain(0.0, &proto::LNA_UHF), (9, 59));
        assert_eq!(split_gain(64.0, &proto::LNA_AM), (0, 59));
    }

    #[test]
    fn bandwidth_follows_the_rate_or_the_ask() {
        assert_eq!(bandwidth_for(0.0, 2e6), 1_536_000);
        assert_eq!(bandwidth_for(0.0, 10e6), 8_000_000);
        assert_eq!(bandwidth_for(250e3, 2e6), 300_000);
        assert_eq!(bandwidth_for(20e6, 2e6), 8_000_000);
    }
}
