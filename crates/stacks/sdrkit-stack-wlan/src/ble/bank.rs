//! The receivers of every BLE channel inside the capture (the `wlan.ble_adv` decoder): each channel is moved to 0 Hz and brought
//! to 4 Msps by the shared channelizer, then an LE receiver decodes it. The primary advertising channels run all the time and
//! take LE 1M and LE Coded. A secondary channel runs only when a packet points to it: an AuxPtr opens it for the window of the
//! auxiliary packet, and a periodic train that a SyncInfo described opens the channel of each of its events, which channel
//! selection algorithm #2 gives from the train's access address and event counter. A secondary channel takes all three PHYs.
//! The channels of a block are run primary first, so a pointer opens its channel for the same block.
//!
//! The wide form ([`AdvDecoder::wide`], the `ble` stack) receives every data channel as well and looks there for packets
//! of links it does not hold ([`super::blind`]). A data channel is empty most of the time, so its channelizer and receiver
//! run only where a burst gate ([`BandGate`]) finds power in the channel alone, and in the windows of the followed links;
//! between these pieces the receiver pauses and keeps what it knows of the channel's noise. Power in three or more
//! channels side by side is a wider signal (a Wi-Fi frame) and opens no channel. When live input still comes faster than
//! this work, the data channels go back to the windows of the followed links alone ([`crate::wifi::shed::Shedder`]
//! decides); a recording never sheds.
//! Standard: Bluetooth Core Specification v5.4 Vol 6 Part B clauses 1.4.1, 2.3.4.5, 2.3.4.6, 4.4.2.12 and 4.5.8.3.

use super::adv::{parse_ad, summary};
use super::conn::Conn;
use super::follow::start_to_aa_end_s;
use super::{AdvStats, Advert, LinkNote, PerChannel, HINT_TOLERANCE_HZ, RATE_HZ};
use crate::wifi::shed::{Shed, Shedder};
use sdrkit_algo_dsp::bandgate::BandGate;
use sdrkit_algo_dsp::channel::{ChannelConfig, Channelizer};
use sdrkit_algo_dsp::fir;
use sdrkit_core::{Complex32, ConfigError, StageError, Values};
use sdrkit_graph::{no_values, Decoder, Format, Kind, Outbox, Port, RunContext, Timed};
use sdrkit_proto_wlan_phy::ble::csa::{self, ChannelMap};
use sdrkit_proto_wlan_phy::ble::{
    advertising_channel_at, channel_hz, AdvPdu, BlePacket, BleReceiver, BlindPacket, Body, ChannelPlan, Link,
    LinkKind, Phy, Phys, ReceiverStats, SyncInfo, MAX_LINKS,
};

/// The width each channel keeps, Hz: the LE 2M signal and its offset.
pub const CHAIN_WIDTH_HZ: f64 = 2.4e6;
/// Half the width a channel needs inside the capture, Hz.
const NEED_HALF_HZ: f64 = 0.8e6;
/// The part of the capture that counts as inside (the radio's filters roll off at the edges).
const USABLE: f64 = 0.9;
/// A periodic train not heard for this long is dropped, s.
const TRAIN_TIMEOUT_S: f64 = 30.0;
/// A secondary channel opens this long before the earliest start of the packet it waits for, s: the receiver's warm-up and
/// clock drift.
const OPEN_BEFORE_S: f64 = 0.3e-3;
/// A secondary channel stays open this long after the latest start of a train's packet, s: the longest packet (LE Coded S=8).
const OPEN_AFTER_S: f64 = 18e-3;

/// The longest packet on `phy` with a margin, s: how long a channel stays open after the latest start of an auxiliary packet.
fn longest_s(phy: Option<Phy>) -> f64 {
    match phy {
        Some(Phy::Le1M) => 2.2e-3,
        Some(Phy::Le2M) => 1.2e-3,
        _ => 17.2e-3,
    }
}
/// The clock drift allowed per second since a train's anchor, s/s (500 ppm on each side).
const DRIFT: f64 = 1e-3;
/// Half the width the burst gate measures around a data channel, Hz.
const GATE_HALF_HZ: f64 = 0.5e6;
/// The time of one reading of the burst gate, s: under the shortest packet (44 µs on LE 2M).
const GATE_READING_S: f64 = 32e-6;
/// A data channel is received where its power is this many times its noise (4 dB): under the least a packet of a link not
/// held needs in the receiver.
const GATE_RISE: f64 = 2.5;
/// A gated channel is received from this long before a burst, s: the start of the filters, and a packet that began in
/// the reading before.
const GATE_LEAD_S: f64 = 0.15e-3;
/// A gated channel is received for this long after a burst, s: the receiver reads a packet when the longest packet its
/// header may announce is in (2.1 ms on LE 1M).
const GATE_HANG_S: f64 = 2.2e-3;
/// Power in this many channels side by side at once is a wider signal (a Wi-Fi frame), or a strong packet that spills
/// into its neighbours.
const WIDE_BANDS: usize = 3;
/// Of such channels, one is received only where it rises this many times (6 dB) above their median: the channel of
/// the strong packet is, its neighbours are not, and a packet under a wider signal that is weaker cannot be read.
const WIDE_RISE: f32 = 4.0;
/// The most pieces of one channel in one block.
const MAX_SPANS: usize = 64;

