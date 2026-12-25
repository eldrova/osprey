//! Pairing and the 10-minute visible mode, the Windows twins of macOS's `PairFlow.swift` and
//! `VisibleMode.swift`. Nothing here touches the OS: the app hands in the time and a
//! `PairCore`, which is the engine there and a stand-in in tests.
//!
//! Neither the core nor the OS says when a code or visible mode runs out, so this holds both
//! deadlines, in the milliseconds of a clock that counts sleep, and `expire` ends whatever ran
//! out. The app asks `next_deadline` when to wake, and checks again on resume and on a panel
//! open, since a wake-up can come late.

use crate::Key;
use crate::control::device_key;
use crate::panel::{Device, DeviceKind, DeviceStatus, Pair, PairPhase, PairedDevice};
use crate::peer::{PeerText, device_name};

/// `docs/protocol.md` section 5.10: a code works for 120 s and for 3 attempts.
pub const CODE_LIFETIME_MS: u64 = 120_000;
pub const ATTEMPTS: u32 = 3;
pub const CODE_LENGTH: usize = 6;
/// The visible mode's 10 minutes.
pub const VISIBLE_LIFETIME_MS: u64 = 600_000;

/// The part of the engine pairing and visible mode use.
pub trait PairCore {
    /// Issues a code to show, replacing any other. None when the core could not.
    fn show_code(&mut self) -> Option<String>;
    fn hide_code(&mut self);
    /// Pairs with the device whose row has `key`, at the address and with the device id its
    /// look-up proved, and returns the id its `paired` or `pair_failed` will carry. None when
    /// that device cannot be reached.
    fn pair(&mut self, code: &str, key: u64) -> Option<u64>;
    fn cancel(&mut self, id: u64);
    fn set_visible(&mut self, on: bool);
}

/// The 10-minute switch. The core ends its own visible mode without an event, so this holds
/// the deadline that turns the switch, and the DNS-SD record, off with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Visible {
    until: Option<u64>,
    /// Pairing turned this on, so pairing turns it off.
    held_for_pairing: bool,
}

impl Visible {
    pub fn is_on(&self) -> bool {
        self.until.is_some()
    }

    pub fn deadline(&self) -> Option<u64> {
        self.until
    }

    pub fn toggle(&mut self, now: u64, core: &mut dyn PairCore) {
        self.set(!self.is_on(), now, core);
    }

    /// On starts the 10 minutes again.
    pub fn set(&mut self, on: bool, now: u64, core: &mut dyn PairCore) {
        self.held_for_pairing = false;
        self.until = on.then(|| now.saturating_add(VISIBLE_LIFETIME_MS));
        core.set_visible(on);
    }

    /// The side that types a code finds this device only through its record, and a person who
    /// asks to add a device expects it to be found, so the code on show brings this on.
    pub fn hold_for_pairing(&mut self, now: u64, core: &mut dyn PairCore) {
        if self.is_on() {
            return;
        }
        self.set(true, now, core);
        self.held_for_pairing = true;
    }

    /// Leaves on what a person turned on.
    pub fn release_from_pairing(&mut self, now: u64, core: &mut dyn PairCore) {
        if self.held_for_pairing {
            self.set(false, now, core);
        }
    }

    /// Turns off once the 10 minutes are over. True when it did.
    pub fn expire(&mut self, now: u64, core: &mut dyn PairCore) -> bool {
        if self.until.is_some_and(|until| now >= until) {
            self.set(false, now, core);
            return true;
        }
        false
    }
}

/// Where one pairing stands. This side either shows a code or types the code of a device it
/// chose; `docs/protocol.md` section 5.10 calls those the responder and the initiator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Code(String),
    /// `notice` says why the last try failed.
    Entry { peer: PeerText, notice: Option<Key> },
    Pairing { peer: PeerText, code: String },
    Paired { peer: PeerText },
    Failed { reason: Key },
}

