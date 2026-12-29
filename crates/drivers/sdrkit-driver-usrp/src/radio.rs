//! The open board as the runner drives it: the settings read from the values, the control channel behind a lock,
//! the receive endpoint, and the read loop that checks the packets and converts their samples.

use crate::board::{self, Board, RxSettings};
use crate::chip::ClockChain;
use crate::ctrl::Wire;
use crate::error::UsrpError;
use crate::image::Ep0;
use crate::proto::{self, RxAntenna, RxPacket};
use crate::{Antenna, Timing, UsrpSetting, ANTENNA, MASTER_CLOCK};
use sdrkit_core::{Hz, SettingSet, Values};
use sdrkit_driver_core::net::Abort;
use sdrkit_driver_core::runner::{Radio, RadioStream, RunnerHooks, Sink, StreamCtx};
use sdrkit_driver_core::{own_id, Capabilities, DriverError, RadioSetting, RateLimits, BANDWIDTH, CENTRE, GAIN, RATE};
use sdrkit_driver_usb::{BulkIn, Setup, UsbDevice, UsbDeviceInfo, UsbError};
use sdrkit_graph::stream::SampleType;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Locks `m`, also after a panic of another holder.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The lowest receive frequency of the board.
pub const MIN_FREQ_HZ: f64 = 50e6;
/// The highest receive frequency of the board.
pub const MAX_FREQ_HZ: f64 = 6e9;
/// The highest gain: the last index of the gain table.
pub const MAX_GAIN_DB: f64 = 76.0;
/// The rate when the setting is 0.
pub const DEFAULT_RATE_HZ: f64 = 1e6;
/// The rates people normally use.
pub const COMMON_RATES: &[Hz] = &[250e3, 1e6, 2e6, 2.4e6, 5e6, 8e6, 10e6, 16e6, 20e6, 30.72e6, 61.44e6];
/// The RF bandwidths people normally use.
pub const COMMON_BANDWIDTHS: &[Hz] = &[200e3, 1e6, 2e6, 5e6, 10e6, 20e6, 40e6, 56e6];

/// The board settings of `v`.
///
/// # Errors
///
/// [`DriverError::Refused`] naming the setting the board does not take.
pub(crate) fn settings_of(v: &Values) -> Result<RxSettings, DriverError> {
    let refuse = |id| Err(DriverError::Refused { id });
    let freq = v.get(&CENTRE);
    if !(MIN_FREQ_HZ..=MAX_FREQ_HZ).contains(&freq) {
        return refuse(RadioSetting::Centre.id());
    }
    let rate = match v.get(&RATE) {
        r if r > 0.0 => r,
        _ => DEFAULT_RATE_HZ,
    };
    if !(proto::MIN_RATE_HZ..=proto::MAX_RATE_HZ).contains(&rate) {
        return refuse(RadioSetting::Rate.id());
    }
    let master_clock = match v.get(&MASTER_CLOCK) {
        m if m > 0.0 => {
            let ok = (proto::MIN_MASTER_CLOCK..=proto::MAX_MASTER_CLOCK).contains(&m)
                && ClockChain::of(m.round() as u64, 1).is_some();
            if !ok {
                return refuse(own_id(UsrpSetting::MasterClock));
            }
            m.round()
        }
        _ => match proto::auto_master_clock(rate) {
            Some(m) => m.round(),
            None => return refuse(RadioSetting::Rate.id()),
        },
    };
    let ratio = master_clock / rate;
    if !(0.99..=f64::from(proto::MAX_DECIMATION) * 1.01).contains(&ratio) {
        return refuse(RadioSetting::Rate.id());
    }
    let decimation = proto::decimation_for(master_clock, rate);
    let gain = v.get(&GAIN);
    if !(0.0..=MAX_GAIN_DB).contains(&gain) {
        return refuse(RadioSetting::Gain.id());
    }
    let bandwidth = match v.get(&BANDWIDTH) {
        b if b > 0.0 => {
            if !(board::MIN_BANDWIDTH..=board::MAX_BANDWIDTH).contains(&b) {
                return refuse(RadioSetting::Bandwidth.id());
            }
            b.round()
        }
        _ => master_clock.clamp(board::MIN_BANDWIDTH, board::MAX_BANDWIDTH),
    };
    Ok(RxSettings {
        master_clock,
        decimation,
        freq: freq.round(),
        gain: gain.round() as u8,
        bandwidth,
        antenna: match v.get(&ANTENNA) {
            Antenna::Rx2 => RxAntenna::Rx2,
            Antenna::TxRx => RxAntenna::TxRx,
        },
    })
}