/// The level of one channel's own band: the mean power of the channel's samples through a lowpass of 650 kHz, taken on every
/// fourth sample (a mean power needs no more).
struct BandLevel {
    taps: Vec<f32>,
    sum: f64,
    n: u64,
}

impl BandLevel {
    fn new() -> BandLevel {
        BandLevel {
            taps: fir::lowpass(RATE_HZ, 0.65e6, 1.0e6, 40.0).unwrap_or_else(|_| vec![1.0]),
            sum: 0.0,
            n: 0,
        }
    }

    /// Counts a power reading of the band.
    fn add(&mut self, power: f32) {
        self.sum += f64::from(power);
        self.n += 1;
    }

    fn push(&mut self, x: &[Complex32]) {
        let l = self.taps.len();
        let mut k = l;
        while k <= x.len() {
            let y: Complex32 = self
                .taps
                .iter()
                .zip(x[k - l..k].iter().rev())
                .map(|(&t, &s)| s * t)
                .sum();
            self.sum += f64::from(y.norm_sqr());
            self.n += 1;
            k += 4;
        }
    }

    /// The mean power since the last call, dBFS; `None` before any sample, and for digital silence, whose level has no
    /// value in dB.
    fn take_dbfs(&mut self) -> Option<f64> {
        let v = (self.n > 0 && self.sum > 0.0).then(|| sdrkit_algo_dsp::meter::power_to_db(self.sum / self.n as f64));
        self.sum = 0.0;
        self.n = 0;
        v
    }
}

/// The BLE channels (0 to 39) whose centres lie inside a capture of `rate_hz` around `centre_hz`, with their offsets from the
/// centre, primary channels first.
pub fn channels_in_capture(centre_hz: f64, rate_hz: f64) -> Vec<(u8, f64)> {
    let half = rate_hz / 2.0 * USABLE + 1e3;
    let mut v: Vec<(u8, f64)> = (0..40u8)
        .filter_map(|c| channel_hz(c).map(|f| (c, f - centre_hz)))
        .filter(|&(_, off)| off.abs() + NEED_HALF_HZ <= half)
        .collect();
    v.sort_by_key(|&(c, _)| (c < 37, c));
    v
}

/// One channel: its channelizer, its receiver and its time base.
struct Chain {
    ch: Channelizer,
    rx: BleReceiver,
    buf: Vec<Complex32>,
    /// The channel, or `None` when the centre is not known (a recording: one channel at the tuned frequency).
    channel: Option<u8>,
    /// Runs all the time (a primary channel).
    always: bool,
    /// A data channel of the wide form: runs where the burst gate found power, and in its windows.
    gated: bool,
    /// The pieces the burst gate asks for, as input sample indices (from, to), in order, not yet over.
    gate: Vec<(u64, u64)>,
    /// The pieces of the block in work.
    spans: Vec<(u64, u64)>,
    /// The input sample index the chain ran up to.
    upto: u64,
    /// Packets of links not held, since the chain was made.
    unknown: u64,
    /// The absolute input index of the receiver's sample 0, set when the chain starts running.
    start: Option<f64>,
    /// The same for the piece before a pause, and the receiver's sample count at the end of the pause.
    before: (f64, u64),
    /// The receiver starts from nothing with its next piece; otherwise a gated chain pauses between pieces.
    fresh: bool,
    /// Input samples per output sample.
    ratio: f64,
    /// The channelizer and the receiver hold the signal up to `upto`.
    running: bool,
    /// The times (signal s) the chain is open, as (from, to).
    open: Vec<(f64, f64)>,
}

impl Chain {
    fn open_at(&self, from_s: f64, to_s: f64) -> bool {
        self.always || self.open.iter().any(|&(a, b)| a < to_s && b > from_s)
    }

    /// The burst gate found power in the reading `from..to` (input sample indices): the piece from `lead` before it to
    /// `hang` after it is received.
    fn burst(&mut self, from: u64, to: u64, lead: u64, hang: u64) {
        let (a, b) = (from.saturating_sub(lead), to + hang);
        let full = self.gate.len() == MAX_SPANS;
        match self.gate.last_mut() {
            Some(l) if a <= l.1 || full => l.1 = l.1.max(b),
            _ => self.gate.push((a, b)),
        }
    }

    /// Sets `spans` to the pieces of the block `first..end` the chain runs, in order and apart. `keep` is the oldest input
    /// sample still held.
    fn plan(&mut self, first: u64, end: u64, keep: u64, rate: f64) {
        self.spans.clear();
        if self.always {
            self.spans.push((first, end));
            return;
        }
        if !self.gated {
            // The windows of a pointer or a link: from the first of them to the end of the block.
            let (b0, b1) = (first as f64 / rate, end as f64 / rate);
            let t = self
                .open
                .iter()
                .filter(|&&(a, b)| a < b1 && b > b0)
                .map(|&(a, _)| a)
                .fold(f64::INFINITY, f64::min);
            if t.is_finite() {
                let from = if self.running && self.upto == first {
                    first
                } else {
                    first + (((t - b0) * rate).max(0.0) as u64).min(end - first)
                };
                self.spans.push((from, end));
            }
            return;
        }
        let low = keep.max(if self.running { self.upto } else { 0 });
        let windows = self.open.iter().map(|&(a, b)| ((a * rate).max(0.0) as u64, (b * rate).ceil().max(0.0) as u64));
        for (a, b) in self.gate.iter().copied().chain(windows) {
            let (a, b) = (a.max(low), b.min(end));
            if a < b && self.spans.len() < MAX_SPANS {
                self.spans.push((a, b));
            }
        }
        self.spans.sort_unstable();
        // Pieces that touch are one.
        let mut n = 0;
        for i in 0..self.spans.len() {
            let (a, b) = self.spans[i];
            if n > 0 && a <= self.spans[n - 1].1 {
                self.spans[n - 1].1 = self.spans[n - 1].1.max(b);
            } else {
                self.spans[n] = (a, b);
                n += 1;
            }
        }
        self.spans.truncate(n);
    }
}

