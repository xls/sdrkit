//! The gain of a radio, set as the stack of the session that reads it wants it ([`AutoGain`]): the automatic gain of the
//! radio, a high fixed gain raised until the noise of the radio rises with it, or a gain found once from
//! the level and held. The control thread carries out one step of a session at a tick, paced by the time of the samples
//! that the stack was fed.
//!
//! The rule runs for a session of the host with a stack, while its setting [`GAIN_BY_STACK`] is on, on a radio with a
//! gain that no other session can steer. A test signal has no gain to find and is left alone. A gain control that the
//! host sets on the radio ([`is_gain_control`]) ends the rule for the session, and so does a radio that does not take a
//! value. When the session stops or changes its stack, an amplifier that the rule switched on is switched off.

use crate::feed::lock;
use crate::radio::Radio;
use crate::session::{By, Session, GAIN_BY_STACK};
use crate::{Input, RadioId, SessionId, SessionState, Shared, SYNTH};
use sdrkit_core::{AutoGain, Owner, Value};
use sdrkit_driver_core::form::RF_AMP_FORM;
use sdrkit_driver_core::{AGC, GAIN};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// The signal that a stack is fed before the first step, s: a host that sets [`GAIN_BY_STACK`] off right after the
/// start is in time.
const START_S: f64 = 0.25;
/// The signal between two raises of a high gain, and from the start to the gain that is held, s.
const ROUND_S: f64 = 2.0;
/// A high gain starts at the top of the range of the radio, at most this, dB.
const HIGH_DB: f64 = 50.0;
/// A high gain is raised by this each round, dB.
const RAISE_DB: f64 = 5.0;
/// A high gain is high enough once the noise is this much above the lowest noise that the rule saw, dB: the noise of
/// the radio's first stage then covers that of the stages after it and the steps of the converter, and more gain
/// brings no weaker signal. The noise itself says too little: near the steps of an 8-bit converter it reads about the
/// same over 30 dB of gain, and not the same from one start to the next.
const RISE_DB: f64 = 3.0;
/// No raise above this noise, dBFS: room above it for strong pulses.
const NOISE_TOP_DBFS: f64 = -20.0;
/// The most raises after a start.
const RAISES: u8 = 10;
/// The noise above which an amplifier that the rule switched on overloads the radio, dBFS.
const OVERLOAD_DBFS: f64 = -10.0;
/// The level that a held gain aims the signal at, dBFS: room for peaks, well above the floor.
const HOLD_DBFS: f64 = -25.0;

const AMP_ON: &str = "Weak signals: the RF amplifier of the radio is on while this stack runs.";
const AMP_OVERLOAD: &str = "The RF amplifier overloaded the radio and is off again.";

/// True for the key of a gain control of a radio: the gain, the automatic gain, a gain stage or the amplifier. A value
/// that the host gives one of them on a radio ends the gain rule of the session that reads the radio
/// ([`GAIN_BY_STACK`]).
pub fn is_gain_control(key: &str) -> bool {
    matches!(
        key,
        "gain" | "agc" | "lna_gain" | "vga_gain" | "mixer_gain" | "amp"
    ) || key.starts_with("gain.")
}

/// A radio as the host sets it: a value that the radio takes for one of its gain controls is counted
/// ([`Radio::gain_by_hand`]).
pub(crate) struct HandWatch<'a> {
    pub(crate) owner: &'a mut dyn Owner,
    pub(crate) radio: &'a Radio,
}

impl Owner for HandWatch<'_> {
    fn schema(&self) -> &Arc<sdrkit_core::Schema> {
        self.owner.schema()
    }
    fn values(&self) -> Option<&sdrkit_core::Values> {
        self.owner.values()
    }
    fn apply(
        &mut self,
        id: sdrkit_core::SettingId,
        value: &Value,
    ) -> Result<(), sdrkit_core::SettingError> {
        let gain = self
            .owner
            .schema()
            .setting(id)
            .is_some_and(|d| is_gain_control(&d.field.key));
        let r = self.owner.apply(id, value);
        if gain && r.is_ok() {
            self.radio.gain_by_hand.fetch_add(1, Ordering::AcqRel);
        }
        r
    }
    fn results_decl(&self) -> &Arc<sdrkit_core::ResultsDecl> {
        self.owner.results_decl()
    }
    fn results(&self) -> &sdrkit_core::Results {
        self.owner.results()
    }
    fn events(&self) -> &[sdrkit_core::EventDecl] {
        self.owner.events()
    }
    fn commands(&self) -> &sdrkit_core::Commands {
        self.owner.commands()
    }
    fn invoke(
        &mut self,
        id: sdrkit_core::CommandId,
        args: &sdrkit_core::Values,
    ) -> Result<Option<sdrkit_core::Record>, sdrkit_core::CommandError> {
        self.owner.invoke(id, args)
    }
    fn problem(&mut self, text: &str) {
        self.owner.problem(text);
    }
}