/// The driver error of `e`: a refused value names the rate.
fn driver_error(e: UsrpError) -> DriverError {
    match e {
        UsrpError::Refused(_) => DriverError::Refused {
            id: RadioSetting::Rate.id(),
        },
        e => e.into(),
    }
}

/// Endpoint 0 of a USB device.
pub(crate) struct UsbEp0<'a> {
    pub usb: &'a mut dyn UsbDevice,
}

impl Ep0 for UsbEp0<'_> {
    fn out(&mut self, request: u8, value: u16, index: u16, data: &[u8], timeout: Duration) -> Result<(), UsrpError> {
        Ok(self
            .usb
            .control_out(Setup::vendor(request, value, index), data, timeout)?)
    }
    fn input(
        &mut self,
        request: u8,
        value: u16,
        index: u16,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, UsrpError> {
        Ok(self
            .usb
            .control_in(Setup::vendor(request, value, index).input(), buf, timeout)?)
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The control endpoints of a USB device.
pub(crate) struct UsbWire<'a> {
    pub usb: &'a mut dyn UsbDevice,
    pub responses: &'a mut dyn BulkIn,
    pub timing: &'a Timing,
}

impl Wire for UsbWire<'_> {
    fn send(&mut self, packet: &[u8]) -> Result<(), UsrpError> {
        let n = self.usb.bulk_out(proto::EP_CTRL_OUT, packet, self.timing.control)?;
        if n != packet.len() {
            return Err(UsrpError::Usb(UsbError::Other(format!(
                "a control packet went out with {n} bytes"
            ))));
        }
        Ok(())
    }
    fn receive(&mut self, buf: &mut [u8; 64]) -> Result<usize, UsrpError> {
        match self.responses.next(self.timing.ack) {
            Ok(d) => {
                let n = d.len().min(64);
                buf[..n].copy_from_slice(&d[..n]);
                Ok(n)
            }
            Err(UsbError::Timeout) => Err(UsrpError::NoResponse),
            Err(e) => Err(e.into()),
        }
    }
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// Reads and drops what `bulk` holds, for at most `wait`.
pub(crate) fn drain(bulk: &mut dyn BulkIn, wait: Duration) {
    if wait.is_zero() {
        return;
    }
    let end = Instant::now() + wait;
    while Instant::now() < end && bulk.next(Duration::from_millis(5)).is_ok() {}
}

/// The control side: the device, its response endpoint and the board.
pub(crate) struct Ctl {
    pub usb: Option<Box<dyn UsbDevice>>,
    pub responses: Option<Box<dyn BulkIn>>,
    pub board: Board,
}

/// One open board, shared by the radio and its read loop. Lock order: `ctl`, then `reads`.
pub(crate) struct Link {
    /// The device as it was listed.
    pub info: UsbDeviceInfo,
    /// True on a SuperSpeed link.
    pub usb3: bool,
    timing: Timing,
    ctl: Mutex<Ctl>,
    reads: Mutex<Option<Box<dyn BulkIn>>>,
    lost: AtomicBool,
    closed: AtomicBool,
}

impl Link {
    /// A link to the board of `ctl` with the receive endpoint `reads`.
    pub fn new(info: UsbDeviceInfo, usb3: bool, timing: Timing, ctl: Ctl, reads: Box<dyn BulkIn>) -> Link {
        Link {
            info,
            usb3,
            timing,
            ctl: Mutex::new(ctl),
            reads: Mutex::new(Some(reads)),
            lost: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        }
    }

    fn gone(&self) -> bool {
        self.lost.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire)
    }

    fn note(&self, e: &UsrpError) {
        if e.unplugged() {
            self.lost.store(true, Ordering::Release);
        }
    }

    /// Runs `f` with the control wire and the board. Errors mark an unplug.
    pub fn with<T>(&self, f: impl FnOnce(&mut dyn Wire, &mut Board) -> Result<T, UsrpError>) -> Result<T, UsrpError> {
        let mut ctl = lock(&self.ctl);
        let Ctl { usb, responses, board } = &mut *ctl;
        let (Some(usb), Some(responses)) = (usb.as_deref_mut(), responses.as_deref_mut()) else {
            return Err(UsrpError::Usb(UsbError::NoDevice));
        };
        let mut w = UsbWire {
            usb,
            responses,
            timing: &self.timing,
        };
        let r = f(&mut w, board);
        if let Err(e) = &r {
            self.note(e);
        }
        r
    }

    /// Closes the link: the shutdown of the board unless it left the bus, then the device is released. Nothing is
    /// sent afterwards.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if !self.lost.load(Ordering::Acquire) {
            let mut ctl = lock(&self.ctl);
            let Ctl { usb, responses, board } = &mut *ctl;
            if let (Some(usb), Some(responses)) = (usb.as_deref_mut(), responses.as_deref_mut()) {
                let mut w = UsbWire {
                    usb,
                    responses,
                    timing: &self.timing,
                };
                let _ = board.shutdown(&mut w);
            }
        }
        let mut ctl = lock(&self.ctl);
        *lock(&self.reads) = None;
        ctl.responses = None;
        ctl.usb = None;
    }

    fn capabilities(&self) -> Capabilities {
        let model = lock(&self.ctl).board.model;
        let serial = self.info.serial.clone().unwrap_or_default();
        let tail = &serial[serial.len().saturating_sub(8)..];
        Capabilities {
            name: if tail.is_empty() {
                model.name().into()
            } else {
                format!("{} {tail}", model.name())
            },
            rates: RateLimits {
                min_hz: proto::MIN_RATE_HZ,
                max_hz: proto::MAX_RATE_HZ,
                ranges: vec![(proto::MIN_RATE_HZ, proto::MAX_RATE_HZ)],
                steady_hz: None,
            },
            min_freq_hz: MIN_FREQ_HZ,
            max_freq_hz: MAX_FREQ_HZ,
            gain_db: Some((0.0, MAX_GAIN_DB, 1.0)),
            bandwidth_hz: Some((board::MIN_BANDWIDTH, board::MAX_BANDWIDTH)),
            has_agc: false,
            transmit: None,
            has_bias_tee: false,
            realtime: true,
            common_rates_hz: COMMON_RATES.to_vec(),
            common_bandwidths_hz: COMMON_BANDWIDTHS.to_vec(),
            gain_steps_db: Vec::new(),
        }
    }
}