/// A periodic train whose link the receivers hold.
#[derive(Clone, Copy, Debug)]
struct Train {
    link: Link,
    last_s: f64,
    /// The expected start of event `counter`, s.
    anchor_s: f64,
    counter: u16,
    interval_s: f64,
    map: Option<ChannelMap>,
}

impl Train {
    /// The (start, channel) of each event that may start in `from_s..to_s`.
    fn events(&self, from_s: f64, to_s: f64, out: &mut Vec<(f64, u8)>) {
        if self.interval_s <= 0.0 {
            return;
        }
        let Some(map) = self.map else {
            return;
        };
        let id = csa::channel_identifier(self.link.access_address);
        let k0 = ((from_s - OPEN_AFTER_S - self.anchor_s) / self.interval_s).ceil().max(0.0) as u32;
        let mut k = k0;
        loop {
            let t = self.anchor_s + k as f64 * self.interval_s;
            if t > to_s + OPEN_BEFORE_S {
                break;
            }
            let counter = self.counter.wrapping_add(k as u16);
            out.push((t, csa::csa2_channel(counter, id, &map)));
            k += 1;
            if k > k0 + 64 {
                break;
            }
        }
    }
}

/// The receivers of the channels inside the capture (module documentation).
pub struct AdvDecoder {
    chains: Vec<Chain>,
    rate: f64,
    tuned_hz: f64,
    centre_hz: f64,
    live: bool,
    input: u64,
    level: BandLevel,
    kept: ReceiverStats,
    trains: Vec<Train>,
    conns: Vec<Conn>,
    out: Vec<Timed<Advert>>,
    notes: Vec<Timed<LinkNote>>,
    blind: Vec<BlindPacket>,
    /// The CRC failures of each followed connection as last reported.
    failures: Vec<(u32, u64)>,
    wide: bool,
    shedder: Shedder,
    shed: bool,
    capture: u64,
    events: Vec<(f64, u8)>,
    conn_events: Vec<(f64, f64, u8)>,
    /// The burst gate of the wide form, and the chain of each of its bands.
    gate: Option<BandGate>,
    gate_chains: Vec<usize>,
    /// The input sample index of the gate's sample 0; `None` when the gate starts with the next block.
    gate_base: Option<u64>,
    /// The bands of the gate's last reading that wait for the next one, and those a wider signal covered in it.
    gate_last: (u64, u64),
    /// The newest input, for a piece that starts before its block; it ends where the last block ended.
    past: Vec<Complex32>,
    /// The input samples kept in `past`.
    keep: usize,
}

impl Default for AdvDecoder {
    fn default() -> Self {
        AdvDecoder {
            chains: Vec::new(),
            rate: RATE_HZ,
            tuned_hz: 0.0,
            centre_hz: 0.0,
            live: false,
            input: 0,
            level: BandLevel::new(),
            kept: ReceiverStats::default(),
            trains: Vec::new(),
            conns: Vec::new(),
            out: Vec::new(),
            notes: Vec::new(),
            blind: Vec::new(),
            failures: Vec::new(),
            wide: false,
            shedder: Shedder::default(),
            shed: false,
            capture: 0,
            events: Vec::new(),
            conn_events: Vec::new(),
            gate: None,
            gate_chains: Vec::new(),
            gate_base: None,
            gate_last: (0, 0),
            past: Vec::new(),
            keep: 0,
        }
    }
}

/// The plan of a channel: a primary channel tries the whitening of all three (a recording or a test signal may hold any of
/// them on one frequency), its own first when the source is live; another channel is known.
fn plan(channel: Option<u8>, live: bool) -> ChannelPlan {
    match channel {
        Some(c) if c < 37 => ChannelPlan::Known(c),
        Some(c) if live => ChannelPlan::Advertising { hint: Some(c) },
        _ => ChannelPlan::Advertising { hint: None },
    }
}

/// What a packet asks of the other channels.
enum Ask {
    /// Open `channel` from `from_s` to `to_s`.
    Open(u8, f64, f64),
    /// A SyncInfo in a packet that started at the given time.
    Train(SyncInfo, f64),
    /// A packet of a train's link that started at the given time.
    Heard(u32, f64),
    /// A CONNECT_IND or AUX_CONNECT_REQ: the connection to follow.
    Connect(Box<Conn>),
}