/// The gain after one raise: `gain` plus [`RAISE_DB`], whole dB, at most `top`. `None` when the gain is high enough:
/// `noise` is [`RISE_DB`] above `floor`, the lowest noise seen, or above [`NOISE_TOP_DBFS`], or the gain is at `top`. A
/// high gain is never lowered.
fn raised(noise: f64, floor: f64, gain: f64, top: f64) -> Option<f64> {
    if noise >= floor + RISE_DB || noise >= NOISE_TOP_DBFS {
        return None;
    }
    let wanted = (gain + RAISE_DB).round().min(top);
    (wanted > gain).then_some(wanted)
}

/// The gain to hold: `gain` moved by what `level` lacks of [`HOLD_DBFS`], whole dB, inside `range`.
fn held(level: f64, gain: f64, range: (f64, f64)) -> f64 {
    (gain + HOLD_DBFS - level).round().clamp(range.0, range.1)
}

fn ns(seconds: f64) -> u64 {
    (seconds * 1e9) as u64
}

/// What the rule of a session does next.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Next {
    /// The first step: the automatic gain, the high gain and the amplifier.
    Start,
    /// A raise of a high gain, and the raises left after it.
    Raise(u8),
    /// The gain that is held, from the level.
    Hold,
    /// Nothing more.
    Nothing,
}

/// The rule of one session on its radio.
#[derive(Debug)]
pub(crate) struct GainRule {
    session: SessionId,
    radio: RadioId,
    /// The number of the receiver of the session that the rule runs for.
    generation: u64,
    wish: AutoGain,
    next: Next,
    /// The signal time of the session at which `next` is due, ns.
    due_ns: u64,
    /// [`Radio::gain_by_hand`] when the rule began.
    hand: u64,
    /// The gain that the radio had after the last one that the rule set.
    gain: Option<f64>,
    /// The lowest noise that the rule saw at a raise, dBFS.
    floor: Option<f64>,
    /// The rule switched the amplifier of the radio on.
    amp_on: bool,
}

impl GainRule {
    /// Ends the steps of the rule. An amplifier that it switched on is still switched off when the session ends.
    fn end(&mut self) {
        self.next = Next::Nothing;
    }
}

/// The gain range of `radio` and its gain now. `None` for a radio without a gain.
fn gain_of(radio: &Radio) -> Option<((f64, f64), f64)> {
    let o = radio.owner.lock();
    let (min, max, _) = o.capabilities().gain_db.filter(|(min, max, _)| max > min)?;
    match o.setting_value(GAIN.field.key)? {
        Value::F64(g) => Some(((min, max), g)),
        _ => None,
    }
}

/// The gain in force after a set, if the radio took it: `after` is what the radio answered to a gain other than
/// `before`, the gain that it had. `None` for a radio that refused (no answer), and for one whose gain stayed where it
/// was: a radio that a server holds answers with the gain of the server. A radio with gain steps answers with the step
/// that it took, which counts.
fn taken(before: f64, after: Option<f64>) -> Option<f64> {
    after.filter(|a| *a != before)
}

/// Sets the gain of `radio` to `wanted`, and returns the gain in force afterwards. `None` if the radio did not take it
/// ([`taken`]).
fn set_gain(radio: &Radio, wanted: f64) -> Option<f64> {
    let mut o = radio.owner.lock();
    let Value::F64(before) = o.setting_value(GAIN.field.key)? else {
        return None;
    };
    if before == wanted {
        return Some(wanted);
    }
    let after = match o.set_and_read(GAIN.field.key, &Value::F64(wanted)) {
        Some(Value::F64(g)) => Some(g),
        _ => None,
    };
    taken(before, after)
}

/// Sets the switch `key` of `radio` to `on`. True if the radio has it in that position afterwards, and for a radio
/// without the switch.
fn set_switch(radio: &Radio, key: &str, on: bool) -> bool {
    let mut o = radio.owner.lock();
    match o.setting_value(key) {
        None => true,
        Some(v) if v == Value::Bool(on) => true,
        Some(_) => o.set_and_read(key, &Value::Bool(on)) == Some(Value::Bool(on)),
    }
}