/// The runner hooks: a new master clock at the same rate needs the board opened again.
#[derive(Debug, Default)]
pub(crate) struct Hooks {
    /// The rate asked and the master clock in force after the last configure.
    pub now: Mutex<Option<(f64, f64)>>,
}

impl RunnerHooks for Hooks {
    fn restart_needed(&self, values: &Values) -> bool {
        let Some((rate, clock)) = *lock(&self.now) else {
            return false;
        };
        values.get(&RATE) == rate && settings_of(values).is_ok_and(|s| s.master_clock != clock)
    }
}

/// The receive side of an open board, as the runner drives it.
pub(crate) struct UsrpRadio {
    link: Arc<Link>,
    hooks: Arc<Hooks>,
}

impl UsrpRadio {
    pub fn new(link: Arc<Link>, hooks: Arc<Hooks>) -> UsrpRadio {
        UsrpRadio { link, hooks }
    }
}

impl Radio for UsrpRadio {
    type Stream = UsrpStream;

    /// Sends what changed. A new master clock comes only without a stream, as [`Radio::live_rate_change`] is false.
    fn configure(&mut self, values: &Values, _live: bool) -> Result<String, DriverError> {
        let s = settings_of(values)?;
        self.link.with(|w, b| b.apply(w, &s)).map_err(driver_error)?;
        *lock(&self.hooks.now) = Some((values.get(&RATE), s.master_clock));
        let bytes = s.rate() * 4.0;
        if !self.link.usb3 && bytes > proto::USB2_BYTES_PER_S {
            return Ok(format!(
                "a USB 2 link carries at most {:.1} MS/s; samples will be lost at this rate",
                proto::USB2_BYTES_PER_S / 4e6
            ));
        }
        Ok(String::new())
    }

    /// Drops the packets of an earlier stream that wait on endpoint 0x86, then starts the stream.
    fn stream(&mut self, abort: &Arc<Abort>) -> Result<UsrpStream, DriverError> {
        if let Some(bulk) = lock(&self.link.reads).as_mut() {
            drain(bulk.as_mut(), self.link.timing.drain);
        }
        self.link.with(|w, b| b.start(w)).map_err(DriverError::from)?;
        let (decimation, rate) = self.link.with(|_, b| Ok((b.now.decimation, b.now.rate())))?;
        Ok(UsrpStream::new(self.link.clone(), abort.clone(), decimation, rate))
    }