/// What packet `p` (an advert at `time_s`) asks of the other channels.
fn asks(a: &Advert, out: &mut Vec<Ask>) {
    let start = a.time_s - start_to_aa_end_s(a.phy);
    if a.kind == LinkKind::Periodic {
        out.push(Ask::Heard(a.access_address, start));
    }
    if let Some(AdvPdu {
        header,
        body: Body::Connect { init_a, adv_a, ll },
    }) = a.parsed()
    {
        // The packet ends after the PDU and the CRC (8 µs a byte on LE 1M, 4 on LE 2M, 64 on LE Coded S=8).
        let per_byte = match a.phy {
            Phy::Le1M => 8e-6,
            Phy::Le2M => 4e-6,
            Phy::LeCoded => 64e-6,
        };
        let end = a.time_s + (a.pdu.len() + 3) as f64 * per_byte;
        let aux = a.channel < 37;
        if let Some(c) = Conn::new(init_a, adv_a, &ll, end, a.phy, aux, header.ch_sel) {
            out.push(Ask::Connect(Box::new(c)));
        }
    }
    let Some(AdvPdu {
        body: Body::Extended { ext, .. },
        ..
    }) = a.parsed()
    else {
        return;
    };
    if let Some(ap) = ext.aux_ptr {
        if ap.offset > 0 {
            let at = start + ap.offset_s();
            out.push(Ask::Open(
                ap.channel,
                at - OPEN_BEFORE_S,
                at + ap.window_s() + longest_s(ap.phy()),
            ));
        }
    }
    if let Some(s) = ext.sync_info {
        out.push(Ask::Train(s, start));
    }
}

impl AdvDecoder {
    /// The wide form: every data channel inside the capture is received as well (module documentation).
    pub fn wide() -> AdvDecoder {
        AdvDecoder {
            wide: true,
            ..AdvDecoder::default()
        }
    }

    /// Whether every data channel is received now (not only the windows of the followed links).
    fn data_always(&self) -> bool {
        self.wide && !self.shed
    }

    /// Sheds the data channels or takes them back: their receivers start again in the new form.
    fn set_shed(&mut self, shed: bool) {
        if shed == self.shed {
            return;
        }
        self.shed = shed;
        let all = self.data_always();
        let gated = all && self.gate.is_some();
        for c in &mut self.chains {
            if c.channel.is_some_and(|ch| ch < 37) {
                c.always = all && !gated;
                c.gated = gated;
                c.gate.clear();
                c.rx.set_blind(all);
                c.running = false;
                c.fresh = true;
            }
        }
        self.gate_base = None;
    }

    /// Counts a piece of live input that held `signal_s` of signal and took `work_s`.
    fn worked(&mut self, work_s: f64, signal_s: f64) {
        let level = self.shedder.step(work_s, signal_s);
        self.set_shed(level != Shed::Nothing);
    }

    /// The counters of each channel.
    fn per_channel(&self) -> PerChannel {
        let mut p = PerChannel::default();
        for c in &self.chains {
            if let Some(ch) = c.channel {
                let s = c.rx.stats();
                p.good[usize::from(ch)] = s.packets;
                p.bad[usize::from(ch)] = s.crc_failures;
                p.unknown[usize::from(ch)] = c.unknown;
            }
        }
        p
    }

    /// Notes the CRC failures of each followed connection when their count changed.
    fn note_failures(&mut self, time: f64) {
        let conns = &self.conns;
        self.failures.retain(|f| conns.iter().any(|c| c.aa == f.0));
        for c in &self.conns {
            let total: u64 = self.chains.iter().map(|ch| ch.rx.crc_failures_of(c.aa)).sum();
            let known = match self.failures.iter_mut().find(|f| f.0 == c.aa) {
                Some(f) => std::mem::replace(&mut f.1, total),
                None => {
                    self.failures.push((c.aa, total));
                    0
                }
            };
            if total != known {
                self.notes.push(Timed {
                    time,
                    value: LinkNote::Failures {
                        access_address: c.aa,
                        total,
                    },
                });
            }
        }
    }

    /// The advertising channel the tuned frequency is on, for a live source only (0 when not known).
    pub fn hint(&self) -> u8 {
        if self.live {
            advertising_channel_at(self.tuned_hz, HINT_TOLERANCE_HZ).unwrap_or(0)
        } else {
            0
        }
    }

    /// The channels inside the capture, bit `c` for channel `c` (0 when the centre is not known).
    pub fn capture(&self) -> u64 {
        self.capture
    }

    fn stats(&self) -> ReceiverStats {
        let mut s = self.kept;
        for c in &self.chains {
            let r = c.rx.stats();
            s.aa_hits += r.aa_hits;
            s.crc_failures += r.crc_failures;
            s.packets += r.packets;
        }
        s
    }