/// What the engine said about pairing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// `id` is set on the device where the code was typed.
    Paired { id: Option<u64>, name: PeerText },
    /// Without an id it can come from any peer on the network, by trying a code.
    Failed { id: Option<u64>, reason: String },
}

impl Event {
    /// The core's `paired` event, with the peer's name falling back to its device id as a
    /// device row's does, so the done title never reads empty.
    pub fn paired(id: Option<u64>, name: &str, device_id: &str) -> Event {
        Event::Paired { id, name: device_name([name], device_id) }
    }
}

/// One pairing, on either side.
#[derive(Clone, Debug, Default)]
pub struct Flow {
    phase: Option<Phase>,
    /// When the code on show runs out.
    code_until: Option<u64>,
    failed_attempts: u32,
    /// The row chosen to type a code for: its key and name.
    target: Option<(u64, PeerText)>,
    running: Option<u64>,
    /// Digits typed so far, fewer than six.
    typed: String,
}

impl Flow {
    pub fn phase(&self) -> Option<&Phase> {
        self.phase.as_ref()
    }

    pub fn is_active(&self) -> bool {
        self.phase.is_some()
    }

    /// Add new device, and Try Again.
    pub fn begin(&mut self, now: u64, core: &mut dyn PairCore, visible: &mut Visible) {
        self.typed.clear();
        self.phase = Some(self.show_code(now, core, visible));
    }

    fn show_code(&mut self, now: u64, core: &mut dyn PairCore, visible: &mut Visible) -> Phase {
        self.end_code(now, core, visible);
        self.failed_attempts = 0;
        let Some(code) = core.show_code() else {
            return Phase::Failed { reason: Key::FailedInternal };
        };
        visible.hold_for_pairing(now, core);
        self.code_until = Some(now.saturating_add(CODE_LIFETIME_MS));
        Phase::Code(code)
    }

    /// Withdraws the code on show, if any.
    fn end_code(&mut self, now: u64, core: &mut dyn PairCore, visible: &mut Visible) {
        if !self.shows_code() {
            return;
        }
        self.code_until = None;
        core.hide_code();
        visible.release_from_pairing(now, core);
    }

    fn code_died(&mut self, reason: Key, now: u64, core: &mut dyn PairCore, visible: &mut Visible) {
        self.end_code(now, core, visible);
        self.phase = Some(Phase::Failed { reason });
    }

    fn shows_code(&self) -> bool {
        matches!(self.phase, Some(Phase::Code(_)))
    }

    /// When the code on show runs out.
    pub fn deadline(&self) -> Option<u64> {
        self.code_until
    }

    /// Ends a code that ran out. True when it did.
    pub fn expire(&mut self, now: u64, core: &mut dyn PairCore, visible: &mut Visible) -> bool {
        if self.shows_code() && self.code_until.is_some_and(|until| now >= until) {
            self.code_died(Key::PairFailedCodeExpired, now, core, visible);
            return true;
        }
        false
    }

    /// A press on a nearby device in the code view, or on an unpaired device's row in the idle
    /// view: this side types that device's code. A person who sees the other device show a code
    /// reaches for its row first, not for Add new device.
    pub fn choose(&mut self, device: &Device, now: u64, core: &mut dyn PairCore,
        visible: &mut Visible) {
        if self.phase.is_some() && !self.shows_code() {
            return;
        }
        self.end_code(now, core, visible);
        self.target = Some((device.key, device.name.clone()));
        self.typed.clear();
        self.phase = Some(Phase::Entry { peer: device.name.clone(), notice: None });
    }