    fn stream_ended(&mut self) {
        if self.link.gone() {
            return;
        }
        let _ = self.link.with(|w, b| if b.is_streaming() { b.stop(w) } else { Ok(()) });
    }

    fn close(&mut self) {
        self.link.close();
    }

    fn rate_hz(&self) -> Hz {
        lock(&self.link.ctl).board.now.rate()
    }

    fn centre_hz(&self) -> Hz {
        lock(&self.link.ctl).board.now.freq
    }

    fn capabilities(&self) -> Capabilities {
        self.link.capabilities()
    }

    fn sample_type(&self) -> SampleType {
        SampleType::Cs16
    }

    /// A new master clock re-clocks the chip, which stops its samples; the runner stops the stream around it.
    fn live_rate_change(&self) -> bool {
        false
    }

    fn check(&self, values: &Values) -> Result<(), DriverError> {
        settings_of(values).map(|_| ())
    }

    fn status(&self) -> String {
        let ctl = lock(&self.link.ctl);
        let s = &ctl.board.now;
        format!(
            "{}, {} MS/s at {} MHz (master clock {} MHz)",
            ctl.board.model.name(),
            sdrkit_driver_core::fmt_m(s.rate()),
            sdrkit_driver_core::fmt_m(s.freq),
            sdrkit_driver_core::fmt_m(s.master_clock)
        )
    }
}

/// What one transfer gave: the I/Q bytes, the losses before them (byte offset, samples), and an overflow.
#[derive(Default)]
struct Batch {
    out: Vec<u8>,
    lost: Vec<(usize, u64)>,
    overflow: bool,
    errors: Vec<u8>,
}

/// The sequence and time tracking of the receive packets.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Tracker {
    /// The sequence number the next data packet should have; `None` until the first one.
    next_seq: Option<u16>,
    /// The time the next data packet should have.
    next_time: Option<u64>,
    /// The decimation: master clock ticks per sample.
    decimation: u64,
}

impl Tracker {
    pub fn new(decimation: u32) -> Tracker {
        Tracker {
            decimation: u64::from(decimation.max(1)),
            ..Tracker::default()
        }
    }

    /// The samples lost before a data packet of `n` samples with `seq` and `time`.
    pub fn data(&mut self, seq: u16, time: Option<u64>, n: u64) -> u64 {
        let mut lost = 0;
        match self.next_seq.map(|want| seq.wrapping_sub(want) & 0xFFF) {
            // A sequence that went back (packets of an earlier stream) restarts the count.
            Some(gap) if gap < 0x800 => lost = u64::from(gap) * n,
            Some(_) => {}
            // After the start or an overflow the time says what was lost.
            None => {
                if let (Some(want), Some(t)) = (self.next_time, time) {
                    lost = t.saturating_sub(want) / self.decimation;
                }
            }
        }
        self.next_seq = Some((seq + 1) & 0xFFF);
        if let Some(t) = time {
            self.next_time = Some(t + n * self.decimation);
        }
        lost
    }

    /// An overflow: the board ends its stream, and the next one starts a new sequence.
    pub fn overflow(&mut self) {
        self.next_seq = None;
    }
}

/// The read loop: the packets of endpoint 0x86, checked by sequence and time and converted to 16-bit I/Q.
pub(crate) struct UsrpStream {
    link: Arc<Link>,
    abort: Arc<Abort>,
    tracker: Tracker,
    last: Instant,
    batch: Batch,
    warned_other: bool,
    rate: f64,
}

impl UsrpStream {
    fn new(link: Arc<Link>, abort: Arc<Abort>, decimation: u32, rate: f64) -> UsrpStream {
        UsrpStream {
            link,
            abort,
            tracker: Tracker::new(decimation),
            last: Instant::now(),
            batch: Batch::default(),
            warned_other: false,
            rate,
        }
    }

    /// Parses the packets of one transfer into the batch.
    fn parse(tracker: &mut Tracker, batch: &mut Batch, data: &[u8]) {
        batch.out.clear();
        batch.lost.clear();
        batch.errors.clear();
        batch.overflow = false;
        let mut at = 0;
        while let Some((p, n)) = proto::rx_packet(&data[at..]) {
            at += n;
            match p {
                RxPacket::Data {
                    seq,
                    sid,
                    time,
                    samples,
                    ..
                } if sid == proto::RX_SID_RADIO0 => {
                    let lost = tracker.data(seq, time, (samples.len() / 4) as u64);
                    if lost > 0 {
                        batch.lost.push((batch.out.len(), lost));
                    }
                    proto::sc16_to_iq(samples, &mut batch.out);
                }
                RxPacket::Data { .. } => {}
                RxPacket::Error { code, .. } if code & proto::RX_ERR_OVERFLOW != 0 => {
                    tracker.overflow();
                    batch.overflow = true;
                }
                RxPacket::Error { code, .. } => batch.errors.push(code),
            }
            if at + 8 > data.len() {
                break;
            }
        }
    }