impl Shared {
    /// Carries out the step that is due of the rule of each session, begins the rule of a session that has none, and
    /// ends the rule of a session that stopped, changed its stack or has [`GAIN_BY_STACK`] off.
    pub(crate) fn step_gains(&self) {
        let sessions: Vec<(SessionId, Arc<Session>)> = lock(&self.sessions)
            .iter()
            .filter(|(_, s)| s.by == By::Host && matches!(s.input, Input::Radio(_)))
            .map(|(h, s)| (SessionId::new(h), Arc::clone(s)))
            .collect();
        let mut rules = lock(&self.gains);
        // The rule of a session that is gone.
        let mut i = 0;
        while i < rules.len() {
            if sessions.iter().any(|(id, _)| *id == rules[i].session) {
                i += 1;
            } else {
                let r = rules.swap_remove(i);
                self.restore_gain(&r, None);
            }
        }
        for (id, s) in &sessions {
            let (running, generation, on, wish) = {
                let c = lock(&s.control);
                (
                    c.state != SessionState::Stopped && !s.finished(),
                    c.generation(),
                    c.values().is_none_or(|v| v.get(&GAIN_BY_STACK)),
                    c.stack.map(|d| d.auto_gain),
                )
            };
            let at = rules.iter().position(|r| r.session == *id);
            let keep = running && on && at.is_none_or(|i| rules[i].generation == generation);
            let at = match at {
                Some(i) if !keep => {
                    let r = rules.swap_remove(i);
                    self.restore_gain(&r, Some(s));
                    None
                }
                at => at,
            };
            let (Input::Radio(radio_id), Some(wish), true) = (s.input, wish, running && on) else {
                continue;
            };
            let Some(radio) = self.radio(radio_id) else {
                continue;
            };
            let i = at.unwrap_or_else(|| {
                let alone = radio.feed.readers() <= 1;
                let fits = radio.driver != SYNTH && alone && gain_of(&radio).is_some();
                rules.push(GainRule {
                    session: *id,
                    radio: radio_id,
                    generation,
                    wish,
                    next: if fits { Next::Start } else { Next::Nothing },
                    due_ns: s.signal_ns() + ns(START_S),
                    hand: s.gain_base.load(Ordering::Acquire),
                    gain: None,
                    floor: None,
                    amp_on: false,
                });
                rules.len() - 1
            });
            let rule = &mut rules[i];
            if rule.next == Next::Nothing {
                continue;
            }
            // The host took a gain control of the radio: what the radio has now is the host's.
            if radio.gain_by_hand.load(Ordering::Acquire) != rule.hand {
                rule.amp_on = false;
                rule.end();
                continue;
            }
            let now = s.signal_ns();
            if now < rule.due_ns {
                continue;
            }
            if let Some(note) = step(rule, s, &radio, now) {
                lock(&s.control).gain_note(Some(note));
            }
        }
    }

    /// Ends the rule of session `id`, if it has one: an amplifier that the rule switched on is switched off, and the
    /// note of the rule goes.
    pub(crate) fn end_gain(&self, id: SessionId) {
        let s = self.session(id);
        let mut rules = lock(&self.gains);
        if let Some(i) = rules.iter().position(|r| r.session == id) {
            let r = rules.swap_remove(i);
            self.restore_gain(&r, s.as_deref());
        }
    }

    /// Ends the rule of every session.
    pub(crate) fn end_gains(&self) {
        for r in lock(&self.gains).drain(..) {
            self.restore_gain(&r, None);
        }
    }

    /// Takes a new count of the values that the host gave the gain controls of the radio of session `s`
    /// ([`Session::gain_base`]): the values before it are no reason to end a rule that begins now.
    pub(crate) fn gain_from_now(&self, s: &Session) {
        if let Input::Radio(r) = s.input {
            if let Some(radio) = self.radio(r) {
                let n = radio.gain_by_hand.load(Ordering::Acquire);
                s.gain_base.store(n, Ordering::Release);
            }
        }
    }

    /// Switches the amplifier of the radio of `rule` off, if the rule switched it on, it is still on and the host set no
    /// gain control of the radio since the rule began. The note of the rule in its session `s` goes.
    fn restore_gain(&self, rule: &GainRule, s: Option<&Session>) {
        if let Some(s) = s {
            lock(&s.control).gain_note(None);
        }
        if !rule.amp_on {
            return;
        }
        let Some(radio) = self.radio(rule.radio) else {
            return;
        };
        if radio.gain_by_hand.load(Ordering::Acquire) != rule.hand {
            return;
        }
        let mut o = radio.owner.lock();
        if o.setting_value(RF_AMP_FORM.key) == Some(Value::Bool(true)) {
            let _ = o.set_and_read(RF_AMP_FORM.key, &Value::Bool(false));
        }
    }
}