    fn rebuild(&mut self) -> Result<(), ConfigError> {
        self.kept = self.stats();
        self.chains.clear();
        let rate = self.rate;
        let list: Vec<(Option<u8>, f64)> = if self.centre_hz > 0.0 {
            channels_in_capture(self.centre_hz, rate)
                .into_iter()
                .map(|(c, o)| (Some(c), o))
                .collect()
        } else {
            Vec::new()
        };
        let list = if list.is_empty() {
            // The centre is not known, or no channel fits: one channel at the tuned frequency.
            let off = if self.centre_hz > 0.0 {
                self.tuned_hz - self.centre_hz
            } else {
                0.0
            };
            let ch = advertising_channel_at(self.tuned_hz, HINT_TOLERANCE_HZ)
                .filter(|_| self.centre_hz > 0.0);
            vec![(ch, off)]
        } else {
            list
        };
        self.capture = list
            .iter()
            .filter_map(|&(c, _)| c)
            .fold(0u64, |m, c| m | 1 << c);
        // The gate reads every channel inside, in order of frequency: the primary channels show a wider signal too.
        self.gate_chains.clear();
        if self.wide && list.iter().any(|&(c, _)| c.is_some_and(|c| c < 37)) {
            self.gate_chains.extend(0..list.len());
            self.gate_chains.sort_by(|&a, &b| list[a].1.total_cmp(&list[b].1));
        }
        let bands: Vec<(f64, f64)> = self.gate_chains.iter().map(|&i| (list[i].1, GATE_HALF_HZ)).collect();
        self.gate = BandGate::new(rate, &bands, GATE_READING_S, GATE_RISE).ok();
        self.gate_base = None;
        self.past.clear();
        self.keep = self.gate.as_ref().map_or(0, |g| {
            // A reading is taken when the next one is in, one frame after its end at the latest.
            (GATE_LEAD_S * rate) as usize + 2 * g.reading() + g.frame()
        });
        self.past.reserve(2 * self.keep);
        let all = self.data_always();
        let gated = all && self.gate.is_some();
        for (channel, off) in list {
            let mut cfg = ChannelConfig::new(rate, off, CHAIN_WIDTH_HZ.min(rate * 0.6), RATE_HZ);
            cfg.exact_rate = true;
            let ch = Channelizer::new(cfg).map_err(ConfigError::from)?;
            let secondary = channel.is_some_and(|c| c < 37);
            let phys = if secondary { Phys::ALL } else { Phys::PRIMARY };
            let mut rx = BleReceiver::new((RATE_HZ / 1e6) as usize, phys)
                .map_err(|e| ConfigError::Stage(StageError::new(e)))?;
            let _ = rx.set_channels(plan(channel, self.live));
            let always = !secondary || (all && !gated);
            rx.set_blind(secondary && all);
            for t in &self.trains {
                let _ = rx.add_link(t.link);
            }
            for c in &self.conns {
                let _ = rx.add_link(Link::new(c.aa, c.crc_init, LinkKind::Data));
            }
            self.chains.push(Chain {
                ratio: rate / ch.output_rate(),
                ch,
                rx,
                buf: Vec::new(),
                channel,
                always,
                gated: secondary && gated,
                gate: Vec::with_capacity(MAX_SPANS),
                spans: Vec::with_capacity(MAX_SPANS),
                upto: 0,
                unknown: 0,
                start: None,
                before: (0.0, 0),
                fresh: true,
                running: false,
                open: Vec::new(),
            });
        }
        Ok(())
    }

    /// Opens the chain of `channel` from `from_s` to `to_s`.
    fn open(&mut self, channel: u8, from_s: f64, to_s: f64) {
        if let Some(c) = self.chains.iter_mut().find(|c| c.channel == Some(channel)) {
            let known = c
                .open
                .iter()
                .any(|&(a, b)| (a - from_s).abs() < 1e-6 && (b - to_s).abs() < 1e-6);
            if !c.always && !known && c.open.len() < 64 {
                c.open.push((from_s, to_s));
            }
        }
    }

    /// Adds the link of a periodic train that a SyncInfo described, or refreshes it.
    fn follow_train(&mut self, s: SyncInfo, start_s: f64) {
        let link = Link::new(s.access_address, s.crc_init, LinkKind::Periodic);
        let anchor = (s.offset_base > 0).then(|| start_s + s.offset_s());
        if let Some(t) = self
            .trains
            .iter_mut()
            .find(|t| t.link.access_address == link.access_address)
        {
            t.last_s = start_s;
            if let Some(a) = anchor {
                t.anchor_s = a;
                t.counter = s.event_counter;
            }
            return;
        }
        if self.trains.len() + 1 >= MAX_LINKS {
            return;
        }
        self.trains.push(Train {
            link,
            last_s: start_s,
            anchor_s: anchor.unwrap_or(f64::NAN),
            counter: s.event_counter,
            interval_s: s.interval_s(),
            map: ChannelMap::from_bytes(s.channel_map),
        });
        for c in &mut self.chains {
            let _ = c.rx.add_link(link);
        }
    }

    /// Follows connection `c`, or starts it again when its access address is followed already.
    fn follow_conn(&mut self, c: Conn) {
        if let Some(old) = self.conns.iter_mut().find(|o| o.aa == c.aa) {
            *old = c;
            return;
        }
        if self.trains.len() + self.conns.len() + 1 >= MAX_LINKS {
            return;
        }
        let link = Link::new(c.aa, c.crc_init, LinkKind::Data);
        for ch in &mut self.chains {
            let _ = ch.rx.add_link(link);
        }
        self.conns.push(c);
    }