    fn emit(&self, sink: &mut Sink) {
        let mut from = 0;
        for &(at, lost) in &self.batch.lost {
            sink.write(&self.batch.out[from..at]);
            sink.lost(lost);
            from = at;
        }
        sink.write(&self.batch.out[from..]);
    }
}

impl RadioStream for UsrpStream {
    fn run(&mut self, sink: &mut Sink, ctx: &StreamCtx) -> Result<(), DriverError> {
        let link = self.link.clone();
        let slice = link.timing.read_slice;
        loop {
            if ctx.stopping() || self.abort.fired() || sink.closed() {
                return Ok(());
            }
            if link.gone() {
                return Err(UsrpError::Usb(UsbError::Unplugged).into());
            }
            let mut r = lock(&link.reads);
            let Some(bulk) = r.as_mut() else {
                return Err(UsrpError::Usb(UsbError::NoDevice).into());
            };
            match bulk.next(slice) {
                Ok(data) => {
                    Self::parse(&mut self.tracker, &mut self.batch, data);
                    drop(r);
                    self.last = Instant::now();
                    self.emit(sink);
                    if !self.batch.errors.is_empty() && !self.warned_other {
                        self.warned_other = true;
                        ctx.notices.warn(format!(
                            "USRP: the board reported receive error {:#x}",
                            self.batch.errors[0]
                        ));
                    }
                    if self.batch.overflow {
                        ctx.notices.log(format!(
                            "USRP: the board overflowed at {} MS/s; the stream starts again",
                            sdrkit_driver_core::fmt_m(self.rate)
                        ));
                        link.with(|w, b| b.restart(w)).map_err(DriverError::from)?;
                    }
                }
                Err(UsbError::Timeout) => {
                    drop(r);
                    if self.last.elapsed() >= link.timing.watchdog {
                        return Err(UsrpError::StoppedStreaming.into());
                    }
                }
                Err(e) => {
                    drop(r);
                    let e = UsrpError::Usb(e);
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
    fn the_tracker_counts_sequence_gaps_and_overflow_time() {
        let mut t = Tracker::new(4);
        assert_eq!(t.data(4094, Some(1000), 10), 0);
        assert_eq!(t.data(4095, Some(1040), 10), 0);
        // Sequence 0 and 1 are missing.
        assert_eq!(t.data(2, Some(1160), 10), 20);
        t.overflow();
        // The next packet is 100 samples late at 4 ticks per sample.
        assert_eq!(t.data(0, Some(1200 + 400), 10), 100);
        assert_eq!(t.data(1, Some(1640), 10), 0);
        // A packet of an earlier stream counts nothing.
        assert_eq!(t.data(4000, Some(0), 10), 0);
    }

    #[test]
    fn a_transfer_with_data_and_an_overflow_parses() {
        let mut data = Vec::new();
        let hdr = proto::Header {
            kind: proto::TYPE_DATA,
            has_time: true,
            flag: false,
            seq: 5,
            len: 16 + 12,
        };
        for w in [hdr.word(), 0xA0, 0, 100] {
            data.extend_from_slice(&u32::to_le_bytes(w));
        }
        for (i, q) in [(1i16, 2i16), (3, 4), (5, 6)] {
            data.extend_from_slice(&q.to_le_bytes());
            data.extend_from_slice(&i.to_le_bytes());
        }
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&[
            0x18, 0x00, 0x08, 0xA0, 0xA0, 0, 0, 0, 0, 0, 0, 0, 0, 0x24, 0xF4, 0, 8, 0, 0, 0, 0, 0, 0, 0,
        ]);
        let mut t = Tracker::new(1);
        let mut b = Batch::default();
        UsrpStream::parse(&mut t, &mut b, &data);
        let iq: Vec<i16> = b.out.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(iq, [1, 2, 3, 4, 5, 6]);
        assert!(b.overflow);
        assert!(b.lost.is_empty());
    }
}