/// Carries out the step of `rule` that is due at the signal time `now` of its session `s` on `radio`, and returns a note
/// for the host if the step has one.
fn step(rule: &mut GainRule, s: &Session, radio: &Radio, now: u64) -> Option<&'static str> {
    let Some((range, gain)) = gain_of(radio) else {
        rule.end();
        return None;
    };
    // Another hand moved the gain since the rule set it: the rule leaves it there.
    if rule.gain.is_some_and(|set| set != gain) {
        rule.end();
        return None;
    }
    let agc = AGC.field.key;
    match rule.next {
        Next::Nothing => None,
        Next::Start => match rule.wish {
            AutoGain::Radio => {
                set_switch(radio, agc, true);
                rule.end();
                None
            }
            AutoGain::Hold => {
                rule.next = Next::Hold;
                rule.due_ns = (rule.due_ns - ns(START_S)) + ns(ROUND_S);
                None
            }
            AutoGain::High => {
                rule.end();
                if !set_switch(radio, agc, false) {
                    return None;
                }
                rule.gain = Some(set_gain(radio, range.1.min(HIGH_DB))?);
                let amp = RF_AMP_FORM.key;
                let off = radio.owner.lock().setting_value(amp) == Some(Value::Bool(false));
                if off {
                    if !set_switch(radio, amp, true) {
                        return None;
                    }
                    rule.amp_on = true;
                }
                if s.measured().0.is_some() {
                    rule.next = Next::Raise(RAISES);
                    rule.due_ns = now + ns(ROUND_S);
                }
                off.then_some(AMP_ON)
            }
        },
        Next::Raise(left) => {
            rule.end();
            let again = |rule: &mut GainRule, left: u8| {
                if left > 0 {
                    rule.next = Next::Raise(left);
                    rule.due_ns = now + ns(ROUND_S);
                }
            };
            let Some(noise) = s.measured().0.flatten() else {
                // No noise measured yet: this round is used up.
                if left > 0 {
                    again(rule, left - 1);
                }
                return None;
            };
            if rule.amp_on && noise > OVERLOAD_DBFS {
                rule.amp_on = false;
                return set_switch(radio, RF_AMP_FORM.key, false).then_some(AMP_OVERLOAD);
            }
            let floor = rule.floor.map_or(noise, |f| f.min(noise));
            let wanted = raised(noise, floor, gain, range.1);
            rule.floor = Some(floor);
            let wanted = wanted?;
            rule.gain = Some(set_gain(radio, wanted)?);
            again(rule, left.saturating_sub(1));
            None
        }
        Next::Hold => {
            rule.end();
            let level = s.measured().1?;
            if set_switch(radio, agc, false) {
                rule.gain = set_gain(radio, held(level, gain, range));
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raise_is_five_db_while_the_noise_stays_near_its_floor() {
        assert_eq!(raised(-28.0, -28.0, 50.0, 102.0), Some(55.0));
        assert_eq!(raised(-24.6, -24.8, 50.4, 102.0), Some(55.0));
        assert_eq!(raised(-27.0, -28.0, 99.0, 102.0), Some(102.0));
    }

    #[test]
    fn noise_that_rose_or_is_high_or_a_gain_at_the_top_gets_no_raise() {
        assert_eq!(raised(-24.5, -28.0, 70.0, 102.0), None);
        assert_eq!(raised(-19.0, -20.5, 50.0, 102.0), None);
        assert_eq!(raised(-40.0, -40.0, 49.6, 49.6), None);
    }

    #[test]
    fn a_radio_that_refuses_or_keeps_its_gain_did_not_take_the_gain() {
        assert_eq!(taken(20.0, None), None);
        assert_eq!(taken(20.0, Some(20.0)), None);
        assert_eq!(taken(20.0, Some(50.0)), Some(50.0));
        assert_eq!(taken(20.0, Some(49.6)), Some(49.6));
    }

    #[test]
    fn a_held_gain_moves_by_what_the_level_lacks_and_stays_in_the_range() {
        assert_eq!(held(-40.0, 30.0, (0.0, 73.0)), 45.0);
        assert_eq!(held(-5.0, 30.0, (0.0, 73.0)), 10.0);
        assert_eq!(held(-90.0, 30.0, (0.0, 73.0)), 73.0);
        assert_eq!(held(0.0, 10.0, (0.0, 73.0)), 0.0);
    }

    #[test]
    fn the_gain_controls_of_a_radio_are_the_gain_its_stages_and_the_amplifier() {
        for key in ["gain", "agc", "lna_gain", "vga_gain", "mixer_gain", "amp", "gain.LNA"] {
            assert!(is_gain_control(key), "{key}");
        }
        for key in ["centre_hz", "rate", "bandwidth", "gain2", "bias_tee"] {
            assert!(!is_gain_control(key), "{key}");
        }
    }
}