    /// Digits typed or pasted into the boxes. Anything but ASCII digits is left out. A full code
    /// goes once and the boxes empty: a refusal that changes nothing on show, such as a second
    /// unreachable try, must not make every key send a stale code again, each time spending one
    /// of the other side's attempts. True when what shows changed.
    pub fn type_text(&mut self, text: &str, core: &mut dyn PairCore) -> bool {
        if !matches!(self.phase, Some(Phase::Entry { .. })) {
            return false;
        }
        let before = self.typed.clone();
        for digit in text.chars().filter(char::is_ascii_digit) {
            self.typed.push(digit);
            if self.typed.len() == CODE_LENGTH {
                let code = std::mem::take(&mut self.typed);
                self.submit(&code, core);
                return true;
            }
        }
        self.typed != before
    }

    /// Paste: the boxes start again with the digits on the clipboard.
    pub fn paste(&mut self, text: &str, core: &mut dyn PairCore) -> bool {
        if !matches!(self.phase, Some(Phase::Entry { .. })) {
            return false;
        }
        let had = !self.typed.is_empty();
        self.typed.clear();
        self.type_text(text, core) || had
    }

    /// Backspace. True when a digit went.
    pub fn backspace(&mut self) -> bool {
        matches!(self.phase, Some(Phase::Entry { .. })) && self.typed.pop().is_some()
    }

    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// The sixth digit.
    fn submit(&mut self, code: &str, core: &mut dyn PairCore) {
        let (Some(Phase::Entry { peer, .. }), Some((key, _))) = (&self.phase, &self.target) else {
            return;
        };
        let peer = peer.clone();
        match core.pair(code, *key) {
            Some(id) => {
                self.running = Some(id);
                self.phase = Some(Phase::Pairing { peer, code: code.to_owned() });
            }
            None => self.phase = Some(Phase::Entry { peer, notice: Some(Key::FailedConnection) }),
        }
    }

    /// Cancel, Close, or the panel closing. A code must not stay usable with nothing on show.
    pub fn cancel(&mut self, now: u64, core: &mut dyn PairCore, visible: &mut Visible) {
        if self.phase.is_none() {
            return;
        }
        self.end_code(now, core, visible);
        if let Some(running) = self.running.take() {
            core.cancel(running);
        }
        self.target = None;
        self.typed.clear();
        self.phase = None;
    }