    /// Drops the connections that are over at `now_s`.
    fn drop_old_conns(&mut self, now_s: f64) {
        let mut i = 0;
        while i < self.conns.len() {
            if self.conns[i].over(now_s) {
                let aa = self.conns[i].aa;
                for c in &mut self.chains {
                    c.rx.remove_link(aa);
                }
                self.conns.remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// Opens the channels of the connection events that may start in this block.
    fn open_conn_events(&mut self, from_s: f64, to_s: f64) {
        self.conn_events.clear();
        for c in &self.conns {
            c.events(from_s, to_s, &mut self.conn_events);
        }
        for i in 0..self.conn_events.len() {
            let (a, b, ch) = self.conn_events[i];
            self.open(ch, a, b);
        }
    }

    /// Places the packets of the followed connections in this block's output, in time order.
    fn place_conn_packets(&mut self) {
        for t in &mut self.out {
            let a = &mut t.value;
            if a.kind != LinkKind::Data {
                continue;
            }
            if let Some(c) = self.conns.iter_mut().find(|c| c.aa == a.access_address) {
                let start = a.time_s - start_to_aa_end_s(a.phy);
                a.conn = c.heard(start, a.channel, &a.pdu);
            }
        }
    }

    /// A packet of a train started at `start_s`: the train's events are counted from it.
    fn heard_train(&mut self, aa: u32, start_s: f64) {
        if let Some(t) = self
            .trains
            .iter_mut()
            .find(|t| t.link.access_address == aa)
        {
            t.last_s = start_s;
            if t.anchor_s.is_finite() && t.interval_s > 0.0 {
                let k = ((start_s - t.anchor_s) / t.interval_s).round();
                if k >= 0.0 && (start_s - t.anchor_s - k * t.interval_s).abs() < 2e-3 {
                    t.counter = t.counter.wrapping_add(k as u16);
                    t.anchor_s = start_s;
                }
            } else {
                t.anchor_s = start_s;
            }
        }
    }

    fn drop_old_trains(&mut self, now_s: f64) {
        let mut i = 0;
        while i < self.trains.len() {
            if now_s - self.trains[i].last_s > TRAIN_TIMEOUT_S {
                let aa = self.trains[i].link.access_address;
                for c in &mut self.chains {
                    c.rx.remove_link(aa);
                }
                self.trains.remove(i);
            } else {
                i += 1;
            }
        }
    }

    /// Opens the channels of the train events that may start in this block.
    fn open_train_events(&mut self, from_s: f64, to_s: f64) {
        self.events.clear();
        for t in &self.trains {
            if t.anchor_s.is_finite() {
                let before = self.events.len();
                t.events(from_s, to_s, &mut self.events);
                let drift = (from_s - t.anchor_s).abs() * DRIFT;
                for e in &mut self.events[before..] {
                    e.0 -= drift;
                }
            }
        }
        for i in 0..self.events.len() {
            let (t, ch) = self.events[i];
            self.open(ch, t - OPEN_BEFORE_S, t + OPEN_AFTER_S);
        }
    }

    /// Feeds the burst gate the block `x` that starts at input sample `first`: each data channel takes the pieces to receive.
    fn run_gate(&mut self, x: &[Complex32], first: u64) {
        if self.input != first {
            // The input does not follow the last block.
            self.past.clear();
            self.gate_base = None;
        }
        let on = self.data_always();
        let Some(gate) = self.gate.as_mut().filter(|_| on) else {
            return;
        };
        if self.gate_base.is_none() {
            gate.reset();
            self.gate_last = (0, 0);
            for c in &mut self.chains {
                c.gate.clear();
                c.running &= !c.gated;
                c.fresh |= c.gated;
            }
        }
        let base = *self.gate_base.get_or_insert(first);
        let rate = self.rate;
        let (lead, hang) = ((GATE_LEAD_S * rate) as u64, (GATE_HANG_S * rate) as u64);
        let reading = gate.reading() as u64;
        let (chains, map, level) = (&mut self.chains, &self.gate_chains, &mut self.level);
        let last = &mut self.gate_last;
        gate.process(x, |t, active, power, noise| {
            let kept = without_wide(active, power, noise);
            let wide = active & !kept;
            // A wider signal starts and ends inside a reading, where it may show in a few channels only: the reading
            // before it and the one after it are not taken either.
            let (before, _) = std::mem::replace(last, (kept & !last.1, wide));
            let take = before & !wide;
            for (b, &i) in map.iter().enumerate() {
                if i == 0 && chains[0].gated {
                    // No primary channel is inside: the level is that of the first data channel.
                    level.add(power[b]);
                }
                if take >> b & 1 == 1 && t >= reading && chains[i].gated {
                    chains[i].burst(base + t - reading, base + t, lead, hang);
                }
            }
        });
    }

    /// Keeps the newest input for the pieces of the next block that start before it.
    fn keep_past(&mut self, x: &[Complex32]) {
        if self.keep == 0 {
            return;
        }
        if x.len() >= self.keep {
            self.past.clear();
            self.past.extend_from_slice(&x[x.len() - self.keep..]);
        } else {
            let drop = (self.past.len() + x.len()).saturating_sub(self.keep);
            self.past.drain(..drop);
            self.past.extend_from_slice(x);
        }
    }

    /// Runs chain `i` over the pieces of `x` (which starts at absolute index `first`) it is open for.
    fn run_chain(&mut self, i: usize, x: &[Complex32], first: u64, asks_out: &mut Vec<Ask>) {
        let rate = self.rate;
        let end = first + x.len() as u64;
        let past_first = first.saturating_sub(self.past.len() as u64);
        let c = &mut self.chains[i];
        c.plan(first, end, past_first, rate);
        for k in 0..c.spans.len() {
            let (a, b) = c.spans[k];
            // A chain that slept starts again where its piece starts. The receiver of a gated chain pauses: it keeps the
            // noise of the channel, which it read after the last burst.
            if !(c.running && c.upto == a) {
                c.ch.reset();
                if c.fresh || !c.gated {
                    c.rx.reset();
                }
                c.before = (c.start.take().unwrap_or(0.0), c.rx.samples());
            }
            c.fresh = false;
            c.buf.clear();
            if a < first {
                let from = (a - past_first) as usize;
                let to = (b.min(first) - past_first) as usize;
                c.ch.process(&self.past[from..to], &mut c.buf);
            }
            if b > first {
                c.ch.process(&x[(a.max(first) - first) as usize..(b - first) as usize], &mut c.buf);
            }
            let consumed = c.rx.samples() as f64 * c.ratio;
            let start = *c.start.get_or_insert(a as f64 - consumed);
            let (ratio, delay) = (c.ratio, c.ch.delay());
            // A packet the receiver had before the pause is timed by the piece it came in.
            let (before, since) = c.before;
            let anchor = move |sample: u64| if sample >= since { start } else { before };
            if i == 0 && !c.gated {
                // The level counts the first channel's own band only (a primary channel when the capture holds one).
                self.level.push(&c.buf);
            }
            let out = &mut self.out;
            c.rx.process(&c.buf, |p| {
                let at = anchor(p.sample) + p.sample as f64 * ratio - delay;
                let time_s = at.max(0.0) / rate;
                if let Some(a) = advert(p, time_s) {
                    asks(&a, asks_out);
                    out.push(Timed {
                        time: time_s,
                        value: a,
                    });
                }
            });
            c.rx.take_blind(&mut self.blind);
            c.unknown += self.blind.len() as u64;
            for packet in self.blind.drain(..) {
                let time = (anchor(packet.sample) + packet.sample as f64 * ratio - delay).max(0.0) / rate;
                self.notes.push(Timed {
                    time,
                    value: LinkNote::Unknown {
                        time_s: time,
                        packet,
                    },
                });
            }
            c.upto = b;
            c.running = true;
        }
    }
}

/// The active bands of a reading of the burst gate less those under a wider signal and the neighbours of a strong packet
/// (the bands are the channels in order of frequency).
fn without_wide(active: u64, power: &[f32], noise: &[f32]) -> u64 {
    let mut out = active;
    let mut b = 0;
    while b < power.len() {
        if active >> b & 1 == 0 {
            b += 1;
            continue;
        }
        let run = ((active >> b).trailing_ones() as usize).min(power.len() - b);
        let bands = b..b + run;
        if run >= WIDE_BANDS && noise[bands.clone()].iter().all(|&n| n > 0.0) {
            let rise = |k: usize| power[k] / noise[k];
            // The lower median: two packets side by side with their neighbours stay.
            let mut rises = [0.0f32; 64];
            for (r, k) in rises.iter_mut().zip(bands.clone()) {
                *r = rise(k);
            }
            let (_, &mut median, _) = rises[..run].select_nth_unstable_by((run - 1) / 2, f32::total_cmp);
            for k in bands {
                if rise(k) <= WIDE_RISE * median {
                    out &= !(1 << k);
                }
            }
        }
        b += run;
    }
    out
}

/// The advert of a good packet at signal time `time_s`.
fn advert(p: &BlePacket<'_>, time_s: f64) -> Option<Advert> {
    let (info, summary) = if p.link.kind == LinkKind::Data {
        (Default::default(), super::conn::summary(p.pdu))
    } else {
        let pdu = AdvPdu::parse(p.pdu).ok()?;
        let info = parse_ad(pdu.data().unwrap_or(&[]));
        let summary = summary(&pdu, &info);
        (info, summary)
    };
    Some(Advert {
        time_s,
        channel: p.channel,
        level_dbfs: p.level_dbfs.max(-200.0),
        offset_hz: p.offset_hz,
        deviation_hz: p.deviation_hz,
        snr_db: p.snr_db,
        pdu: p.pdu.to_vec(),
        info,
        summary,
        phy: p.phy,
        coding: p.coding,
        kind: p.link.kind,
        access_address: p.link.access_address,
        conn: None,
    })
}

impl Decoder for AdvDecoder {
    type Input = Complex32;
    fn name(&self) -> &'static str {
        if self.wide {
            "wlan.ble_wide"
        } else {
            "wlan.ble_adv"
        }
    }
    fn outputs(&self) -> Vec<Port> {
        vec![
            Port::typed::<Advert>("adverts"),
            Port::typed::<AdvStats>("stats"),
            Port::typed::<LinkNote>("links"),
        ]
    }
    fn values(&self) -> Values {
        no_values()
    }
    fn configure(&mut self, input: &Format) -> Result<Vec<Format>, ConfigError> {
        if input.rate < RATE_HZ * 0.999_999 {
            return Err(ConfigError::RateTooLow {
                need: RATE_HZ,
                got: input.rate,
            });
        }
        self.rate = input.rate;
        self.tuned_hz = input.tuned_hz;
        self.centre_hz = input.centre_hz;
        self.input = 0;
        self.level = BandLevel::new();
        self.kept = ReceiverStats::default();
        self.trains.clear();
        self.chains.clear();
        self.rebuild()?;
        self.failures.clear();
        Ok(vec![
            Format::new(Kind::typed::<Advert>(), 0.0),
            Format::new(Kind::typed::<AdvStats>(), 0.0),
            Format::new(Kind::typed::<LinkNote>(), 0.0),
        ])
    }
    fn retune(&mut self, input: &Format) {
        self.tuned_hz = input.tuned_hz;
        self.centre_hz = input.centre_hz;
        let _ = self.rebuild();
    }
    fn attach(&mut self, ctx: &RunContext) {
        self.live = ctx.live;
        // What a live run shed is taken back: the new input may be a recording.
        self.shedder = Shedder::default();
        self.set_shed(false);
        let live = self.live;
        for c in &mut self.chains {
            let _ = c.rx.set_channels(plan(c.channel, live));
        }
    }
    fn process(&mut self, x: &[Complex32], first: u64, out: &mut Outbox) {
        let rate = self.rate;
        let (b0, b1) = (first as f64 / rate, (first + x.len() as u64) as f64 / rate);
        let started = (self.live && self.wide).then(std::time::Instant::now);
        self.out.clear();
        self.notes.clear();
        self.run_gate(x, first);
        self.open_train_events(b0, b1);
        self.open_conn_events(b0, b1);
        let mut asks_v: Vec<Ask> = Vec::new();
        // At most 40 chains: bit `i` is chain `i`.
        let mut done = 0u64;
        // Primary channels first, then the gated data channels and every secondary channel a packet opened, until none
        // opens another.
        let mut pass = 0;
        loop {
            for i in 0..self.chains.len() {
                if done & (1 << i) != 0 {
                    continue;
                }
                let c = &self.chains[i];
                let ready = if c.gated { pass > 0 } else { c.always || c.open_at(b0, b1) };
                if !ready {
                    continue;
                }
                done |= 1 << i;
                self.run_chain(i, x, first, &mut asks_v);
            }
            let pending = std::mem::take(&mut asks_v);
            if pending.is_empty() && pass > 0 {
                break;
            }
            pass += 1;
            if pending.is_empty() {
                continue;
            }
            for a in pending {
                match a {
                    Ask::Open(ch, from, to) => self.open(ch, from, to),
                    Ask::Train(s, t) => self.follow_train(s, t),
                    Ask::Heard(aa, t) => self.heard_train(aa, t),
                    Ask::Connect(c) => self.follow_conn(*c),
                }
            }
            self.open_train_events(b0, b1);
            self.open_conn_events(b0, b1);
        }
        let end = first + x.len() as u64;
        for (i, c) in self.chains.iter_mut().enumerate() {
            if done & (1 << i) == 0 {
                c.running = false;
            }
            c.open.retain(|&(_, to)| to > b1);
            c.gate.retain(|&(_, to)| to > end);
        }
        self.keep_past(x);
        self.input = end;
        let end_s = self.input as f64 / rate;
        self.drop_old_trains(end_s);
        self.out.sort_by(|a, b| a.time.total_cmp(&b.time));
        self.place_conn_packets();
        self.drop_old_conns(end_s);
        out.items::<Advert>(0).append(&mut self.out);
        self.note_failures(end_s);
        self.notes.sort_by(|a, b| a.time.total_cmp(&b.time));
        out.items::<LinkNote>(2).append(&mut self.notes);
        if let Some(t) = started {
            self.worked(t.elapsed().as_secs_f64(), x.len() as f64 / rate.max(1.0));
        }
        let s = self.stats();
        let stats = AdvStats {
            time_s: end_s,
            aa_hits: s.aa_hits,
            crc_failures: s.crc_failures,
            packets: s.packets,
            channel: self.hint(),
            level_dbfs: self.level.take_dbfs(),
            capture: self.capture,
            centre_known: self.centre_hz > 0.0,
            trains: self.trains.len() as u32,
            connections: self.conns.len() as u32,
            rate_hz: rate,
            wide: self.wide,
            shed: self.shed,
            per: self.per_channel(),
        };
        out.items::<AdvStats>(1).push(Timed {
            time: end_s,
            value: stats,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::without_wide;

    #[test]
    fn a_wider_signal_is_left_out_and_a_packet_above_it_is_kept() {
        let noise = [1.0f32; 6];
        // One channel, and two side by side: all kept.
        assert_eq!(without_wide(0b00_0100, &[1.0, 1.0, 30.0, 1.0, 1.0, 1.0], &noise), 0b00_0100);
        assert_eq!(without_wide(0b01_1001, &[9.0, 1.0, 1.0, 30.0, 20.0, 1.0], &noise), 0b01_1001);
        // A signal over four channels: none is kept.
        assert_eq!(without_wide(0b01_1110, &[1.0, 20.0, 30.0, 25.0, 18.0, 1.0], &noise), 0);
        // A strong packet that spills into both neighbours, and a packet well above a wider signal: its channel only.
        assert_eq!(without_wide(0b00_1110, &[1.0, 3.0, 900.0, 4.0, 1.0, 1.0], &noise), 0b00_0100);
        assert_eq!(without_wide(0b11_1111, &[20.0, 22.0, 18.0, 200.0, 25.0, 21.0], &noise), 0b00_1000);
        // A wider signal that is weak at its edge.
        assert_eq!(without_wide(0b11_1111, &[3.0, 22.0, 18.0, 20.0, 25.0, 6.0], &noise), 0);
        // Two packets side by side that spill into their neighbours.
        assert_eq!(without_wide(0b01_1110, &[1.0, 3.0, 500.0, 600.0, 2.6, 1.0], &noise), 0b00_1100);
        // Before the noise is known nothing is left out.
        assert_eq!(without_wide(0b11_1111, &[1.0; 6], &[0.0; 6]), 0b11_1111);
    }
}