    /// The engine's `paired` and `pair_failed`. True when what shows changed.
    pub fn handle(&mut self, event: &Event, now: u64, core: &mut dyn PairCore,
        visible: &mut Visible) -> bool {
        match event {
            Event::Paired { id, name } => {
                let mine = match id {
                    Some(id) => self.running == Some(*id),
                    None => self.shows_code(),
                };
                if !mine {
                    return false;
                }
                if id.is_none() {
                    // The core spent the code, so there is nothing left to hide.
                    self.code_until = None;
                    visible.release_from_pairing(now, core);
                }
                self.running = None;
                self.phase = Some(Phase::Paired { peer: name.clone() });
                true
            }
            Event::Failed { id: Some(id), reason } if self.running == Some(*id) => {
                self.running = None;
                let Some(Phase::Pairing { peer, .. }) = &self.phase else {
                    return false;
                };
                self.phase = Some(Phase::Entry { peer: peer.clone(), notice: Some(reason_key(reason)) });
                true
            }
            Event::Failed { id: None, reason } if self.shows_code() => {
                // Any peer on the network can cause this, so it is no error of this person's.
                // It only spends one of the code's attempts.
                self.failed_attempts += 1;
                let dead = matches!(reason.as_str(), "code_expired" | "code_invalidated");
                if dead || self.failed_attempts >= ATTEMPTS {
                    self.code_died(Key::PairFailedCodeInvalidated, now, core, visible);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    /// What the panel shows, with the visible devices that could be typed for instead. Only the
    /// code view lists them, so a list change elsewhere cannot touch a code being typed.
    pub fn panel(&self, devices: &[Device], language: crate::Language) -> Option<Pair> {
        let digits = |code: &str| -> [u8; CODE_LENGTH] {
            let mut cells = [0u8; CODE_LENGTH];
            for (cell, digit) in cells.iter_mut().zip(code.bytes()) {
                *cell = digit.wrapping_sub(b'0');
            }
            cells
        };
        let phase = match self.phase.as_ref()? {
            Phase::Code(code) => PairPhase::Code { peer: None, code: digits(code) },
            Phase::Entry { peer, notice } => PairPhase::Entry {
                peer: peer.clone(),
                typed: self.typed.bytes().map(|digit| digit - b'0').collect(),
                notice: notice.map(|key| key.text(language).to_owned()),
            },
            Phase::Pairing { peer, code } => PairPhase::Pairing { peer: peer.clone(), code: digits(code) },
            Phase::Paired { peer } => PairPhase::Paired { peer: peer.clone() },
            Phase::Failed { reason } => PairPhase::Failed { reason: reason.text(language).to_owned() },
        };
        let nearby = if self.shows_code() {
            devices.iter().filter(|device| device.status == DeviceStatus::Visible).cloned().collect()
        } else {
            Vec::new()
        };
        Some(Pair { phase, nearby, first_row: 0 })
    }
}

/// A mistyped code fails key confirmation, and `invalid_code` means it was not six digits.
/// Either way the person typed something wrong. The rest come from the failure texts.
pub fn reason_key(reason: &str) -> Key {
    match reason {
        "invalid_code" | "confirmation_failed" => Key::PairFailedInvalidCode,
        "code_expired" => Key::PairFailedCodeExpired,
        "code_invalidated" => Key::PairFailedCodeInvalidated,
        "refused" => Key::PairFailedRefused,
        "cancelled" => Key::PairFailedCancelled,
        other => crate::send::reason_key(Some(other)),
    }
}

/// A paired device as the engine lists it. `name` is raw peer text; `custom_name` is the name
/// a person here gave it, if any.
#[derive(Clone, Copy, Debug)]
pub struct Paired<'a> {
    pub device_id: &'a str,
    pub name: &'a str,
    pub custom_name: Option<&'a str>,
    pub windows: bool,
    pub auto_accept: bool,
}

/// The settings view's rows, in the engine's order, by device id, as macOS lists
/// `osprey_list_peers`. Each is keyed by its advertised id, the device id's first 16 characters,
/// as its device row is. A name made of nothing that draws falls back to the start of the
/// device id, as a device row's does.
pub fn paired_devices<'a>(peers: impl IntoIterator<Item = Paired<'a>>) -> Vec<PairedDevice> {
    peers
        .into_iter()
        .filter_map(|peer| {
            let key = device_key(peer.device_id.get(..16)?)?;
            // A given name that draws nothing falls back to the device's own, as on macOS.
            let given = peer.custom_name.into_iter();
            let name = device_name(given.chain([peer.name]), peer.device_id);
            Some(PairedDevice {
                key,
                name,
                own_name: device_name([peer.name], peer.device_id),
                kind: if peer.windows { DeviceKind::Desktop } else { DeviceKind::Laptop },
                auto_accept: peer.auto_accept,
            })
        })
        .collect()
}

/// The earlier of two deadlines, for the one wake-up the app asks for.
pub fn next_deadline(flow: &Flow, visible: &Visible) -> Option<u64> {
    match (flow.deadline(), visible.deadline()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::DeviceKind;
    use crate::Language;

    #[test]
    fn a_paired_event_with_a_blank_name_names_the_device_by_its_id() {
        let id = "fedcba9876543210".repeat(4);
        let Event::Paired { name, .. } = Event::paired(Some(1), "\u{200B} ", &id) else {
            unreachable!()
        };
        assert_eq!(name.plain(), "fedcba98");
        let Event::Paired { name, .. } = Event::paired(None, "Desk", &id) else {
            unreachable!()
        };
        assert_eq!(name.plain(), "Desk");
    }

    #[derive(Default)]
    struct Fake {
        shown: Vec<String>,
        hidden: usize,
        visible: Vec<bool>,
        pairs: Vec<(String, u64)>,
        cancelled: Vec<u64>,
        unreachable: bool,
        no_code: bool,
    }

    impl PairCore for Fake {
        fn show_code(&mut self) -> Option<String> {
            if self.no_code {
                return None;
            }
            let code = format!("{:06}", 123_456 + self.shown.len());
            self.shown.push(code.clone());
            Some(code)
        }

        fn hide_code(&mut self) {
            self.hidden += 1;
        }

        fn pair(&mut self, code: &str, key: u64) -> Option<u64> {
            if self.unreachable {
                return None;
            }
            self.pairs.push((code.to_owned(), key));
            Some(40 + self.pairs.len() as u64)
        }

        fn cancel(&mut self, id: u64) {
            self.cancelled.push(id);
        }

        fn set_visible(&mut self, on: bool) {
            self.visible.push(on);
        }
    }

    fn device(key: u64, status: DeviceStatus) -> Device {
        Device { key, name: PeerText::new(&format!("Device {key}")), kind: DeviceKind::Laptop, status }
    }

    /// A flow showing a code at time 0, with visible mode held for it.
    fn showing() -> (Flow, Fake, Visible) {
        let (mut flow, mut core, mut visible) = (Flow::default(), Fake::default(), Visible::default());
        flow.begin(0, &mut core, &mut visible);
        (flow, core, visible)
    }

    /// A flow typing the code of device 7.
    fn typing() -> (Flow, Fake, Visible) {
        let (mut flow, mut core, mut visible) = showing();
        flow.choose(&device(7, DeviceStatus::Visible), 10, &mut core, &mut visible);
        (flow, core, visible)
    }

    #[test]
    fn a_code_on_show_holds_visible_mode_and_ends_after_120_s() {
        let (mut flow, mut core, mut visible) = showing();
        assert_eq!(flow.phase(), Some(&Phase::Code("123456".to_owned())));
        assert!(visible.is_on());
        assert_eq!(core.visible, vec![true]);
        assert_eq!(next_deadline(&flow, &visible), Some(CODE_LIFETIME_MS));
        assert!(!flow.expire(CODE_LIFETIME_MS - 1, &mut core, &mut visible));
        assert!(flow.expire(CODE_LIFETIME_MS, &mut core, &mut visible));
        assert_eq!(flow.phase(), Some(&Phase::Failed { reason: Key::PairFailedCodeExpired }));
        assert_eq!(core.hidden, 1);
        assert!(!visible.is_on(), "pairing turned it on, so pairing turns it off");
        assert_eq!(core.visible, vec![true, false]);
        assert_eq!(next_deadline(&flow, &visible), None);
    }

    #[test]
    fn a_code_leaves_on_what_a_person_turned_on() {
        let (mut flow, mut core, mut visible) = (Flow::default(), Fake::default(), Visible::default());
        visible.set(true, 0, &mut core);
        flow.begin(5, &mut core, &mut visible);
        flow.cancel(6, &mut core, &mut visible);
        assert!(visible.is_on());
        assert_eq!(core.visible, vec![true]);
        assert_eq!(visible.deadline(), Some(VISIBLE_LIFETIME_MS), "the person's 10 minutes stand");
    }

    #[test]
    fn visible_mode_ends_after_ten_minutes_and_on_restarts_them() {
        let (mut core, mut visible) = (Fake::default(), Visible::default());
        visible.toggle(1_000, &mut core);
        visible.set(true, 2_000, &mut core);
        assert_eq!(visible.deadline(), Some(2_000 + VISIBLE_LIFETIME_MS));
        assert!(!visible.expire(1_000 + VISIBLE_LIFETIME_MS, &mut core), "the first period is gone");
        assert!(visible.expire(2_000 + VISIBLE_LIFETIME_MS, &mut core));
        assert!(!visible.is_on());
        assert_eq!(core.visible, vec![true, true, false]);
        visible.toggle(0, &mut core);
        visible.toggle(0, &mut core);
        assert!(!visible.is_on());
    }

    #[test]
    fn no_code_from_the_core_fails_at_once() {
        let (mut flow, mut core, mut visible) = (Flow::default(), Fake::default(), Visible::default());
        core.no_code = true;
        flow.begin(0, &mut core, &mut visible);
        assert_eq!(flow.phase(), Some(&Phase::Failed { reason: Key::FailedInternal }));
        assert!(!visible.is_on());
    }

    #[test]
    fn three_failed_attempts_or_a_dead_code_end_the_code() {
        let (mut flow, mut core, mut visible) = showing();
        let failed = |reason: &str| Event::Failed { id: None, reason: reason.to_owned() };
        assert!(!flow.handle(&failed("confirmation_failed"), 1, &mut core, &mut visible));
        assert!(!flow.handle(&failed("confirmation_failed"), 2, &mut core, &mut visible));
        assert!(matches!(flow.phase(), Some(Phase::Code(_))));
        assert!(flow.handle(&failed("confirmation_failed"), 3, &mut core, &mut visible));
        assert_eq!(flow.phase(), Some(&Phase::Failed { reason: Key::PairFailedCodeInvalidated }));
        assert_eq!(core.hidden, 1);

        let (mut flow, mut core, mut visible) = showing();
        assert!(flow.handle(&failed("code_expired"), 1, &mut core, &mut visible));
        assert_eq!(flow.phase(), Some(&Phase::Failed { reason: Key::PairFailedCodeInvalidated }));

        // Try Again starts a new code with all three attempts.
        flow.begin(4, &mut core, &mut visible);
        assert!(!flow.handle(&failed("confirmation_failed"), 5, &mut core, &mut visible));
        assert!(!flow.handle(&failed("confirmation_failed"), 6, &mut core, &mut visible));
        assert!(matches!(flow.phase(), Some(Phase::Code(_))));
    }

    #[test]
    fn a_failure_with_an_id_that_is_not_mine_changes_nothing() {
        let (mut flow, mut core, mut visible) = showing();
        let other = Event::Failed { id: Some(9), reason: "refused".to_owned() };
        assert!(!flow.handle(&other, 1, &mut core, &mut visible));
        let paired_elsewhere = Event::Paired { id: Some(9), name: PeerText::new("x") };
        assert!(!flow.handle(&paired_elsewhere, 1, &mut core, &mut visible));
        assert!(matches!(flow.phase(), Some(Phase::Code(_))));
        // Nothing on show: nothing counts.
        let mut idle = Flow::default();
        let failed = Event::Failed { id: None, reason: "code_expired".to_owned() };
        assert!(!idle.handle(&failed, 1, &mut core, &mut visible));
        assert!(idle.phase().is_none());
    }

    #[test]
    fn the_code_on_show_paired_ends_in_paired_and_releases_visible_mode() {
        let (mut flow, mut core, mut visible) = showing();
        let paired = Event::Paired { id: None, name: PeerText::new("MacBook Air") };
        assert!(flow.handle(&paired, 1, &mut core, &mut visible));
        assert_eq!(flow.phase(), Some(&Phase::Paired { peer: PeerText::new("MacBook Air") }));
        assert!(!visible.is_on());
        assert_eq!(core.hidden, 0, "the core spent the code already");
        assert_eq!(flow.deadline(), None);
    }

    #[test]
    fn choosing_a_device_withdraws_the_code_and_types_its_code() {
        let (flow, core, visible) = typing();
        assert_eq!(
            flow.phase(),
            Some(&Phase::Entry { peer: PeerText::new("Device 7"), notice: None })
        );
        assert_eq!(core.hidden, 1);
        assert!(!visible.is_on());
        assert_eq!(flow.deadline(), None);
    }

    #[test]
    fn a_full_code_goes_once_and_the_boxes_empty() {
        let (mut flow, mut core, mut visible) = typing();
        assert!(flow.type_text("12a3", &mut core), "letters are left out");
        assert_eq!(flow.typed(), "123");
        assert!(flow.backspace());
        assert!(flow.type_text("3456", &mut core));
        assert_eq!(flow.typed(), "", "the boxes empty");
        assert_eq!(core.pairs, vec![("123456".to_owned(), 7)]);
        assert_eq!(
            flow.phase(),
            Some(&Phase::Pairing { peer: PeerText::new("Device 7"), code: "123456".to_owned() })
        );
        // Typing during pairing does nothing.
        assert!(!flow.type_text("999999", &mut core));
        assert_eq!(core.pairs.len(), 1);

        // A wrong code: back to the boxes with the reason.
        let failed = Event::Failed { id: Some(41), reason: "confirmation_failed".to_owned() };
        assert!(flow.handle(&failed, 20, &mut core, &mut visible));
        assert_eq!(
            flow.phase(),
            Some(&Phase::Entry { peer: PeerText::new("Device 7"), notice: Some(Key::PairFailedInvalidCode) })
        );
        // Then the right one.
        flow.type_text("654321", &mut core);
        let paired = Event::Paired { id: Some(42), name: PeerText::new("Device 7") };
        assert!(flow.handle(&paired, 30, &mut core, &mut visible));
        assert_eq!(flow.phase(), Some(&Phase::Paired { peer: PeerText::new("Device 7") }));
    }

    #[test]
    fn an_unreachable_device_keeps_the_boxes_with_a_notice_and_no_resend() {
        let (mut flow, mut core, _) = typing();
        core.unreachable = true;
        flow.type_text("123456", &mut core);
        assert_eq!(
            flow.phase(),
            Some(&Phase::Entry { peer: PeerText::new("Device 7"), notice: Some(Key::FailedConnection) })
        );
        assert_eq!(flow.typed(), "");
        flow.type_text("1", &mut core);
        assert_eq!(flow.typed(), "1", "one key does not send a stale code");
    }

    #[test]
    fn paste_replaces_the_digits_and_keeps_only_digits() {
        let (mut flow, mut core, _) = typing();
        flow.type_text("98", &mut core);
        assert!(flow.paste("Code: 12 34", &mut core));
        assert_eq!(flow.typed(), "1234");
        assert!(flow.paste("١٢٣", &mut core), "the boxes empty for non-ASCII digits");
        assert_eq!(flow.typed(), "");
        assert!(flow.paste("123 456 789", &mut core));
        assert_eq!(core.pairs, vec![("123456".to_owned(), 7)], "a long paste sends the first six");
    }

    #[test]
    fn cancel_withdraws_the_code_or_stops_the_pairing() {
        let (mut flow, mut core, mut visible) = showing();
        flow.cancel(1, &mut core, &mut visible);
        assert!(flow.phase().is_none());
        assert_eq!(core.hidden, 1);
        assert!(!visible.is_on());

        let (mut flow, mut core, mut visible) = typing();
        flow.type_text("123456", &mut core);
        flow.cancel(20, &mut core, &mut visible);
        assert_eq!(core.cancelled, vec![41]);
        assert!(flow.phase().is_none());
        // The late answer goes nowhere.
        let paired = Event::Paired { id: Some(41), name: PeerText::new("x") };
        assert!(!flow.handle(&paired, 21, &mut core, &mut visible));
        assert!(flow.phase().is_none());
    }

    #[test]
    fn reasons_read_as_on_macos() {
        assert_eq!(reason_key("confirmation_failed"), Key::PairFailedInvalidCode);
        assert_eq!(reason_key("invalid_code"), Key::PairFailedInvalidCode);
        assert_eq!(reason_key("refused"), Key::PairFailedRefused);
        assert_eq!(reason_key("cancelled"), Key::PairFailedCancelled);
        assert_eq!(reason_key("connection"), Key::FailedConnection);
        assert_eq!(reason_key("what"), Key::FailedInternal);
    }

    #[test]
    fn only_the_code_view_lists_visible_devices() {
        let devices = [device(1, DeviceStatus::Paired), device(2, DeviceStatus::Visible)];
        let (flow, _, _) = showing();
        let pair = flow.panel(&devices, Language::En).unwrap();
        assert_eq!(pair.nearby, vec![device(2, DeviceStatus::Visible)]);
        assert_eq!(pair.phase, PairPhase::Code { peer: None, code: [1, 2, 3, 4, 5, 6] });

        let (mut flow, mut core, _) = typing();
        flow.type_text("12", &mut core);
        let pair = flow.panel(&devices, Language::En).unwrap();
        assert!(pair.nearby.is_empty());
        assert_eq!(
            pair.phase,
            PairPhase::Entry { peer: PeerText::new("Device 7"), typed: vec![1, 2], notice: None }
        );
        assert!(Flow::default().panel(&devices, Language::En).is_none());
    }

    #[test]
    fn paired_devices_key_by_the_advertised_id_and_fall_back_on_a_blank_name() {
        let a = format!("0123456789abcdef{}", "0".repeat(48));
        let b = format!("fedcba9876543210{}", "1".repeat(48));
        let rows = paired_devices([
            Paired { device_id: &a, name: "Studio\u{202E}Mac", custom_name: None, windows: false,
                auto_accept: true },
            Paired { device_id: &b, name: " \u{200B} ", custom_name: Some("\u{200B}"), windows: true,
                auto_accept: false },
            Paired { device_id: "short", name: "x", custom_name: None, windows: true,
                auto_accept: false },
        ]);
        assert_eq!(rows.len(), 2, "an id that is not a device id has no row");
        assert_eq!(rows[0].key, 0x0123_4567_89ab_cdef);
        assert_eq!(rows[0].name.plain(), "StudioMac");
        assert_eq!((rows[0].kind, rows[0].auto_accept), (DeviceKind::Laptop, true));
        assert_eq!(rows[1].name.plain(), "fedcba98", "a given name that draws nothing too");
        assert_eq!(rows[0].own_name.plain(), "StudioMac");
        let named = paired_devices([Paired { device_id: &a, name: "Studio",
            custom_name: Some("Office"), windows: false, auto_accept: false }]);
        assert_eq!((named[0].name.plain(), named[0].own_name.plain()), ("Office", "Studio"));
        assert_eq!(rows[1].kind, DeviceKind::Desktop);
    }

    #[test]
    fn choosing_works_only_from_the_code_view_or_idle() {
        let (mut flow, mut core, mut visible) = typing();
        flow.choose(&device(8, DeviceStatus::Visible), 30, &mut core, &mut visible);
        assert_eq!(
            flow.phase(),
            Some(&Phase::Entry { peer: PeerText::new("Device 7"), notice: None })
        );
    }

    #[test]
    fn an_unpaired_row_in_the_idle_view_asks_for_its_code() {
        let (mut flow, mut core, mut visible) = (Flow::default(), Fake::default(), Visible::default());
        flow.choose(&device(9, DeviceStatus::Visible), 5, &mut core, &mut visible);
        assert_eq!(
            flow.phase(),
            Some(&Phase::Entry { peer: PeerText::new("Device 9"), notice: None })
        );
        // No code was on show, so none is withdrawn and visible mode stays as it was.
        assert_eq!(core.hidden, 0);
        assert!(core.visible.is_empty());
        assert!(!visible.is_on());
        assert_eq!(flow.deadline(), None);
        assert!(flow.type_text("654321", &mut core));
        assert_eq!(core.pairs, vec![("654321".to_owned(), 9)]);
    }
}
