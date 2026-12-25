//! One running device: identity, peers, listener, and every transfer in flight.
//!
//! The session is a set of blocking calls and a `Host` trait. An app wants the opposite: start
//! something, then hear about it. `Engine` is that turn, in one place that both apps can use.
//! `osprey-ffi` wraps it for Swift, and it takes `Event`s out as JSON.
//!
//! The core gives each transfer its own `id`, in both directions, because a `transfer_id` will
//! not do: on the sending side the session makes it up inside `send`, and on the receiving side
//! a peer chooses it, so two peers can claim one and answer each other's prompts.
//!
//! Every `Event` goes through one queue to one thread. So a sink sees them in order, a slow one
//! does not hold up a session thread, and `Host` methods never block. `stop` runs that queue
//! out and joins the thread, so nothing reaches the sink afterwards.
//!
//! So a stalled sink must not grow the queue without end. Past `MAX_BACKLOG`, a new Ask is
//! refused as `busy`, and events a panel can do without are dropped. A transfer that has
//! already started still reports, so memory stops growing once those are in.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::identity::{ADVERTISED_ID_LEN, Identity, IdentityError};
use crate::input::InputEvent;
use crate::pairing::{PairingError, PendingCode, initiate};
use crate::send::{self, Manifest, Progress, SendError};
use crate::session::{
    self, Answer, Cancel, Device, Failure, Host, Outcome, Outgoing, PeerInfo, Prompt, Report, Server,
    SharedPeers, State,
};
use crate::store::{JsonPeerStore, Peer, PeerKey, PeerStore, SecretStore, StoreError};
use crate::transport::{self, Connection, Listener, PeerPolicy, TransportError};
use crate::volume;
use crate::wire::{CancelReason, Item, Media, Os, RejectReason, Trust};

/// How long visible mode lasts (FR-7). The app's switch follows its own timer, and this is what
/// holds if that timer is late, for example across a sleep.
pub const VISIBLE_LIFETIME: Duration = Duration::from_secs(600);
/// Most progress events per second is ten. One frame is 64 KiB, so a fast link would otherwise
/// queue thousands of events a second.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// How long `stop` waits for cancelled transfers to report. A transfer stops inside this unless
/// a write is blocked on a stalled peer, and such a thread ends at its own write limit.
pub const STOP_WAIT: Duration = Duration::from_secs(3);
/// How much queued event data makes this device busy. Two Asks of `wire::MAX_ASK_TEXT` fit, so
/// a sink that is merely slow does not refuse anyone.
const MAX_BACKLOG: usize = 8 * 1024 * 1024;
/// What every queued event counts for, on top of the strings it holds, so that a flood of small
/// events also ends at `MAX_BACKLOG`.
const EVENT_WEIGHT: usize = 1024;

const PEER_FILE: &str = "peers.json";
const DEFAULT_LISTEN: &str = "0.0.0.0:0";

/// What `start` needs, in the JSON an app passes. Unknown fields are refused, so a misspelled
/// one fails at once and does not silently fall back to a default.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// 1 to 255 bytes, shown to peers.
    pub name: String,
    /// 1 to 255 bytes, shown to peers.
    pub model: String,
    /// Holds the peer list. Created if missing.
    pub data_dir: PathBuf,
    /// The folder received files go to.
    pub destination: PathBuf,
    /// True when this device can read HEIF.
    #[serde(default)]
    pub heif: bool,
    /// True when the app puts a received image on the clipboard, so peers may send one.
    #[serde(default)]
    pub image: bool,
    /// The address to listen on, for example `127.0.0.1:0`. Any IPv4 address and a free port by
    /// default.
    #[serde(default)]
    pub listen: Option<String>,
}

impl Config {
    pub fn from_json(json: &str) -> Result<Config, EngineError> {
        serde_json::from_str(json).map_err(|_| EngineError::Invalid("malformed config"))
    }
}

/// What to send and where.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendRequest {
    /// A name or an address, which may carry a zone, as in `fe80::1%en0`.
    pub host: String,
    pub port: u16,
    /// The peer's full device id. With it, only that certificate is accepted.
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub paths: Vec<PathBuf>,
    #[serde(default)]
    pub texts: Vec<String>,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub preview_jpeg: Option<String>,
    /// PNG bytes from a clipboard, sent on their own. Base64 in the JSON form.
    #[serde(default, deserialize_with = "image_from_base64")]
    pub image: Option<Vec<u8>>,
}

fn image_from_base64<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error> {
    let text = String::deserialize(deserializer)?;
    crate::base64::decode(&text).map(Some).ok_or_else(|| serde::de::Error::custom("image is not base64"))
}

impl SendRequest {
    pub fn from_json(json: &str) -> Result<SendRequest, EngineError> {
        serde_json::from_str(json).map_err(|_| EngineError::Invalid("malformed send request"))
    }
}

/// The code a person typed, and where to pair.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairRequest {
    pub host: String,
    pub port: u16,
    pub code: String,
    /// The full device id a look-up proved. With it, only that device can pair.
    #[serde(default)]
    pub device_id: Option<String>,
}

impl PairRequest {
    pub fn from_json(json: &str) -> Result<PairRequest, EngineError> {
        serde_json::from_str(json).map_err(|_| EngineError::Invalid("malformed pair request"))
    }
}

/// A device found through DNS-SD, for `Engine::look_up`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookUpRequest {
    pub host: String,
    pub port: u16,
    /// The TXT `id` of the record the host and port came from.
    pub advertised_id: String,
}

impl LookUpRequest {
    pub fn from_json(json: &str) -> Result<LookUpRequest, EngineError> {
        serde_json::from_str(json).map_err(|_| EngineError::Invalid("malformed look-up request"))
    }
}

/// Where to take control of a paired device (section 5.11).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlRequest {
    pub host: String,
    pub port: u16,
    /// The full device id a look-up proved. Only that certificate is accepted.
    pub device_id: String,
}

/// Feeds one control session from any thread. Dropping it ends the session.
#[derive(Debug)]
pub struct Controller {
    events: mpsc::SyncSender<InputEvent>,
}

impl Controller {
    /// Queues one event without waiting. False when the queue is full, as when the link
    /// stalls, or when the session has ended; the event is then dropped.
    pub fn send(&self, event: InputEvent) -> bool {
        self.events.try_send(event).is_ok()
    }
}

/// Takes each input event of a control session on the session's thread, in order, with the
/// session's `id`. It must return quickly: the next frame waits for it.
pub type InputSink = Arc<dyn Fn(u64, InputEvent) + Send + Sync>;

/// Why a call into the engine was refused. Nothing here echoes peer text or a secret.
#[derive(Debug)]
pub enum EngineError {
    /// The caller's input breaks a rule.
    Invalid(&'static str),
    /// A text or link in a send request can never go. Refused before connecting.
    Send(SendError),
    /// No transfer has this id: it ended, or an Ask was already answered.
    UnknownId,
    /// The engine is stopping.
    Stopping,
    Identity(IdentityError),
    Store(StoreError),
    Transport(TransportError),
    Io(io::Error),
    /// No randomness for a pairing code.
    Pairing(PairingError),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Invalid(rule) => write!(f, "{rule}"),
            EngineError::Send(err) => write!(f, "{err}"),
            EngineError::UnknownId => write!(f, "no transfer has this id"),
            EngineError::Stopping => write!(f, "the engine is stopping"),
            EngineError::Identity(err) => write!(f, "{err}"),
            EngineError::Store(err) => write!(f, "{err}"),
            EngineError::Transport(err) => write!(f, "{err}"),
            EngineError::Io(err) => write!(f, "{err}"),
            EngineError::Pairing(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// An Ask, for the panel's Incoming state.
#[derive(Serialize)]
pub struct IncomingAsk {
    pub id: u64,
    pub transfer_id: String,
    /// The fingerprint TLS verified, not a claim of the peer.
    pub device_id: String,
    pub sender_name: String,
    pub trust: Trust,
    pub items: Vec<Item>,
    pub total_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_jpeg: Option<String>,
}

/// How one transfer ended on this device. An `id` that no `ask` introduced is an Ask refused
/// before anyone was asked, and a panel can ignore it.
#[derive(Serialize)]
pub struct Ended {
    pub id: u64,
    /// `send` or `receive`.
    pub direction: &'static str,
    /// `done`, `declined`, `timed_out`, `cancelled` or `failed`.
    pub state: &'static str,
    /// A stable code for the UI's strings, when `state` needs one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// English, for a log. Never peer text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_id: Option<String>,
    /// Final paths of what arrived.
    pub files: Vec<String>,
    pub texts: Vec<String>,
    pub urls: Vec<String>,
    /// The PNG bytes of a received image, which passed `png::check`. The JSON holds only their
    /// count, as `image`, and leaves the field out when there is none: the bytes reach an app
    /// outside the queue's JSON, through `osprey_take_image` on macOS.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "image_len")]
    pub image: Option<Vec<u8>>,
}

fn image_len<S: serde::Serializer>(image: &Option<Vec<u8>>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(image.as_ref().map_or(0, |bytes| bytes.len() as u64))
}

/// Everything an app hears. `to_json` gives the form that crosses the C boundary.
#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Answer with `respond`, before the 60 s limit.
    Ask(IncomingAsk),
    /// A paired device with auto-accept sent this. Data follows and nobody is asked.
    AutoAccepted(IncomingAsk),
    /// At most one per `PROGRESS_INTERVAL`, in both directions. On the receiving side `id` is
    /// the one `Ask` or `AutoAccepted` gave, and it comes only after the accept. A full queue
    /// drops these, and none follows the transfer's `Ended`. A received `current_name` is peer
    /// text, as the sender chose it.
    Progress {
        id: u64,
        bytes_done: u64,
        bytes_total: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        current_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        seconds_left: Option<u64>,
    },
    Ended(Ended),
    /// `id` is set on the device where the code was typed.
    Paired {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        device_id: String,
        name: String,
        os: Os,
        auto_accept: bool,
    },
    /// `id` is set on the device where the code was typed. On the other device, any peer on
    /// the network can cause this, by trying a code.
    PairFailed {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        reason: &'static str,
        detail: String,
    },
    /// What `DiscoverResponse` said, apart from `trust`, which is this device's own record.
    /// `name` and `model` are peer text, as in every event.
    LookedUp {
        id: u64,
        device_id: String,
        name: String,
        model: String,
        os: Os,
        trust: Trust,
        heif: bool,
        accepting: bool,
        /// The peer would take a control session from this device now.
        control: bool,
    },
    LookUpFailed {
        id: u64,
        reason: &'static str,
        detail: String,
    },
    /// A control session began. `direction` `controlled`: a paired device took this device's
    /// keyboard and mouse, its input goes to the input sink, never through events, and `cancel`
    /// with this `id` ends it. `controlling`: the peer accepted this device's `control`, so
    /// capturing may start.
    ControlStarted { id: u64, direction: &'static str, device_id: String },
    /// A control session ended, in either direction: `direction` is `controlling` or
    /// `controlled`. `state` and `reason` are spelled as in `ended`. On the controlled side,
    /// every key and button still down came up through the input sink before this.
    ControlEnded {
        id: u64,
        direction: &'static str,
        state: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        device_id: Option<String>,
    },
}

impl Event {
    /// These types hold no map with non-string keys and no failing `Serialize`, so this does
    /// not fail. Control characters in peer text come out escaped, so the result has no NUL.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"event":"unknown"}"#.to_owned())
    }

    /// About what this event holds in memory, for `MAX_BACKLOG`.
    fn weight(&self) -> usize {
        let item = |item: &Item| {
            let strings = [&item.path, &item.content, &item.preview];
            mem::size_of::<Item>() + strings.into_iter().flatten().map(String::len).sum::<usize>()
        };
        let held = match self {
            Event::Ask(ask) | Event::AutoAccepted(ask) => {
                ask.items.iter().map(item).sum::<usize>() + ask.preview_jpeg.as_ref().map_or(0, String::len)
            }
            Event::Ended(ended) => {
                let strings = [&ended.files, &ended.texts, &ended.urls].into_iter().flatten();
                strings.map(String::len).sum::<usize>() + ended.image.as_ref().map_or(0, Vec::len)
            }
            Event::Progress { .. }
            | Event::Paired { .. }
            | Event::PairFailed { .. }
            | Event::LookedUp { .. }
            | Event::LookUpFailed { .. }
            | Event::ControlStarted { .. }
            | Event::ControlEnded { .. } => 0,
        };
        EVENT_WEIGHT + held
    }
}

/// Where a live transfer can be reached.
struct Transfer {
    cancel: Cancel,
    /// Taken by the first answer.
    answer: Option<Answer>,
    /// The device that controls this one, for a control session it took.
    controlled_by: Option<String>,
}

struct Live {
    next_id: u64,
    transfers: HashMap<u64, Transfer>,
    /// `Report` and `Prompt` number exchanges, and `transfers` is keyed by `id`.
    by_exchange: HashMap<u64, u64>,
    destination: PathBuf,
    visible_until: Option<Instant>,
    code: Option<Arc<PendingCode>>,
    stopping: bool,
    /// The app can post input events now, as macOS allows once Accessibility is granted.
    controllable: bool,
    input: Option<InputSink>,
}

impl Live {
    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

enum Queued {
    Event(Box<Event>, usize),
    Stop,
}

struct Shared {
    device: Device,
    identity: Identity,
    visible_for: Duration,
    peers: Mutex<JsonPeerStore>,
    live: Mutex<Live>,
    changed: Condvar,
    queue: mpsc::Sender<Queued>,
    /// The weight of what is queued or in the sink.
    backlog: Arc<AtomicUsize>,
}

impl Shared {
    fn live(&self) -> MutexGuard<'_, Live> {
        // Plain maps and flags stay valid even if a thread panicked while holding them.
        self.live.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn emit(&self, event: Event) {
        let weight = event.weight();
        self.backlog.fetch_add(weight, Ordering::Relaxed);
        // Fails only once `stop` is done, and then nobody is listening.
        let _ = self.queue.send(Queued::Event(Box::new(event), weight));
    }

    /// True while the sink is too far behind for more than it must hear.
    fn behind(&self) -> bool {
        self.backlog.load(Ordering::Relaxed) >= MAX_BACKLOG
    }

    fn forget(&self, id: u64) {
        self.live().transfers.remove(&id);
        self.changed.notify_all();
    }

    fn register(&self, prompt: &Prompt, answer: Option<Answer>) -> Option<u64> {
        let mut live = self.live();
        if live.stopping {
            drop(live);
            prompt.cancel.request();
            return None;
        }
        let id = live.new_id();
        live.transfers.insert(id, Transfer { cancel: prompt.cancel.clone(), answer, controlled_by: None });
        live.by_exchange.insert(prompt.exchange, id);
        Some(id)
    }
}

fn progress_event(id: u64, progress: Progress<'_>) -> Event {
    Event::Progress {
        id,
        bytes_done: progress.bytes_done,
        bytes_total: progress.bytes_total,
        current_name: progress.current_name.map(str::to_owned),
        seconds_left: progress.seconds_left,
    }
}

fn incoming(id: u64, prompt: Prompt) -> IncomingAsk {
    IncomingAsk {
        id,
        transfer_id: prompt.transfer_id,
        device_id: prompt.device_id,
        sender_name: prompt.sender_name,
        trust: prompt.trust,
        items: prompt.items,
        total_size: prompt.total_size,
        preview_jpeg: prompt.preview_jpeg,
    }
}

impl Host for Shared {
    fn device(&self) -> Device {
        self.device.clone()
    }

    fn visible(&self) -> bool {
        self.live().visible_until.is_some_and(|until| Instant::now() < until)
    }

    fn busy(&self) -> bool {
        self.behind()
    }

    fn peers(&self) -> &Mutex<dyn PeerStore + Send> {
        &self.peers
    }

    fn pending_code(&self) -> Option<Arc<PendingCode>> {
        self.live().code.clone()
    }

    fn destination(&self) -> PathBuf {
        self.live().destination.clone()
    }

    fn prompt(&self, mut prompt: Prompt, answer: Answer) {
        self.name_as_shown(&mut prompt);
        if let Some(id) = self.register(&prompt, Some(answer)) {
            self.emit(Event::Ask(incoming(id, prompt)));
        }
    }

    fn auto_accepted(&self, mut prompt: Prompt) {
        self.name_as_shown(&mut prompt);
        if let Some(id) = self.register(&prompt, None) {
            self.emit(Event::AutoAccepted(incoming(id, prompt)));
        }
    }

    fn ended(&self, report: Report) {
        let Report { exchange, device_id, transfer_id, outcome } = report;
        let (id, tracked) = {
            let mut live = self.live();
            match live.by_exchange.remove(&exchange) {
                Some(id) => (id, true),
                None => (live.new_id(), false),
            }
        };
        // Nobody was asked about an untracked one, and any peer can send those.
        if tracked || !self.behind() {
            self.emit(ended(id, "receive", Some(device_id), transfer_id, outcome));
        }
        // After the event, because `stop` takes an empty map to mean every report is queued.
        if tracked {
            self.forget(id);
        }
    }

    fn can_be_controlled(&self) -> bool {
        let live = self.live();
        live.controllable && live.input.is_some() && !live.stopping
    }

    fn control_started(&self, exchange: u64, device_id: &str, cancel: Cancel) {
        let mut live = self.live();
        if live.stopping {
            drop(live);
            cancel.request();
            return;
        }
        let id = live.new_id();
        live.transfers.insert(id, Transfer { cancel, answer: None, controlled_by: Some(device_id.to_owned()) });
        live.by_exchange.insert(exchange, id);
        drop(live);
        self.emit(Event::ControlStarted { id, direction: "controlled", device_id: device_id.to_owned() });
    }

    fn control_input(&self, exchange: u64, event: InputEvent) {
        let (id, sink) = {
            let live = self.live();
            (live.by_exchange.get(&exchange).copied(), live.input.clone())
        };
        if let (Some(id), Some(sink)) = (id, sink) {
            sink(id, event);
        }
    }

    fn control_ended(&self, exchange: u64, device_id: &str, outcome: &Outcome) {
        let Some(id) = self.live().by_exchange.remove(&exchange) else { return };
        self.emit(control_ended(id, "controlled", Some(device_id.to_owned()), outcome));
        self.forget(id);
    }

    fn progress(&self, exchange: u64, progress: Progress<'_>) {
        if self.behind() {
            return;
        }
        // Missing once `stop` refused to register the Ask, and then nothing is shown.
        let Some(id) = self.live().by_exchange.get(&exchange).copied() else {
            return;
        };
        self.emit(progress_event(id, progress));
    }

    fn pairing_ended(&self, result: Result<Peer, PairingError>) {
        if result.is_ok() {
            self.live().code = None;
        }
        // Any peer on the network can cause a failure, by trying a code, so a full queue drops
        // them, except one for each attempt the code on show counted: the app counts failures
        // to know when the code is used up, and a code allows three attempts.
        let counted = result.is_err()
            && self.live().code.clone().is_some_and(|code| code.report_failure());
        if result.is_ok() || counted || !self.behind() {
            self.emit(pairing_event(None, result));
        }
    }
}

fn pairing_event(id: Option<u64>, result: Result<Peer, PairingError>) -> Event {
    match result {
        Ok(peer) => Event::Paired {
            id,
            device_id: peer.device_id,
            name: peer.name,
            os: peer.os,
            auto_accept: peer.auto_accept,
        },
        Err(err) => Event::PairFailed { id, reason: pairing_reason(&err), detail: err.to_string() },
    }
}

fn pairing_reason(err: &PairingError) -> &'static str {
    match err {
        PairingError::InvalidCode => "invalid_code",
        PairingError::Random => "internal",
        PairingError::CodeExpired => "code_expired",
        PairingError::CodeInvalidated => "code_invalidated",
        PairingError::Refused => "refused",
        PairingError::ConfirmationFailed => "confirmation_failed",
        PairingError::Cancelled(_) => "cancelled",
        PairingError::Protocol(_) => "protocol",
        PairingError::Wire(_) | PairingError::Transport(_) => "connection",
        PairingError::Store(_) => "store",
    }
}

fn reject_reason(reason: RejectReason) -> &'static str {
    match reason {
        RejectReason::Declined => "declined",
        RejectReason::InsufficientStorage => "insufficient_storage",
        RejectReason::NotAllowed => "not_allowed",
        RejectReason::InvalidAsk => "invalid_ask",
        RejectReason::Busy => "busy",
    }
}

fn failure_reason(failure: &Failure) -> &'static str {
    match failure {
        Failure::Connection(_) => "connection",
        Failure::Protocol(_) => "protocol",
        Failure::NotAccepting => "not_accepting",
        Failure::NoImages => "no_images",
        Failure::Refused(reason) => reject_reason(*reason),
        Failure::InvalidAsk(_) => "invalid_ask",
        Failure::AskTooLarge(_) => "ask_too_large",
        Failure::NoRandomness => "internal",
        Failure::Send(_) => "send",
        Failure::Refusal(refusal) => refusal.reason().map_or("receive", reject_reason),
        Failure::Receive(_) => "receive",
        Failure::Store(_) => "store",
        Failure::AckFailed => "ack_failed",
    }
}

fn cancel_reason(reason: CancelReason) -> &'static str {
    match reason {
        CancelReason::User => "user",
        CancelReason::Timeout => "timeout",
        CancelReason::Error => "error",
        CancelReason::Version => "version",
    }
}

fn ended(
    id: u64,
    direction: &'static str,
    device_id: Option<String>,
    transfer_id: Option<String>,
    outcome: Outcome,
) -> Event {
    let mut report = Ended {
        id,
        direction,
        state: outcome.state().as_str(),
        reason: None,
        detail: None,
        device_id,
        transfer_id,
        files: Vec::new(),
        texts: Vec::new(),
        urls: Vec::new(),
        image: None,
    };
    match outcome {
        Outcome::Done { delivered } => {
            // Without Windows' long-form prefix, which only the receiver needs.
            report.files = delivered
                .files
                .iter()
                .map(|path| volume::shown_path(&path.to_string_lossy()))
                .collect();
            report.texts = delivered.texts;
            report.urls = delivered.urls;
            report.image = delivered.image;
        }
        Outcome::Declined | Outcome::TimedOut => {}
        Outcome::Cancelled(reason) => report.reason = Some(cancel_reason(reason)),
        Outcome::Failed(failure) => {
            report.reason = Some(failure_reason(&failure));
            report.detail = Some(failure.to_string());
        }
    }
    Event::Ended(report)
}

fn control_ended(id: u64, direction: &'static str, device_id: Option<String>, outcome: &Outcome) -> Event {
    let (reason, detail) = match outcome {
        Outcome::Cancelled(reason) => (Some(cancel_reason(*reason)), None),
        Outcome::Failed(failure) => (Some(failure_reason(failure)), Some(failure.to_string())),
        _ => (None, None),
    };
    Event::ControlEnded { id, direction, state: outcome.state().as_str(), reason, detail, device_id }
}

fn control_failed(id: u64, device_id: Option<String>, reason: &'static str, detail: String) -> Event {
    Event::ControlEnded {
        id,
        direction: "controlling",
        state: State::Failed.as_str(),
        reason: Some(reason),
        detail: Some(detail),
        device_id,
    }
}

fn run_control(
    shared: &Shared,
    id: u64,
    request: &ControlRequest,
    events: &mpsc::Receiver<InputEvent>,
    cancel: &Cancel,
) -> Event {
    let policy = PeerPolicy::Pinned(request.device_id.clone());
    let mut conn = match dial(&shared.identity, &request.host, request.port, &policy, cancel) {
        Ok(conn) => conn,
        Err(_) if cancel.is_requested() => {
            return control_ended(id, "controlling", None, &Outcome::Cancelled(CancelReason::User));
        }
        Err(err) => return control_failed(id, None, dial_reason(&err), err.to_string()),
    };
    let device_id = conn.peer_fingerprint().to_owned();
    let outcome = match checked_discover(&mut conn, cancel) {
        Ok(peer) => {
            // The watch would end a session at its first read after a cancel, and this one
            // looks at `cancel` itself between writes.
            conn.watch_cancel(None);
            let mut accepted = || {
                shared.emit(Event::ControlStarted { id, direction: "controlling", device_id: device_id.clone() });
            };
            session::control(&mut conn, &peer, events, cancel, &mut accepted)
        }
        Err(outcome) => outcome,
    };
    control_ended(id, "controlling", Some(device_id), &outcome)
}

fn failed(id: u64, device_id: Option<String>, reason: &'static str, detail: String) -> Event {
    Event::Ended(Ended {
        id,
        direction: "send",
        state: State::Failed.as_str(),
        reason: Some(reason),
        detail: Some(detail),
        device_id,
        transfer_id: None,
        files: Vec::new(),
        texts: Vec::new(),
        urls: Vec::new(),
        image: None,
    })
}

fn dial_reason(err: &TransportError) -> &'static str {
    match err {
        TransportError::Tls(_) => "tls",
        _ => "connection",
    }
}

fn dial_failed(id: u64, err: &TransportError) -> Event {
    failed(id, None, dial_reason(err), err.to_string())
}

/// How long a TCP connect may take while another address waits behind it. A working peer on
/// the same network answers in milliseconds, and the first SYN goes again after the initial
/// retransmission timeout of about 1 s on macOS and Windows, so 2 s survives one lost SYN. An
/// address that drops the SYN, such as a link-local IPv6 one the peer does not listen on, then
/// costs 2 s and not the whole `HANDSHAKE_TIMEOUT`.
const SPARE_CONNECT_LIMIT: Duration = Duration::from_secs(2);

/// Tries each address a name resolves to, IPv4 first, since both apps listen on IPv4 only.
/// `getaddrinfo` has its own limit, and every address but the last gets `SPARE_CONNECT_LIMIT`
/// for its TCP connect, so this ends, but a cancel can wait for the address being tried.
fn dial(
    identity: &Identity,
    host: &str,
    port: u16,
    policy: &PeerPolicy,
    cancel: &Cancel,
) -> Result<Connection, TransportError> {
    let addrs = dial_order((host, port).to_socket_addrs()?);
    try_each(&addrs, cancel, |addr, tcp_limit| {
        transport::connect_within(addr, identity, policy.clone(), tcp_limit)
    })
}

/// IPv4 addresses before IPv6 ones, each family in the resolver's order.
fn dial_order(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let (mut order, v6): (Vec<_>, Vec<_>) = addrs.into_iter().partition(SocketAddr::is_ipv4);
    order.extend(v6);
    order
}

/// Calls `connect` on each address in turn with its TCP connect limit, until one works.
fn try_each<T>(
    addrs: &[SocketAddr],
    cancel: &Cancel,
    mut connect: impl FnMut(SocketAddr, Duration) -> Result<T, TransportError>,
) -> Result<T, TransportError> {
    let mut last = TransportError::Io(io::ErrorKind::NotFound.into());
    for (index, &addr) in addrs.iter().enumerate() {
        if cancel.is_requested() {
            break;
        }
        let tcp_limit =
            if index + 1 < addrs.len() { SPARE_CONNECT_LIMIT } else { transport::HANDSHAKE_TIMEOUT };
        match connect(addr, tcp_limit) {
            Ok(conn) => return Ok(conn),
            Err(err) => last = err,
        }
    }
    Err(last)
}

/// Moves the image out of `request`, so its bytes are never copied.
fn build_manifest(request: &mut SendRequest) -> Result<Manifest, SendError> {
    let mut manifest =
        if request.paths.is_empty() { Manifest::default() } else { send::expand(&request.paths)? };
    for text in &request.texts {
        manifest.add_text(text.clone())?;
    }
    for url in &request.urls {
        manifest.add_url(url.clone())?;
    }
    if let Some(image) = request.image.take() {
        manifest.add_image(image)?;
    }
    Ok(manifest)
}

/// `discover` and `connect` take no `Cancel` of their own. A connection under watch stops
/// `discover`, and this looks once more before the next step.
fn checked_discover(conn: &mut Connection, cancel: &Cancel) -> Result<PeerInfo, Outcome> {
    conn.watch_cancel(Some(cancel.clone()));
    let peer = session::discover(conn)?;
    if cancel.is_requested() {
        return Err(Outcome::Cancelled(CancelReason::User));
    }
    Ok(peer)
}

fn run_send(shared: &Shared, id: u64, mut request: SendRequest, cancel: &Cancel) -> Event {
    #[cfg(test)]
    assert_ne!(request.host, tests::PANIC_HOST);

    let policy = request.device_id.clone().map_or(PeerPolicy::AnyValid, PeerPolicy::Pinned);
    let mut conn = match dial(&shared.identity, &request.host, request.port, &policy, cancel) {
        Ok(conn) => conn,
        Err(_) if cancel.is_requested() => {
            return ended(id, "send", None, None, Outcome::Cancelled(CancelReason::User));
        }
        Err(err) => return dial_failed(id, &err),
    };
    let device_id = conn.peer_fingerprint().to_owned();
    let finish = |outcome| ended(id, "send", Some(device_id.clone()), None, outcome);

    let peer = match checked_discover(&mut conn, cancel) {
        Ok(peer) => peer,
        Err(outcome) => return finish(outcome),
    };
    if !peer.accepting {
        return finish(Failure::NotAccepting.into());
    }
    let manifest = match build_manifest(&mut request) {
        Ok(manifest) => manifest,
        Err(err) => return finish(Failure::Send(err).into()),
    };
    let outgoing = Outgoing {
        sender_name: shared.device.name.clone(),
        manifest,
        preview_jpeg: request.preview_jpeg,
    };
    let mut last_progress: Option<Instant> = None;
    let mut on_progress = |progress: Progress<'_>| {
        let now = Instant::now();
        if last_progress.is_some_and(|last| now.duration_since(last) < PROGRESS_INTERVAL) {
            return;
        }
        if shared.behind() {
            return;
        }
        last_progress = Some(now);
        shared.emit(progress_event(id, progress));
    };
    finish(session::send(&mut conn, &peer, outgoing, cancel, &mut on_progress))
}

fn pair_with(
    shared: &Shared,
    request: &PairRequest,
    cancel: &Cancel,
) -> Result<Peer, PairingError> {
    let policy = request.device_id.clone().map_or(PeerPolicy::AnyValid, PeerPolicy::Pinned);
    let mut conn = dial(&shared.identity, &request.host, request.port, &policy, cancel)?;
    let peer = checked_discover(&mut conn, cancel).map_err(|outcome| match outcome {
        Outcome::Cancelled(reason) => PairingError::Cancelled(reason),
        Outcome::Failed(Failure::Connection(err)) => PairingError::Wire(err),
        _ => PairingError::Refused,
    })?;
    let mut peers = SharedPeers(&shared.peers);
    initiate(&mut conn, shared.device.local(), peer.claim(), &request.code, &mut peers)
}

fn run_pair(shared: &Shared, id: u64, request: &PairRequest, cancel: &Cancel) -> Event {
    let result = pair_with(shared, request, cancel);
    // A local cancel surfaces as a failed read, which would look like a lost connection.
    if result.is_err() && cancel.is_requested() {
        return pairing_event(Some(id), Err(PairingError::Cancelled(CancelReason::User)));
    }
    pairing_event(Some(id), result)
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_device_id(text: &str) -> bool {
    text.len() == 64 && is_lower_hex(text)
}

/// A store that cannot be read pins nobody.
fn local_trust(shared: &Shared, device_id: &str) -> Trust {
    match held(&shared.peers).get(device_id) {
        Ok(Some(_)) => Trust::Paired,
        _ => Trust::Unpaired,
    }
}

/// The name a person on this device gave a paired peer, if any. Takes and drops the peer lock.
fn custom_name(shared: &Shared, device_id: &str) -> Option<String> {
    held(&shared.peers).get(device_id).ok().flatten().and_then(|peer| peer.custom_name)
}

impl Shared {
    /// A paired sender shows under the name a person here gave it. The session checked trust
    /// against the store, so only a paired one has a record to name it.
    fn name_as_shown(&self, prompt: &mut Prompt) {
        if prompt.trust == Trust::Paired
            && let Some(name) = custom_name(self, &prompt.device_id)
        {
            prompt.sender_name = name;
        }
    }
}

/// A TXT record proves nothing, so the certificate must match the id it advertised. The
/// connection ends with this function, which a receiver treats as a sender that only looked.
fn run_look_up(shared: &Shared, id: u64, request: &LookUpRequest, cancel: &Cancel) -> Event {
    #[cfg(test)]
    assert_ne!(request.host, tests::PANIC_HOST);

    let failed = |reason, detail| Event::LookUpFailed { id, reason, detail };
    let policy = PeerPolicy::AnyValid;
    let mut conn = match dial(&shared.identity, &request.host, request.port, &policy, cancel) {
        Ok(conn) => conn,
        Err(_) if cancel.is_requested() => return failed("cancelled", String::new()),
        Err(err) => return failed(dial_reason(&err), err.to_string()),
    };
    let device_id = conn.peer_fingerprint().to_owned();
    if !device_id.starts_with(&request.advertised_id) {
        return failed("identity", "the certificate does not match the advertised id".to_owned());
    }
    match checked_discover(&mut conn, cancel) {
        Ok(peer) => Event::LookedUp {
            id,
            // `DiscoverResponse.trust` is what the peer thinks of this device, and it can claim
            // anything, so what this device thinks of the peer comes from its own store.
            trust: local_trust(shared, &device_id),
            // A paired peer shows under the name a person here gave it.
            name: custom_name(shared, &device_id).unwrap_or(peer.name),
            device_id,
            model: peer.model,
            os: peer.os,
            heif: peer.media.heif,
            accepting: peer.accepting,
            control: peer.control,
        },
        // A local cancel surfaces as a failed read, which would look like a lost connection.
        Err(_) if cancel.is_requested() => failed("cancelled", String::new()),
        Err(Outcome::Cancelled(CancelReason::Version)) => failed("version", String::new()),
        Err(Outcome::Cancelled(_)) => failed("cancelled", String::new()),
        Err(Outcome::Failed(failure)) => failed(failure_reason(&failure), failure.to_string()),
        Err(_) => failed("protocol", String::new()),
    }
}

/// Started by `Engine::start`, and stopped by `stop` or a drop.
pub struct Engine {
    shared: Arc<Shared>,
    server: Mutex<Option<Server>>,
    port: u16,
    dispatcher: Mutex<Option<JoinHandle<()>>>,
    dispatcher_id: ThreadId,
}

impl Engine {
    /// Reads or creates the identity through `secrets`, opens the peer list and starts
    /// listening. `sink` runs on one thread, in order, until `stop`. An event can arrive before
    /// this returns. `secrets` is only used during this call.
    pub fn start(
        config: Config,
        secrets: &mut dyn SecretStore,
        sink: impl FnMut(Event) + Send + 'static,
    ) -> Result<Engine, EngineError> {
        Engine::start_within(VISIBLE_LIFETIME, config, secrets, sink)
    }

    fn start_within(
        visible_for: Duration,
        config: Config,
        secrets: &mut dyn SecretStore,
        mut sink: impl FnMut(Event) + Send + 'static,
    ) -> Result<Engine, EngineError> {
        if !session::name_in_range(&config.name) || !session::name_in_range(&config.model) {
            return Err(EngineError::Invalid("name or model is out of range"));
        }
        let listen = config.listen.as_deref().unwrap_or(DEFAULT_LISTEN);
        let listen: SocketAddr = listen.parse().map_err(|_| EngineError::Invalid("listen is not an address"))?;

        let identity = Identity::load_or_create(secrets).map_err(EngineError::Identity)?;
        fs::create_dir_all(&config.data_dir).map_err(EngineError::Io)?;
        let peer_key = PeerKey::load_or_create(secrets).map_err(EngineError::Store)?;
        let peers = JsonPeerStore::open(config.data_dir.join(PEER_FILE), peer_key).map_err(EngineError::Store)?;
        let listener = Listener::bind(listen, &identity).map_err(EngineError::Transport)?;
        let port = listener.local_addr().map_err(EngineError::Io)?.port();

        let (queue, queued) = mpsc::channel();
        let backlog = Arc::new(AtomicUsize::new(0));
        let delivered = Arc::clone(&backlog);
        let dispatcher = thread::Builder::new()
            .name("osprey-events".to_owned())
            .spawn(move || {
                while let Ok(Queued::Event(event, weight)) = queued.recv() {
                    sink(*event);
                    delivered.fetch_sub(weight, Ordering::Relaxed);
                }
            })
            .map_err(EngineError::Io)?;
        let dispatcher_id = dispatcher.thread().id();

        let device = Device {
            device_id: identity.device_id().to_owned(),
            name: config.name,
            model: config.model,
            os: if cfg!(windows) { Os::Windows } else { Os::Macos },
            media: Media { heif: config.heif, image: config.image },
        };
        let shared = Arc::new(Shared {
            device,
            identity,
            visible_for,
            peers: Mutex::new(peers),
            live: Mutex::new(Live {
                next_id: 0,
                transfers: HashMap::new(),
                by_exchange: HashMap::new(),
                destination: config.destination,
                visible_until: None,
                code: None,
                stopping: false,
                controllable: false,
                input: None,
            }),
            changed: Condvar::new(),
            queue,
            backlog,
        });
        let engine = Engine {
            shared,
            server: Mutex::new(None),
            port,
            dispatcher: Mutex::new(Some(dispatcher)),
            dispatcher_id,
        };
        let host = Arc::clone(&engine.shared) as Arc<dyn Host>;
        let server = Server::start(listener, host).map_err(EngineError::Transport)?;
        *held(&engine.server) = Some(server);
        Ok(engine)
    }

    /// The listening port, for the DNS-SD record.
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn device_id(&self) -> &str {
        self.shared.identity.device_id()
    }

    /// The `id` value of the DNS-SD record.
    pub fn advertised_id(&self) -> &str {
        self.shared.identity.advertised_id()
    }

    /// True on the thread that runs the sink, where `stop` could only wait for itself.
    pub fn on_event_thread(&self) -> bool {
        thread::current().id() == self.dispatcher_id
    }

    /// Turns visible mode on for `VISIBLE_LIFETIME`, or off at once. Asks already on show stay.
    pub fn set_visible(&self, on: bool) {
        self.shared.live().visible_until = on.then(|| Instant::now() + self.shared.visible_for);
    }

    fn spawn_worker(
        &self,
        name: &str,
        work: impl FnOnce(&Shared, u64, &Cancel) -> Event + Send + 'static,
        on_panic: impl FnOnce(u64) -> Event + Send + 'static,
    ) -> Result<u64, EngineError> {
        let cancel = Cancel::new();
        let id = {
            let mut live = self.shared.live();
            if live.stopping {
                return Err(EngineError::Stopping);
            }
            let id = live.new_id();
            live.transfers.insert(id, Transfer { cancel: cancel.clone(), answer: None, controlled_by: None });
            id
        };
        let shared = Arc::clone(&self.shared);
        let spawned = thread::Builder::new().name(name.to_owned()).spawn(move || {
            // Without this a bug here would leave a transfer that never reports, with a panel
            // stuck on it and `stop` waiting out its limit.
            let result = panic::catch_unwind(AssertUnwindSafe(|| work(&shared, id, &cancel)));
            shared.emit(result.unwrap_or_else(|_| on_panic(id)));
            shared.forget(id);
        });
        match spawned {
            Ok(_) => Ok(id),
            Err(err) => {
                self.shared.forget(id);
                Err(EngineError::Io(err))
            }
        }
    }

    /// Sends on its own thread, and returns the transfer's `id`. Its events can arrive before
    /// this returns. A failure past this point arrives as `ended`, never here.
    pub fn send(&self, request: SendRequest) -> Result<u64, EngineError> {
        let others = !(request.paths.is_empty() && request.texts.is_empty() && request.urls.is_empty());
        if !others && request.image.is_none() {
            return Err(EngineError::Invalid("nothing to send"));
        }
        if request.device_id.as_deref().is_some_and(|id| !is_device_id(id)) {
            return Err(EngineError::Invalid("device_id is not a device id"));
        }
        send::check_inline(&request.texts, &request.urls).map_err(EngineError::Send)?;
        if let Some(image) = &request.image {
            send::check_image(image, !others).map_err(EngineError::Send)?;
        }
        self.spawn_worker(
            "osprey-send",
            move |shared, id, cancel| run_send(shared, id, request, cancel),
            |id| failed(id, None, "internal", "the send thread panicked".to_owned()),
        )
    }

    /// Answers an `ask`. Works once per Ask.
    pub fn respond(&self, id: u64, accept: bool) -> Result<(), EngineError> {
        let answer = self.shared.live().transfers.get_mut(&id).and_then(|transfer| transfer.answer.take());
        let answer = answer.ok_or(EngineError::UnknownId)?;
        if accept {
            answer.accept();
        } else {
            answer.decline();
        }
        Ok(())
    }

    /// Stops a transfer or a `pair`, in either direction. The ending arrives as an event. A
    /// transfer whose `Complete` went out still ends `done`. While `send` or `pair` is
    /// connecting, the request waits for that to end.
    pub fn cancel(&self, id: u64) -> Result<(), EngineError> {
        let live = self.shared.live();
        live.transfers.get(&id).ok_or(EngineError::UnknownId)?.cancel.request();
        Ok(())
    }

    /// Runs the typing side of pairing on its own thread, and returns its `id` for `cancel`.
    /// The result arrives as `paired` or `pair_failed`.
    pub fn pair(&self, request: PairRequest) -> Result<u64, EngineError> {
        if request.device_id.as_deref().is_some_and(|id| !is_device_id(id)) {
            return Err(EngineError::Invalid("device_id is not a device id"));
        }
        self.spawn_worker(
            "osprey-pair",
            move |shared, id, cancel| run_pair(shared, id, &request, cancel),
            |id| Event::PairFailed {
                id: Some(id),
                reason: "internal",
                detail: "the pairing thread panicked".to_owned(),
            },
        )
    }

    /// Asks a device found through DNS-SD who it is, on its own thread, and returns an `id` for
    /// `cancel`. Nothing reaches the peer's user. The result arrives as `looked_up` or
    /// `look_up_failed`.
    pub fn look_up(&self, request: LookUpRequest) -> Result<u64, EngineError> {
        if request.advertised_id.len() != ADVERTISED_ID_LEN || !is_lower_hex(&request.advertised_id) {
            return Err(EngineError::Invalid("advertised_id is not an advertised id"));
        }
        self.spawn_worker(
            "osprey-look-up",
            move |shared, id, cancel| run_look_up(shared, id, &request, cancel),
            |id| Event::LookUpFailed {
                id,
                reason: "internal",
                detail: "the look-up thread panicked".to_owned(),
            },
        )
    }

    /// Takes control of a paired device's keyboard and mouse, on its own thread, and returns
    /// the session's `id` for `cancel` and the `Controller` to feed it. The session ends when
    /// the controller is dropped, on `cancel`, or from the other side, and then reports as
    /// `control_ended`. A device that does not allow it ends `failed` with `not_allowed`.
    pub fn control(&self, request: ControlRequest) -> Result<(u64, Controller), EngineError> {
        if !is_device_id(&request.device_id) {
            return Err(EngineError::Invalid("device_id is not a device id"));
        }
        let (events, queued) = mpsc::sync_channel(session::CONTROL_QUEUE);
        let id = self.spawn_worker(
            "osprey-control",
            move |shared, id, cancel| run_control(shared, id, &request, &queued, cancel),
            |id| control_failed(id, None, "internal", "the control thread panicked".to_owned()),
        )?;
        Ok((id, Controller { events }))
    }

    /// Says whether this device can be controlled now, as when Accessibility is granted on
    /// macOS. Off at start. Each peer also needs `set_allow_control`. Turning it off does not
    /// end a running session; `cancel` does.
    pub fn set_controllable(&self, on: bool) {
        self.shared.live().controllable = on;
    }

    /// Where the input of control sessions goes. Without one, nobody can control this device.
    pub fn set_input_sink(&self, sink: Option<InputSink>) {
        self.shared.live().input = sink;
    }

    /// Lets a paired device control this one's keyboard and mouse (section 5.11), or stops
    /// letting it. Read at each `Discover` and `ControlStart`; a running session goes on.
    /// Turning it off also ends the device's running control sessions, as a removal does.
    pub fn set_allow_control(&self, device_id: &str, on: bool) -> Result<(), EngineError> {
        {
            let mut peers = held(&self.shared.peers);
            let mut peer = peers.get(device_id).map_err(EngineError::Store)?.ok_or(EngineError::UnknownId)?;
            peer.allow_control = on;
            peers.put(peer).map_err(EngineError::Store)?;
        }
        if !on {
            self.end_control_by(device_id);
        }
        Ok(())
    }

    /// Cancels every control session `device_id` runs on this device. Each reports its
    /// `control_ended`.
    fn end_control_by(&self, device_id: &str) {
        let live = self.shared.live();
        for transfer in live.transfers.values() {
            if transfer.controlled_by.as_deref() == Some(device_id) {
                transfer.cancel.request();
            }
        }
    }

    /// Issues a new code to show, replacing any other. Peers can use it until it expires, it is
    /// spent, or `hide_code` runs.
    pub fn show_code(&self) -> Result<String, EngineError> {
        let code = PendingCode::issue().map_err(EngineError::Pairing)?;
        let digits = code.code().to_owned();
        self.shared.live().code = Some(Arc::new(code));
        Ok(digits)
    }

    pub fn hide_code(&self) {
        self.shared.live().code = None;
    }

    /// Every paired device, ordered by device id.
    pub fn peers(&self) -> Result<Vec<Peer>, EngineError> {
        held(&self.shared.peers).list().map_err(EngineError::Store)
    }

    /// `peers` in the JSON an app reads.
    pub fn peers_json(&self) -> Result<String, EngineError> {
        // A list of plain fields, which has no failing `Serialize`.
        Ok(serde_json::to_string(&self.peers()?).unwrap_or_else(|_| "[]".to_owned()))
    }

    /// Removes a pairing, so the peer counts as a stranger from its next Ask on. The other side
    /// keeps its own record. Removing a device that is not paired does nothing. A removal ends
    /// the device's running control sessions.
    pub fn forget_peer(&self, device_id: &str) -> Result<(), EngineError> {
        held(&self.shared.peers).remove(device_id).map_err(EngineError::Store)?;
        self.end_control_by(device_id);
        Ok(())
    }

    /// Names a paired device on this device only, in place of the name it sends; `None`, or a
    /// name of only spaces, gives it its own name back. From then on its `looked_up` and its
    /// Asks carry this name, and `list_peers` has it as `custom_name`. It never reaches the
    /// peer. A name with a control character, nothing that draws, or more than the 255 bytes a
    /// device name may have is refused.
    pub fn set_peer_name(&self, device_id: &str, name: Option<&str>) -> Result<(), EngineError> {
        let name = name.map(str::trim).filter(|name| !name.is_empty());
        if let Some(name) = name {
            if name.chars().any(char::is_control) {
                return Err(EngineError::Invalid("name has a control character"));
            }
            if name.chars().all(|c| c.is_whitespace() || crate::paths::is_format_char(c)) {
                return Err(EngineError::Invalid("name has nothing that draws"));
            }
            if !session::name_in_range(name) {
                return Err(EngineError::Invalid("name is too long"));
            }
        }
        let mut peers = held(&self.shared.peers);
        let mut peer = peers.get(device_id).map_err(EngineError::Store)?.ok_or(EngineError::UnknownId)?;
        peer.custom_name = name.map(str::to_owned);
        peers.put(peer).map_err(EngineError::Store)
    }

    /// Sets auto-accept for a paired device (FR-8). The session reads it at each Ask.
    pub fn set_auto_accept(&self, device_id: &str, on: bool) -> Result<(), EngineError> {
        let mut peers = held(&self.shared.peers);
        let mut peer = peers.get(device_id).map_err(EngineError::Store)?.ok_or(EngineError::UnknownId)?;
        peer.auto_accept = on;
        peers.put(peer).map_err(EngineError::Store)
    }

    /// The folder for Asks from now on. A transfer that passed its Ask stays where it was going.
    pub fn set_destination(&self, destination: PathBuf) -> Result<(), EngineError> {
        if destination.as_os_str().is_empty() {
            return Err(EngineError::Invalid("destination is empty"));
        }
        self.shared.live().destination = destination;
        Ok(())
    }

    /// Stops listening, cancels what is running, gives it `STOP_WAIT` to report and to remove
    /// its temp folders, and delivers what is queued. Nothing reaches the sink after this. Do not call this from the sink:
    /// `on_event_thread` says when that is the case, and there it would skip that last step.
    /// Dropping the engine does the same. This takes a shared reference, so a caller from C
    /// can leave the callback thread its own references until that thread ends.
    pub fn stop(&self) {
        // Only the first call finds the dispatcher. Another call returns at once, even while
        // the first is still delivering, so one caller must stay to see `stop` finish.
        let Some(dispatcher) = held(&self.dispatcher).take() else { return };

        let mut live = self.shared.live();
        live.stopping = true;
        live.visible_until = None;
        live.code = None;
        for transfer in live.transfers.values_mut() {
            transfer.answer = None;
            transfer.cancel.request();
        }
        drop(live);

        // A peer mid-handshake can still reach `prompt`, which sees `stopping`.
        let server = held(&self.server).take();
        let lingering = server.as_ref().map(Server::lingering);
        drop(server);

        let deadline = Instant::now() + STOP_WAIT;
        let mut live = self.shared.live();
        while !live.transfers.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            live = match self.shared.changed.wait_timeout(live, left) {
                Ok((live, _)) => live,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        drop(live);
        // A reported receive still drains and removes its temp folder, and the app's process
        // ends once this returns. Thousands of files can outlast the deadline (a known limit).
        if let Some(lingering) = lingering {
            lingering.wait_until(deadline);
        }

        let _ = self.shared.queue.send(Queued::Stop);
        if !self.on_event_thread() {
            let _ = dispatcher.join();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An `Option` stays valid even if a thread panicked while holding it.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine").field("port", &self.port).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::env;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{Value, json};

    use super::*;
    use crate::png;
    use crate::session::discover;
    use crate::store::MemorySecretStore;
    use crate::wire::{self, Message};

    /// `run_send` panics on this host, so a test can reach the worker's panic path.
    pub(super) const PANIC_HOST: &str = "panic.invalid";

    const WAIT: Duration = Duration::from_secs(20);
    const TRANSFER_ID: &str = "11111111-2222-4333-8444-555555555555";

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let path = env::temp_dir().join(format!("osprey-engine-{}-{test}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("scratch");
            Scratch(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// One device. Tests read its events as JSON, which is the contract with the apps.
    struct Node {
        engine: Option<Engine>,
        events: mpsc::Receiver<Value>,
        /// Events `wait` passed over, oldest first.
        seen: Cell<Vec<Value>>,
        destination: PathBuf,
        secrets: MemorySecretStore,
    }

    fn config(scratch: &Scratch, name: &str) -> Config {
        Config {
            name: name.to_owned(),
            model: "Test".to_owned(),
            data_dir: scratch.0.join(name).join("data"),
            destination: scratch.0.join(name).join("destination"),
            heif: false,
            image: true,
            listen: Some("127.0.0.1:0".to_owned()),
        }
    }

    fn node(scratch: &Scratch, name: &str) -> Node {
        node_within(scratch, name, VISIBLE_LIFETIME, MemorySecretStore::default())
    }

    fn node_within(
        scratch: &Scratch,
        name: &str,
        visible_for: Duration,
        secrets: MemorySecretStore,
    ) -> Node {
        node_from(config(scratch, name), visible_for, secrets)
    }

    fn node_from(config: Config, visible_for: Duration, mut secrets: MemorySecretStore) -> Node {
        fs::create_dir_all(&config.destination).expect("destination");
        let destination = config.destination.clone();
        let (tx, events) = mpsc::channel();
        let sink = move |event: Event| {
            let parsed = serde_json::from_str(&event.to_json()).expect("an event is JSON");
            let _ = tx.send(parsed);
        };
        let engine = Engine::start_within(visible_for, config, &mut secrets, sink).expect("start");
        Node { engine: Some(engine), events, seen: Cell::default(), destination, secrets }
    }

    impl Node {
        fn engine(&self) -> &Engine {
            self.engine.as_ref().expect("running")
        }

        fn wait_for(&self, matches: impl Fn(&Value) -> bool) -> Value {
            let deadline = Instant::now() + WAIT;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let event = self.events.recv_timeout(left).expect("the event arrives in time");
                if matches(&event) {
                    return event;
                }
                let mut seen = self.seen.take();
                seen.push(event);
                self.seen.set(seen);
            }
        }

        fn wait(&self, name: &str) -> Value {
            self.wait_for(|event| event["event"] == name)
        }

        fn ended(&self, id: u64) -> Value {
            self.wait_for(|event| event["event"] == "ended" && event["id"] == id)
        }

        fn request(&self, path: &Path) -> SendRequest {
            SendRequest {
                host: "127.0.0.1".to_owned(),
                port: self.engine().port(),
                device_id: None,
                paths: vec![path.to_owned()],
                texts: Vec::new(),
                urls: Vec::new(),
                preview_jpeg: None,
                image: None,
            }
        }

        fn pair_request(&self, code: &str) -> PairRequest {
            PairRequest {
                host: "127.0.0.1".to_owned(),
                port: self.engine().port(),
                code: code.to_owned(),
                device_id: None,
            }
        }

        fn assert_silent(&self) {
            assert!(self.events.try_recv().is_err(), "an unexpected event");
        }
    }

    fn id_of(event: &Value) -> u64 {
        event["id"].as_u64().expect("an id")
    }

    fn file(scratch: &Scratch, name: &str, len: usize) -> PathBuf {
        let path = scratch.0.join(name);
        fs::write(&path, vec![0x5a; len]).expect("file");
        path
    }

    /// A node whose sink waits for `gate` to close before it takes each event.
    fn stalled_node(scratch: &Scratch, name: &str) -> (Node, mpsc::Sender<()>) {
        let config = config(scratch, name);
        fs::create_dir_all(&config.destination).expect("destination");
        let destination = config.destination.clone();
        let (tx, events) = mpsc::channel();
        let (gate, wait) = mpsc::channel::<()>();
        let sink = move |event: Event| {
            let _ = wait.recv();
            let parsed = serde_json::from_str(&event.to_json()).expect("an event is JSON");
            let _ = tx.send(parsed);
        };
        let mut secrets = MemorySecretStore::default();
        let engine = Engine::start_within(VISIBLE_LIFETIME, config, &mut secrets, sink).expect("start");
        (Node { engine: Some(engine), events, seen: Cell::default(), destination, secrets }, gate)
    }

    fn large_report(id: u64, size: usize) -> Event {
        Event::Ended(Ended {
            id,
            direction: "receive",
            state: "done",
            reason: None,
            detail: None,
            device_id: None,
            transfer_id: None,
            files: Vec::new(),
            texts: vec!["a".repeat(size)],
            urls: Vec::new(),
            image: None,
        })
    }

    #[test]
    fn a_stalled_sink_refuses_new_transfers_and_stops_growing() {
        let scratch = Scratch::new("stalled");
        let sender = node(&scratch, "sender");
        let (receiver, gate) = stalled_node(&scratch, "receiver");
        receiver.engine().set_visible(true);
        let shared = &receiver.engine().shared;
        shared.emit(large_report(1000, MAX_BACKLOG));
        let backlog = shared.backlog.load(Ordering::Relaxed);
        assert!(backlog > MAX_BACKLOG, "{backlog}");

        let source = file(&scratch, "a.bin", 10);
        for _ in 0..3 {
            let id = sender.engine().send(receiver.request(&source)).expect("send");
            let ended = sender.ended(id);
            assert_eq!((&ended["state"], &ended["reason"]), (&json!("failed"), &json!("busy")));
        }
        assert_eq!(shared.backlog.load(Ordering::Relaxed), backlog, "a refused Ask queued something");

        drop(gate);
        let first = receiver.wait("ended");
        assert_eq!(first["id"], 1000);
        let deadline = Instant::now() + WAIT;
        while shared.backlog.load(Ordering::Relaxed) != 0 {
            assert!(Instant::now() < deadline, "the backlog never drained");
            thread::sleep(Duration::from_millis(5));
        }

        let id = sender.engine().send(receiver.request(&source)).expect("send");
        let ask = receiver.wait("ask");
        receiver.engine().respond(id_of(&ask), true).expect("respond");
        assert_eq!(sender.ended(id)["state"], "done");
    }

    #[test]
    fn a_sink_that_is_behind_still_hears_a_transfer_that_started() {
        let scratch = Scratch::new("behind");
        let sender = node(&scratch, "sender");
        let (receiver, gate) = stalled_node(&scratch, "receiver");
        receiver.engine().set_visible(true);
        let source = file(&scratch, "a.bin", 10);
        let id = sender.engine().send(receiver.request(&source)).expect("send");

        // The Ask waits in the sink's gate. The answer needs its id, and only one Ask is live.
        let shared = &receiver.engine().shared;
        let deadline = Instant::now() + WAIT;
        let ask = loop {
            if let Some(&ask) = shared.live().transfers.keys().next() {
                break ask;
            }
            assert!(Instant::now() < deadline, "no Ask arrived");
            thread::sleep(Duration::from_millis(5));
        };
        shared.emit(large_report(1000, MAX_BACKLOG));
        receiver.engine().respond(ask, true).expect("respond");
        assert_eq!(sender.ended(id)["state"], "done");

        drop(gate);
        assert_eq!(receiver.wait("ask")["id"], ask);
        assert_eq!(receiver.ended(ask)["state"], "done");
    }

    #[test]
    fn receiving_progress_needs_a_live_ask_and_gives_way_to_a_full_queue() {
        let scratch = Scratch::new("behind-progress");
        let (receiver, gate) = stalled_node(&scratch, "receiver");
        let shared = &receiver.engine().shared;
        let prompt = Prompt {
            exchange: 7,
            transfer_id: TRANSFER_ID.to_owned(),
            device_id: "ab".repeat(32),
            sender_name: "peer".to_owned(),
            trust: Trust::Paired,
            items: Vec::new(),
            total_size: 2,
            preview_jpeg: None,
            cancel: Cancel::new(),
        };
        shared.auto_accepted(prompt);
        let progress =
            Progress { bytes_done: 1, bytes_total: 2, current_name: Some("a"), seconds_left: None };
        let backlog = shared.backlog.load(Ordering::Relaxed);
        shared.progress(8, progress);
        assert_eq!(shared.backlog.load(Ordering::Relaxed), backlog, "an exchange with no Ask");
        shared.progress(7, progress);
        assert_eq!(shared.backlog.load(Ordering::Relaxed), backlog + EVENT_WEIGHT);

        shared.emit(large_report(1000, MAX_BACKLOG));
        let behind = shared.backlog.load(Ordering::Relaxed);
        shared.progress(7, progress);
        assert_eq!(shared.backlog.load(Ordering::Relaxed), behind, "a full queue took progress");
        let outcome = Outcome::Cancelled(CancelReason::User);
        let device_id = "ab".repeat(32);
        shared.ended(Report { exchange: 7, device_id, transfer_id: None, outcome });
        shared.progress(7, progress);

        drop(gate);
        let id = id_of(&receiver.wait("auto_accepted"));
        let reported = receiver.wait("progress");
        assert_eq!((id_of(&reported), &reported["current_name"]), (id, &json!("a")));
        assert_eq!(receiver.wait("ended")["id"], 1000);
        assert_eq!(receiver.wait("ended")["id"], id);
        thread::sleep(Duration::from_millis(50));
        receiver.assert_silent();
    }

    #[test]
    fn a_sink_that_is_behind_still_hears_a_failed_confirmation() {
        let scratch = Scratch::new("behind-pair");
        let (receiver, gate) = stalled_node(&scratch, "receiver");
        let shared = &receiver.engine().shared;
        shared.emit(large_report(1000, MAX_BACKLOG));
        let backlog = shared.backlog.load(Ordering::Relaxed);

        shared.pairing_ended(Err(PairingError::Refused));
        assert_eq!(shared.backlog.load(Ordering::Relaxed), backlog, "a failure with no code queued");

        let code = Arc::new(PendingCode::issue().expect("code"));
        shared.live().code = Some(Arc::clone(&code));
        shared.pairing_ended(Err(PairingError::Refused));
        assert_eq!(shared.backlog.load(Ordering::Relaxed), backlog, "a failure with no attempt queued");
        for reason in [PairingError::ConfirmationFailed, PairingError::Protocol("pake_msg")] {
            code.begin_attempt(Instant::now()).expect("attempt");
            shared.pairing_ended(Err(reason));
        }
        shared.pairing_ended(Err(PairingError::Refused));
        assert_eq!(shared.backlog.load(Ordering::Relaxed), backlog + 2 * EVENT_WEIGHT);

        drop(gate);
        assert_eq!(receiver.wait("pair_failed")["reason"], "confirmation_failed");
        assert_eq!(receiver.wait("pair_failed")["reason"], "protocol");
    }

    #[test]
    fn a_pair_failed_detail_never_quotes_the_peer() {
        let err = wire::decode_message(br#"{"type":"secret-from-peer"}"#).expect_err("unknown type");
        let Event::PairFailed { detail, .. } = pairing_event(None, Err(PairingError::from(err))) else {
            panic!("expected pair_failed");
        };
        assert!(!detail.is_empty() && !detail.contains("secret-from-peer"), "{detail}");
    }

    #[test]
    fn small_events_count_too() {
        assert_eq!(large_report(1, 10).weight(), EVENT_WEIGHT + 10);
        let event = Event::PairFailed { id: None, reason: "protocol", detail: String::new() };
        assert_eq!(event.weight(), EVENT_WEIGHT);
    }

    fn visible_pair(test: &str) -> (Scratch, Node, Node) {
        let scratch = Scratch::new(test);
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        receiver.engine().set_visible(true);
        (scratch, sender, receiver)
    }

    #[test]
    fn a_file_arrives_and_both_sides_hear_about_it() {
        let (scratch, sender, receiver) = visible_pair("file");
        let source = file(&scratch, "a.bin", 100_000);
        let id = sender.engine().send(receiver.request(&source)).expect("send");

        let ask = receiver.wait("ask");
        assert_eq!(ask["device_id"], sender.engine().device_id());
        assert_eq!(ask["sender_name"], "sender");
        assert_eq!(ask["trust"], "unpaired");
        assert_eq!(ask["total_size"], 100_000);
        assert_eq!(ask["items"][0]["path"], "a.bin");
        receiver.engine().respond(id_of(&ask), true).expect("respond");

        let sent = sender.ended(id);
        assert_eq!(sent["state"], "done");
        assert_eq!(sent["direction"], "send");
        assert_eq!(sent["device_id"], receiver.engine().device_id());
        let got = receiver.ended(id_of(&ask));
        assert_eq!(got["state"], "done");
        assert_eq!(got["direction"], "receive");
        assert_eq!(got["transfer_id"], ask["transfer_id"]);
        let arrived = receiver.destination.join("a.bin");
        assert_eq!(got["files"], json!([arrived.to_str().expect("utf-8")]));
        #[cfg(target_os = "macos")]
        {
            let mark = std::process::Command::new("/usr/bin/xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(&arrived)
                .output()
                .expect("xattr");
            assert!(mark.status.success(), "the arrived file has no quarantine mark");
        }
        assert_eq!(fs::read(arrived).expect("arrived"), fs::read(source).expect("source"));
        assert!(sent.get("reason").is_none() && got.get("detail").is_none());
    }

    #[test]
    fn an_image_reaches_the_host_in_memory_and_the_json_holds_only_its_size() {
        let (_scratch, sender, receiver) = visible_pair("image");
        let mut request = receiver.request(Path::new(""));
        request.paths.clear();
        let mut image = png::header_for_tests(640, 480);
        image.resize(200_000, 7);
        request.image = Some(image.clone());
        let id = sender.engine().send(request).expect("send");
        let ask = receiver.wait("ask");
        assert_eq!(ask["items"], json!([{"id": "1", "kind": "image", "size": 200_000}]));
        assert_eq!(ask["total_size"], 200_000);
        receiver.engine().respond(id_of(&ask), true).expect("respond");
        let sent = sender.ended(id);
        assert_eq!(sent["state"], "done");
        assert!(sent.get("image").is_none(), "a sender's ending has no image");
        let got = receiver.ended(id_of(&ask));
        assert_eq!(got["image"], 200_000);
        assert_eq!(got["texts"], json!([]));
        assert_eq!(fs::read_dir(&receiver.destination).expect("list").count(), 0);
    }

    #[test]
    fn an_ending_never_carries_image_bytes_in_its_json() {
        let without = Event::Ended(ended_for_tests()).to_json();
        assert!(!without.contains("image"), "{without}");
        let event = Event::Ended(Ended { image: Some(vec![0x89; 5000]), ..ended_for_tests() });
        assert!(event.weight() >= EVENT_WEIGHT + 5000, "the bytes count toward the backlog");
        let json = event.to_json();
        assert!(json.ends_with(r#","image":5000}"#), "{json}");
        assert!(json.len() < 300, "{json}");
    }

    fn ended_for_tests() -> Ended {
        Ended {
            id: 1,
            direction: "receive",
            state: "done",
            reason: None,
            detail: None,
            device_id: None,
            transfer_id: None,
            files: Vec::new(),
            texts: Vec::new(),
            urls: Vec::new(),
            image: None,
        }
    }

    #[test]
    fn an_image_to_a_device_that_takes_none_fails_before_the_ask() {
        let scratch = Scratch::new("no-images");
        let sender = node(&scratch, "sender");
        let receiver = node_from(Config { image: false, ..config(&scratch, "receiver") }, VISIBLE_LIFETIME,
            MemorySecretStore::default());
        receiver.engine().set_visible(true);
        let mut request = receiver.request(Path::new(""));
        request.paths.clear();
        request.image = Some(png::header_for_tests(10, 10));
        let id = sender.engine().send(request).expect("send");
        let ended = sender.ended(id);
        assert_eq!((&ended["state"], &ended["reason"]), (&json!("failed"), &json!("no_images")));
        assert!(receiver.events.try_recv().map_or(true, |event| event["event"] != "ask"));
    }

    #[test]
    fn an_image_with_anything_else_or_no_png_is_refused_before_connecting() {
        let scratch = Scratch::new("image-alone");
        let device = node(&scratch, "device");
        let send = |texts: Vec<String>, image: Vec<u8>| {
            device.engine().send(SendRequest {
                host: "127.0.0.1".to_owned(),
                port: 1,
                device_id: None,
                paths: Vec::new(),
                texts,
                urls: Vec::new(),
                preview_jpeg: None,
                image: Some(image),
            })
        };
        let png = png::header_for_tests(10, 10);
        assert!(matches!(
            send(vec!["a".to_owned()], png.clone()),
            Err(EngineError::Send(SendError::ImageNotAlone))
        ));
        assert!(matches!(
            send(Vec::new(), vec![0xFF, 0xD8, 0xFF]),
            Err(EngineError::Send(SendError::BadImage(_)))
        ));
        let json = format!(r#"{{"host":"h","port":1,"image":"{}"}}"#, crate::base64::encode(&png));
        assert_eq!(SendRequest::from_json(&json).expect("parsed").image, Some(png));
        assert!(SendRequest::from_json(r#"{"host":"h","port":1,"image":"%%"}"#).is_err());
        assert!(SendRequest::from_json(r#"{"host":"h","port":1,"image":null}"#).is_err());
    }

    #[test]
    fn a_decline_ends_both_sides_and_writes_nothing() {
        let (scratch, sender, receiver) = visible_pair("decline");
        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        let ask = receiver.wait("ask");
        receiver.engine().respond(id_of(&ask), false).expect("respond");
        assert_eq!(sender.ended(id)["state"], "declined");
        assert_eq!(receiver.ended(id_of(&ask))["state"], "declined");
        assert_eq!(fs::read_dir(&receiver.destination).expect("list").count(), 0);
    }

    #[test]
    fn text_and_links_reach_the_host_in_the_ending() {
        let (_scratch, sender, receiver) = visible_pair("text");
        let mut request = receiver.request(Path::new(""));
        request.paths.clear();
        request.texts.push("merhaba\0dünya".to_owned());
        request.urls.push("https://example.com/a".to_owned());
        let id = sender.engine().send(request).expect("send");
        let ask = receiver.wait("ask");
        assert_eq!(ask["items"][0]["kind"], "text");
        assert_eq!(ask["items"][1]["content"], "https://example.com/a");
        receiver.engine().respond(id_of(&ask), true).expect("respond");
        assert_eq!(sender.ended(id)["state"], "done");
        let got = receiver.ended(id_of(&ask));
        assert_eq!(got["texts"], json!(["merhaba\0dünya"]));
        assert_eq!(got["urls"], json!(["https://example.com/a"]));
    }

    #[test]
    fn nothing_reaches_a_hidden_device_from_a_stranger() {
        let scratch = Scratch::new("hidden");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        let ended = sender.ended(id);
        assert_eq!(ended["state"], "failed");
        assert_eq!(ended["reason"], "not_accepting");
        receiver.assert_silent();
    }

    /// Without the early check, the error of the file would hide the one the user can act on.
    #[test]
    fn a_hidden_device_is_reported_before_the_files_are_read() {
        let scratch = Scratch::new("hidden-first");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        let id = sender.engine().send(receiver.request(&scratch.0.join("missing"))).expect("send");
        assert_eq!(sender.ended(id)["reason"], "not_accepting");
    }

    #[test]
    fn visible_mode_ends_on_its_own_and_on_request() {
        let scratch = Scratch::new("visible");
        let sender = node(&scratch, "sender");
        let short = Duration::from_millis(50);
        let receiver = node_within(&scratch, "receiver", short, MemorySecretStore::default());
        let source = file(&scratch, "a", 10);

        receiver.engine().set_visible(true);
        assert!(receiver.engine.as_ref().expect("running").shared.visible());
        thread::sleep(short * 2);
        assert!(!receiver.engine().shared.visible());
        let id = sender.engine().send(receiver.request(&source)).expect("send");
        assert_eq!(sender.ended(id)["reason"], "not_accepting");

        let long = node(&scratch, "long");
        long.engine().set_visible(true);
        assert!(long.engine().shared.visible());
        long.engine().set_visible(false);
        assert!(!long.engine().shared.visible());
    }

    #[test]
    fn a_sender_cancel_closes_the_prompt() {
        let (scratch, sender, receiver) = visible_pair("sender-cancel");
        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        let ask = receiver.wait("ask");
        sender.engine().cancel(id).expect("cancel");
        let ended = sender.ended(id);
        assert_eq!((&ended["state"], &ended["reason"]), (&json!("cancelled"), &json!("user")));
        let ended = receiver.ended(id_of(&ask));
        assert_eq!((&ended["state"], &ended["reason"]), (&json!("cancelled"), &json!("user")));
    }

    #[test]
    fn a_receiver_cancel_reaches_the_sender() {
        let (scratch, sender, receiver) = visible_pair("receiver-cancel");
        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        let ask = receiver.wait("ask");
        receiver.engine().cancel(id_of(&ask)).expect("cancel");
        assert_eq!(receiver.ended(id_of(&ask))["state"], "cancelled");
        assert_eq!(sender.ended(id)["state"], "cancelled");
    }

    /// A peer that finishes TLS and then says nothing.
    fn silent_peer() -> (SocketAddr, JoinHandle<()>, mpsc::Sender<()>) {
        let identity = Identity::load_or_create(&mut MemorySecretStore::default()).expect("identity");
        let listener = Listener::bind(([127, 0, 0, 1], 0).into(), &identity).expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (done, wait) = mpsc::channel();
        let thread = thread::spawn(move || {
            let conn = listener.accept().expect("accept").handshake().expect("handshake");
            let _ = wait.recv_timeout(WAIT);
            drop(conn);
        });
        (addr, thread, done)
    }

    #[test]
    fn a_cancel_stops_a_send_that_waits_on_discover() {
        let scratch = Scratch::new("cancel-discover");
        let sender = node(&scratch, "sender");
        let (addr, peer, done) = silent_peer();
        let mut request = sender.request(&file(&scratch, "a", 10));
        request.port = addr.port();
        let id = sender.engine().send(request).expect("send");
        thread::sleep(Duration::from_millis(150));
        let asked = Instant::now();
        sender.engine().cancel(id).expect("cancel");
        assert_eq!(sender.ended(id)["state"], "cancelled");
        assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
        done.send(()).expect("peer");
        peer.join().expect("peer");
    }

    #[test]
    fn a_cancel_stops_a_pair_that_waits_on_discover() {
        let scratch = Scratch::new("cancel-pair");
        let device = node(&scratch, "device");
        let (addr, peer, done) = silent_peer();
        let mut request = device.pair_request("123456");
        request.port = addr.port();
        let id = device.engine().pair(request).expect("pair");
        thread::sleep(Duration::from_millis(150));
        device.engine().cancel(id).expect("cancel");
        let failed = device.wait("pair_failed");
        assert_eq!((&failed["id"], &failed["reason"]), (&json!(id), &json!("cancelled")));
        done.send(()).expect("peer");
        peer.join().expect("peer");
    }

    /// Past `DiscoverResponse`, pairing waits in `initiate`, which reports a local stop as a
    /// failed read.
    #[test]
    fn a_cancel_stops_a_pair_that_waits_on_the_peer() {
        let scratch = Scratch::new("cancel-initiate");
        let device = node(&scratch, "device");
        let identity = Identity::load_or_create(&mut MemorySecretStore::default()).expect("identity");
        let listener = Listener::bind(([127, 0, 0, 1], 0).into(), &identity).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let (done, wait) = mpsc::channel::<()>();
        let peer = thread::spawn(move || {
            let mut conn = listener.accept().expect("accept").handshake().expect("handshake");
            conn.set_read_deadline(Some(Instant::now() + WAIT));
            wire::read_message(&mut conn).expect("Discover");
            let response = Message::DiscoverResponse {
                version: session::PROTOCOL_VERSION,
                name: "peer".to_owned(),
                model: "Test".to_owned(),
                os: Os::Windows,
                trust: Trust::Unpaired,
                media: Media { heif: false, image: false },
                accepting: false,
                control: false,
            };
            wire::write_message(&mut conn, &response).expect("DiscoverResponse");
            std::io::Write::flush(&mut conn).expect("flush");
            // Then `PairStart` goes unanswered.
            let _ = wait.recv_timeout(WAIT);
        });

        let mut request = device.pair_request("123456");
        request.port = port;
        let id = device.engine().pair(request).expect("pair");
        thread::sleep(Duration::from_millis(150));
        let asked = Instant::now();
        device.engine().cancel(id).expect("cancel");
        let failed = device.wait("pair_failed");
        assert_eq!((&failed["id"], &failed["reason"]), (&json!(id), &json!("cancelled")));
        assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
        done.send(()).expect("peer");
        peer.join().expect("peer");
    }

    #[test]
    fn pairing_survives_a_restart_and_needs_no_visible_mode() {
        let scratch = Scratch::new("pair");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        let code = receiver.engine().show_code().expect("code");
        let id = sender.engine().pair(receiver.pair_request(&code)).expect("pair");

        let typed = sender.wait("paired");
        assert_eq!(typed["id"], id);
        assert_eq!(typed["device_id"], receiver.engine().device_id());
        assert_eq!(typed["name"], "receiver");
        assert_eq!(typed["auto_accept"], false);
        let shown = receiver.wait("paired");
        assert_eq!(shown["device_id"], sender.engine().device_id());
        assert!(shown.get("id").is_none());
        assert!(receiver.engine().shared.pending_code().is_none(), "the spent code stays on show");

        let receiver_id = receiver.engine().device_id().to_owned();
        let secrets = receiver.secrets.clone();
        let Node { engine, .. } = receiver;
        engine.expect("running").stop();
        let receiver = node_within(&scratch, "receiver", VISIBLE_LIFETIME, secrets);
        assert_eq!(receiver.engine().device_id(), receiver_id);

        let mut request = receiver.request(&file(&scratch, "a", 10));
        request.device_id = Some(receiver_id);
        let id = sender.engine().send(request).expect("send");
        let ask = receiver.wait("ask");
        assert_eq!(ask["trust"], "paired");
        receiver.engine().respond(id_of(&ask), true).expect("respond");
        assert_eq!(sender.ended(id)["state"], "done");
    }

    /// Pairs two nodes, with `typing` as the side that types the code.
    fn paired_pair(typing: &Node, showing: &Node) {
        let code = showing.engine().show_code().expect("code");
        typing.engine().pair(showing.pair_request(&code)).expect("pair");
        typing.wait("paired");
        showing.wait("paired");
    }

    #[test]
    fn pairing_with_a_device_id_takes_only_that_device() {
        let scratch = Scratch::new("pair-pinned");
        let (typing, showing, other) =
            (node(&scratch, "typing"), node(&scratch, "showing"), node(&scratch, "other"));
        let code = showing.engine().show_code().expect("code");

        let mut wrong = showing.pair_request(&code);
        wrong.device_id = Some(other.engine().device_id().to_owned());
        let id = typing.engine().pair(wrong).expect("pair");
        let failed = typing.wait("pair_failed");
        assert_eq!(failed["id"], id);
        assert!(typing.engine().peers().expect("peers").is_empty());
        assert!(showing.engine().peers().expect("peers").is_empty());

        let mut right = showing.pair_request(&code);
        right.device_id = Some(showing.engine().device_id().to_owned());
        typing.engine().pair(right).expect("pair");
        assert_eq!(typing.wait("paired")["device_id"], showing.engine().device_id());

        let mut malformed = showing.pair_request(&code);
        malformed.device_id = Some("abc".to_owned());
        assert!(matches!(typing.engine().pair(malformed), Err(EngineError::Invalid(_))));
    }

    #[test]
    fn peers_lists_what_pairing_pinned_and_forget_takes_it_away() {
        let scratch = Scratch::new("peers");
        let (typing, showing) = (node(&scratch, "typing"), node(&scratch, "showing"));
        assert!(typing.engine().peers().expect("peers").is_empty());
        paired_pair(&typing, &showing);

        let peers = typing.engine().peers().expect("peers");
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].device_id, showing.engine().device_id());
        assert_eq!(peers[0].name, "showing");
        assert!(!peers[0].auto_accept);

        // A stranger again, so a look-up says so and the Ask stops at the door.
        typing.engine().forget_peer(showing.engine().device_id()).expect("forget");
        assert!(typing.engine().peers().expect("peers").is_empty());
        showing.engine().forget_peer(typing.engine().device_id()).expect("forget");
        typing.engine().look_up(typing.look_up_request(&showing)).expect("look up");
        assert_eq!(typing.wait("looked_up")["trust"], "unpaired");
        let id = typing.engine().send(showing.request(&file(&scratch, "a", 10))).expect("send");
        assert_eq!(typing.ended(id)["reason"], "not_accepting");

        // Twice is no error, for a list that was out of date.
        typing.engine().forget_peer(showing.engine().device_id()).expect("forget");
    }

    #[test]
    fn a_paired_device_shows_here_under_the_name_given_here() {
        let scratch = Scratch::new("custom-name");
        let (typing, showing) = (node(&scratch, "typing"), node(&scratch, "showing"));
        paired_pair(&typing, &showing);
        let showing_id = showing.engine().device_id().to_owned();
        let engine = typing.engine();

        engine.set_peer_name(&showing_id, Some("  Office  ")).expect("name");
        let peers = engine.peers().expect("peers");
        assert_eq!((peers[0].name.as_str(), peers[0].custom_name.as_deref()), ("showing", Some("Office")));
        engine.look_up(typing.look_up_request(&showing)).expect("look up");
        assert_eq!(typing.wait("looked_up")["name"], "Office");
        // An Ask from that device carries the name too, and the device itself hears nothing.
        showing.engine().send(typing.request(&file(&scratch, "a", 10))).expect("send");
        let ask = typing.wait("ask");
        assert_eq!(ask["sender_name"], "Office");
        engine.respond(id_of(&ask), false).expect("respond");
        assert!(showing.engine().peers().expect("peers")[0].custom_name.is_none());

        for refused in ["a\u{7}b", "\u{200B} \u{200E}", &"x".repeat(256)] {
            assert!(matches!(engine.set_peer_name(&showing_id, Some(refused)),
                Err(EngineError::Invalid(_))), "{refused:?}");
        }
        assert!(matches!(engine.set_peer_name(&"b".repeat(64), Some("x")), Err(EngineError::UnknownId)));
        assert_eq!(engine.peers().expect("peers")[0].custom_name.as_deref(), Some("Office"));

        // Spaces alone give the device its own name back, as None does.
        engine.set_peer_name(&showing_id, Some("   ")).expect("clear");
        assert_eq!(engine.peers().expect("peers")[0].custom_name, None);
        engine.set_peer_name(&showing_id, Some("Desk")).expect("name");
        engine.set_peer_name(&showing_id, None).expect("clear");
        engine.look_up(typing.look_up_request(&showing)).expect("look up");
        assert_eq!(typing.wait("looked_up")["name"], "showing");
    }

    #[test]
    fn auto_accept_changes_the_next_ask_and_survives_a_restart() {
        let scratch = Scratch::new("auto");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        paired_pair(&sender, &receiver);
        let sender_id = sender.engine().device_id().to_owned();

        let unknown = "0".repeat(64);
        assert!(matches!(
            receiver.engine().set_auto_accept(&unknown, true),
            Err(EngineError::UnknownId)
        ));
        assert!(receiver.engine().peers().expect("peers").iter().all(|peer| !peer.auto_accept));

        receiver.engine().set_auto_accept(&sender_id, true).expect("set");
        assert!(receiver.engine().peers().expect("peers")[0].auto_accept);
        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        assert_eq!(receiver.wait("auto_accepted")["trust"], "paired");
        assert_eq!(sender.ended(id)["state"], "done");

        let secrets = receiver.secrets.clone();
        let Node { engine, .. } = receiver;
        engine.expect("running").stop();
        let receiver = node_within(&scratch, "receiver", VISIBLE_LIFETIME, secrets);
        assert!(receiver.engine().peers().expect("peers")[0].auto_accept);

        receiver.engine().set_auto_accept(&sender_id, false).expect("set");
        let id = sender.engine().send(receiver.request(&file(&scratch, "b", 10))).expect("send");
        let ask = receiver.wait("ask");
        receiver.engine().respond(id_of(&ask), false).expect("respond");
        assert_eq!(sender.ended(id)["state"], "declined");
    }

    #[test]
    fn a_new_destination_takes_the_next_ask_and_leaves_one_past_its_ask() {
        let scratch = Scratch::new("destination");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        receiver.engine().set_visible(true);
        let moved = scratch.0.join("moved");
        fs::create_dir_all(&moved).expect("folder");
        assert!(matches!(
            receiver.engine().set_destination(PathBuf::new()),
            Err(EngineError::Invalid(_))
        ));

        // The folder changes while this Ask waits for its answer.
        let first = sender.engine().send(receiver.request(&file(&scratch, "first", 10))).expect("send");
        let ask = receiver.wait("ask");
        receiver.engine().set_destination(moved.clone()).expect("set");
        receiver.engine().respond(id_of(&ask), true).expect("respond");
        assert_eq!(sender.ended(first)["state"], "done");
        assert!(receiver.destination.join("first").exists());

        let second = sender.engine().send(receiver.request(&file(&scratch, "second", 10))).expect("send");
        let ask = receiver.wait("ask");
        receiver.engine().respond(id_of(&ask), true).expect("respond");
        assert_eq!(sender.ended(second)["state"], "done");
        assert!(moved.join("second").exists());
        assert!(!receiver.destination.join("second").exists());
    }

    impl Node {
        fn look_up_request(&self, of: &Node) -> LookUpRequest {
            LookUpRequest {
                host: "127.0.0.1".to_owned(),
                port: of.engine().port(),
                advertised_id: of.engine().advertised_id().to_owned(),
            }
        }
    }

    fn pin(store: &Node, peer: &Node) {
        let peer = Peer {
            device_id: peer.engine().device_id().to_owned(),
            name: "pinned".to_owned(),
            os: Os::Macos,
            auto_accept: false,
            allow_control: false,
            custom_name: None,
        };
        store.engine().shared.peers.lock().expect("peers").put(peer).expect("put");
    }

    #[test]
    fn a_look_up_trusts_this_devices_own_record_and_never_the_peers_claim() {
        let scratch = Scratch::new("look-up-trust");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));

        // The receiver answers "paired", and the sender has no record of it.
        pin(&receiver, &sender);
        sender.engine().look_up(sender.look_up_request(&receiver)).expect("look up");
        let claimed = sender.wait("looked_up");
        assert_eq!(claimed["trust"], "unpaired");
        assert_eq!(claimed["accepting"], true);

        // The other way round: "unpaired" from a peer this device has pinned.
        let other = node(&scratch, "other");
        pin(&sender, &other);
        sender.engine().look_up(sender.look_up_request(&other)).expect("look up");
        assert_eq!(sender.wait("looked_up")["trust"], "paired");
    }

    #[test]
    fn a_look_up_names_a_hidden_device_and_nobody_there_hears_of_it() {
        let scratch = Scratch::new("look-up");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        let id = sender.engine().look_up(sender.look_up_request(&receiver)).expect("look up");

        let found = sender.wait("looked_up");
        assert_eq!(found["id"], id);
        assert_eq!(found["device_id"], receiver.engine().device_id());
        // A hidden device names itself only to a paired peer (protocol section 5.3).
        let placeholder = &receiver.engine().device_id()[..8];
        assert_eq!((&found["name"], &found["model"]), (&json!(placeholder), &json!(placeholder)));
        assert_eq!(found["os"], if cfg!(windows) { "windows" } else { "macos" });
        assert_eq!(found["trust"], "unpaired");
        assert_eq!(found["heif"], false);
        assert_eq!(found["accepting"], false);
        assert!(matches!(sender.engine().cancel(id), Err(EngineError::UnknownId)));

        // The receiver closes as soon as the connection does, so one more look proves that the
        // first left no place taken, and a stop leaves room for any event it held back.
        sender.engine().look_up(sender.look_up_request(&receiver)).expect("look up");
        sender.wait("looked_up");
        receiver.engine().stop();
        receiver.assert_silent();
    }

    #[test]
    fn a_look_up_says_when_the_peer_reads_heif() {
        let scratch = Scratch::new("look-up-heif");
        let sender = node(&scratch, "sender");
        let reader = Config { heif: true, ..config(&scratch, "reader") };
        let reader = node_from(reader, VISIBLE_LIFETIME, MemorySecretStore::default());
        sender.engine().look_up(sender.look_up_request(&reader)).expect("look up");
        assert_eq!(sender.wait("looked_up")["heif"], true);
    }

    #[test]
    fn a_look_up_refuses_a_certificate_that_is_not_the_advertised_one() {
        let scratch = Scratch::new("look-up-identity");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        let mut request = sender.look_up_request(&receiver);
        request.advertised_id = sender.engine().advertised_id().to_owned();
        sender.engine().look_up(request).expect("look up");
        let failed = sender.wait("look_up_failed");
        assert_eq!(failed["reason"], "identity");
        assert!(failed.get("name").is_none());
    }

    #[test]
    fn a_look_up_takes_only_a_real_advertised_id() {
        let scratch = Scratch::new("look-up-id");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        let good = sender.look_up_request(&receiver);
        let bad = |id: String| LookUpRequest { advertised_id: id, ..good.clone() };
        for id in [
            String::new(),
            good.advertised_id[..15].to_owned(),
            good.advertised_id.to_uppercase().replace(char::is_numeric, "A"),
            "g".repeat(16),
            receiver.engine().device_id().to_owned(),
        ] {
            assert!(matches!(sender.engine().look_up(bad(id)), Err(EngineError::Invalid(_))));
        }
        sender.assert_silent();
    }

    #[test]
    fn a_look_up_reports_a_peer_that_is_gone() {
        let scratch = Scratch::new("look-up-gone");
        let sender = node(&scratch, "sender");
        let free = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = free.local_addr().expect("addr").port();
        drop(free);
        let request = LookUpRequest { host: "127.0.0.1".to_owned(), port, advertised_id: "0".repeat(16) };
        sender.engine().look_up(request).expect("look up");
        assert_eq!(sender.wait("look_up_failed")["reason"], "connection");
    }

    #[test]
    fn a_cancel_stops_a_look_up_that_waits_on_discover() {
        let scratch = Scratch::new("look-up-cancel");
        let sender = node(&scratch, "sender");
        let (addr, peer, done) = silent_peer();
        let request = LookUpRequest {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            advertised_id: String::new(),
        };
        let id = sender.engine().spawn_worker(
            "osprey-look-up",
            move |shared, id, cancel| run_look_up(shared, id, &request, cancel),
            |_| unreachable!(),
        );
        let id = id.expect("look up");
        thread::sleep(Duration::from_millis(150));
        let asked = Instant::now();
        sender.engine().cancel(id).expect("cancel");
        assert_eq!(sender.wait("look_up_failed")["reason"], "cancelled");
        assert!(asked.elapsed() < Duration::from_secs(2));
        done.send(()).expect("peer");
        peer.join().expect("peer");
    }

    #[test]
    fn a_panic_in_a_look_up_is_reported() {
        let scratch = Scratch::new("look-up-panic");
        let sender = node(&scratch, "sender");
        let request = LookUpRequest {
            host: PANIC_HOST.to_owned(),
            port: 1,
            advertised_id: "0".repeat(16),
        };
        sender.engine().look_up(request).expect("look up");
        assert_eq!(sender.wait("look_up_failed")["reason"], "internal");
    }

    #[test]
    fn a_wrong_or_hidden_code_pairs_nobody() {
        let scratch = Scratch::new("pair-wrong");
        let (sender, receiver) = (node(&scratch, "sender"), node(&scratch, "receiver"));
        let code = receiver.engine().show_code().expect("code");
        let wrong = if code == "000000" { "000001" } else { "000000" };
        let id = sender.engine().pair(receiver.pair_request(wrong)).expect("pair");
        let failed = sender.wait("pair_failed");
        assert_eq!((&failed["id"], &failed["reason"]), (&json!(id), &json!("confirmation_failed")));
        assert_eq!(receiver.wait("pair_failed")["id"], Value::Null);

        receiver.engine().hide_code();
        sender.engine().pair(receiver.pair_request(&code)).expect("pair");
        assert_eq!(sender.wait("pair_failed")["reason"], "refused");
        let sender_id = sender.engine().device_id();
        assert!(receiver.engine().shared.peers.lock().expect("peers").get(sender_id).expect("read").is_none());
    }

    #[test]
    fn an_auto_accepted_transfer_is_announced_and_can_be_cancelled() {
        let scratch = Scratch::new("auto-cancel");
        let sender = node(&scratch, "sender");
        let receiver = node(&scratch, "receiver");
        let peer = Peer {
            device_id: sender.engine().device_id().to_owned(),
            name: "sender".to_owned(),
            os: Os::Macos,
            auto_accept: true,
            allow_control: false,
            custom_name: None,
        };
        receiver.engine().shared.peers.lock().expect("peers").put(peer).expect("put");

        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        let announced = receiver.wait("auto_accepted");
        assert_eq!(announced["trust"], "paired");
        assert!(matches!(receiver.engine().respond(id_of(&announced), true), Err(EngineError::UnknownId)));
        assert_eq!(sender.ended(id)["state"], "done");
        assert_eq!(receiver.ended(id_of(&announced))["state"], "done");
    }

    fn fake_ask(addr: SocketAddr, identity: &Identity) -> Connection {
        let mut conn = transport::connect(addr, identity, PeerPolicy::AnyValid).expect("connect");
        discover(&mut conn).expect("discover");
        let item = Item {
            id: "1".to_owned(),
            kind: "file".to_owned(),
            path: Some("a".to_owned()),
            size: Some(0),
            content: None,
            preview: None,
            mtime: None,
        };
        let ask = Message::Ask {
            transfer_id: TRANSFER_ID.to_owned(),
            sender_name: "fake".to_owned(),
            items: vec![item],
            total_size: 0,
            preview_jpeg: None,
        };
        wire::write_message(&mut conn, &ask).expect("ask");
        std::io::Write::flush(&mut conn).expect("flush");
        conn
    }

    fn answer_of(conn: &mut Connection) -> bool {
        conn.set_read_deadline(Some(Instant::now() + WAIT));
        match wire::read_message(conn).expect("answer") {
            Message::AskResponse { accepted, .. } => accepted,
            _ => panic!("expected AskResponse"),
        }
    }

    /// A peer picks `transfer_id`, so one that reuses a live one must not reach that prompt.
    #[test]
    fn asks_that_share_a_transfer_id_stay_apart() {
        let scratch = Scratch::new("same-id");
        let receiver = node(&scratch, "receiver");
        receiver.engine().set_visible(true);
        let addr: SocketAddr = ([127, 0, 0, 1], receiver.engine().port()).into();
        let identity = Identity::load_or_create(&mut MemorySecretStore::default()).expect("identity");

        let mut first = fake_ask(addr, &identity);
        let first_ask = receiver.wait("ask");
        let mut second = fake_ask(addr, &identity);
        let second_ask = receiver.wait("ask");
        assert_eq!(first_ask["transfer_id"], second_ask["transfer_id"]);
        assert_ne!(first_ask["id"], second_ask["id"]);

        receiver.engine().respond(id_of(&second_ask), false).expect("respond");
        assert!(!answer_of(&mut second));
        let ended = receiver.ended(id_of(&second_ask));
        assert_eq!(ended["state"], "declined");

        // The first Ask is still open, under its own id.
        receiver.engine().respond(id_of(&first_ask), true).expect("respond");
        assert!(answer_of(&mut first));
        receiver.engine().cancel(id_of(&first_ask)).expect("the first transfer is still live");
        assert_eq!(receiver.ended(id_of(&first_ask))["state"], "cancelled");
    }

    #[test]
    fn a_pin_refuses_another_device() {
        let (scratch, sender, receiver) = visible_pair("pin");
        let mut request = receiver.request(&file(&scratch, "a", 10));
        request.device_id = Some("ab".repeat(32));
        let id = sender.engine().send(request).expect("send");
        let ended = sender.ended(id);
        assert_eq!((&ended["state"], &ended["reason"]), (&json!("failed"), &json!("tls")));
        receiver.assert_silent();
    }

    #[test]
    fn a_closed_port_and_a_missing_file_fail_as_events() {
        let (scratch, sender, receiver) = visible_pair("failures");
        let closed = {
            let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            socket.local_addr().expect("addr").port()
        };
        let mut request = receiver.request(&file(&scratch, "a", 10));
        request.port = closed;
        let id = sender.engine().send(request).expect("send");
        assert_eq!(sender.ended(id)["reason"], "connection");

        let id = sender.engine().send(receiver.request(&scratch.0.join("missing"))).expect("send");
        let ended = sender.ended(id);
        assert_eq!((&ended["state"], &ended["reason"]), (&json!("failed"), &json!("send")));
        assert!(ended["detail"].as_str().is_some_and(|detail| !detail.is_empty()));
    }

    #[test]
    fn a_panic_on_a_worker_still_reports() {
        let scratch = Scratch::new("panic");
        let sender = node(&scratch, "sender");
        let mut request = sender.request(Path::new("a"));
        request.host = PANIC_HOST.to_owned();
        let id = sender.engine().send(request).expect("send");
        let ended = sender.ended(id);
        assert_eq!((&ended["state"], &ended["reason"]), (&json!("failed"), &json!("internal")));
        assert!(matches!(sender.engine().cancel(id), Err(EngineError::UnknownId)));
    }

    #[test]
    fn an_id_works_only_while_it_is_live() {
        let (scratch, sender, receiver) = visible_pair("ids");
        assert!(matches!(receiver.engine().respond(99, true), Err(EngineError::UnknownId)));
        assert!(matches!(receiver.engine().cancel(99), Err(EngineError::UnknownId)));

        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        // A send has no answer to give.
        assert!(matches!(sender.engine().respond(id, true), Err(EngineError::UnknownId)));
        let ask = receiver.wait("ask");
        let ask_id = id_of(&ask);
        receiver.engine().respond(ask_id, true).expect("respond");
        assert!(matches!(receiver.engine().respond(ask_id, false), Err(EngineError::UnknownId)));
        assert_eq!(sender.ended(id)["state"], "done");
        assert_eq!(receiver.ended(ask_id)["state"], "done");
        // The event comes first, so the id goes a moment later.
        let deadline = Instant::now() + WAIT;
        while receiver.engine().cancel(ask_id).is_ok() {
            assert!(Instant::now() < deadline, "the id stayed live");
            thread::yield_now();
        }
    }

    #[test]
    fn progress_stays_at_a_rate_a_panel_can_take() {
        let (scratch, sender, receiver) = visible_pair("progress");
        // 128 frames in a debug build, far under a second.
        let source = file(&scratch, "big", 8 * 1024 * 1024);
        let id = sender.engine().send(receiver.request(&source)).expect("send");
        let ask = receiver.wait("ask");
        let accepted = Instant::now();
        receiver.engine().respond(id_of(&ask), true).expect("respond");
        assert_eq!(sender.ended(id)["state"], "done");
        let elapsed = accepted.elapsed();

        let seen = sender.seen.take();
        let progress: Vec<_> = seen.iter().filter(|event| event["event"] == "progress").collect();
        assert!(!progress.is_empty(), "the first frame always reports");
        let most = 1 + (elapsed.as_millis() / PROGRESS_INTERVAL.as_millis()) as usize;
        assert!(progress.len() <= most, "{} events in {elapsed:?}", progress.len());
        assert_eq!(progress[0]["id"], id);
        assert_eq!(progress[0]["bytes_total"], 8 * 1024 * 1024);
        assert_eq!(progress[0]["current_name"], "big");
    }

    /// The receiving side's progress for the transfer `id`, up to its `ended`, checked against
    /// the rate and the contract the sending side keeps.
    fn received_progress(receiver: &Node, id: u64, accepted: Instant) {
        let ended = receiver.ended(id);
        let elapsed = accepted.elapsed();
        assert_eq!(ended["state"], "done");
        // Nothing follows `ended`, not even a late progress.
        thread::sleep(PROGRESS_INTERVAL * 2);
        receiver.assert_silent();

        let seen = receiver.seen.take();
        let progress: Vec<_> = seen.into_iter().filter(|event| event["event"] == "progress").collect();
        assert!(!progress.is_empty(), "the first data frame always reports");
        let most = 1 + (elapsed.as_millis() / PROGRESS_INTERVAL.as_millis()) as usize;
        assert!(progress.len() <= most, "{} events in {elapsed:?}", progress.len());
        let mut done = 0;
        for event in &progress {
            assert_eq!(event["id"], id);
            assert_eq!(event["bytes_total"], 8 * 1024 * 1024);
            assert_eq!(event["current_name"], "big");
            let now = event["bytes_done"].as_u64().expect("bytes_done");
            assert!(now > done && now <= 8 * 1024 * 1024, "{now} after {done}");
            done = now;
        }
    }

    #[test]
    fn receiving_progress_comes_between_the_accept_and_ended_at_the_same_rate() {
        let (scratch, sender, receiver) = visible_pair("receive-progress");
        let source = file(&scratch, "big", 8 * 1024 * 1024);
        let sent = sender.engine().send(receiver.request(&source)).expect("send");
        let ask = receiver.wait("ask");
        // Nothing reports while the person decides.
        thread::sleep(PROGRESS_INTERVAL * 2);
        receiver.assert_silent();

        let accepted = Instant::now();
        receiver.engine().respond(id_of(&ask), true).expect("respond");
        received_progress(&receiver, id_of(&ask), accepted);
        assert_eq!(sender.ended(sent)["state"], "done");
    }

    #[test]
    fn an_auto_accepted_transfer_reports_progress_under_its_announced_id() {
        let scratch = Scratch::new("auto-progress");
        let sender = node(&scratch, "sender");
        let receiver = node(&scratch, "receiver");
        let peer = Peer {
            device_id: sender.engine().device_id().to_owned(),
            name: "sender".to_owned(),
            os: Os::Macos,
            auto_accept: true,
            allow_control: false,
            custom_name: None,
        };
        receiver.engine().shared.peers.lock().expect("peers").put(peer).expect("put");

        let source = file(&scratch, "big", 8 * 1024 * 1024);
        let accepted = Instant::now();
        let sent = sender.engine().send(receiver.request(&source)).expect("send");
        let announced = receiver.wait("auto_accepted");
        received_progress(&receiver, id_of(&announced), accepted);
        assert_eq!(sender.ended(sent)["state"], "done");
    }

    #[test]
    fn stop_ends_an_open_prompt_and_delivers_its_report_first() {
        let (scratch, sender, receiver) = visible_pair("stop-prompt");
        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        let ask = receiver.wait("ask");

        let Node { engine, events, .. } = receiver;
        let stopping = Instant::now();
        engine.expect("running").stop();
        assert!(stopping.elapsed() < STOP_WAIT, "{:?}", stopping.elapsed());

        let last = events.try_recv().expect("the report came before stop returned");
        assert_eq!((&last["event"], &last["id"]), (&json!("ended"), &ask["id"]));
        assert_eq!(last["state"], "cancelled");
        assert_eq!(sender.ended(id)["state"], "cancelled");
        // The sink went with the thread.
        assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    fn stop_cancels_a_send_and_reports_it() {
        let (scratch, sender, receiver) = visible_pair("stop-send");
        let id = sender.engine().send(receiver.request(&file(&scratch, "a", 10))).expect("send");
        let ask = receiver.wait("ask");
        let Node { engine, events, .. } = sender;
        engine.expect("running").stop();
        let last = events.try_recv().expect("the report came before stop returned");
        assert_eq!((&last["id"], &last["state"]), (&json!(id), &json!("cancelled")));
        assert_eq!(receiver.ended(id_of(&ask))["state"], "cancelled");
    }

    /// A receive removes its temp folder after its report and after the drain it owes the
    /// sender, and an app ends its process once `stop` returns, so `stop` waits for both.
    /// Without that, a Quit during a receive left the folder, which macOS never sweeps.
    #[test]
    fn stop_waits_for_a_cancelled_receive_to_remove_its_temp_folder() {
        let scratch = Scratch::new("stop-temp");
        let receiver = node(&scratch, "receiver");
        receiver.engine().set_visible(true);
        let addr: SocketAddr = ([127, 0, 0, 1], receiver.engine().port()).into();
        let identity = Identity::load_or_create(&mut MemorySecretStore::default()).expect("identity");
        let mut conn = transport::connect(addr, &identity, PeerPolicy::AnyValid).expect("connect");
        discover(&mut conn).expect("discover");
        let item = Item {
            id: "1".to_owned(),
            kind: "file".to_owned(),
            path: Some("a".to_owned()),
            size: Some(1000),
            content: None,
            preview: None,
            mtime: None,
        };
        let ask = Message::Ask {
            transfer_id: TRANSFER_ID.to_owned(),
            sender_name: "slow".to_owned(),
            items: vec![item],
            total_size: 1000,
            preview_jpeg: None,
        };
        wire::write_message(&mut conn, &ask).expect("ask");
        std::io::Write::flush(&mut conn).expect("flush");
        let asked = receiver.wait("ask");
        receiver.engine().respond(id_of(&asked), true).expect("respond");
        assert!(answer_of(&mut conn));
        let temp = |dir: &Path| {
            fs::read_dir(dir).expect("destination").any(|entry| {
                entry.expect("entry").file_name().to_string_lossy().starts_with(".osprey-receive-")
            })
        };
        assert!(temp(&receiver.destination), "the accepted receive has its temp folder");

        // The sender sends nothing more and never closes, so the drain takes its whole limit.
        let Node { engine, destination, .. } = receiver;
        let stopping = Instant::now();
        engine.expect("running").stop();
        assert!(stopping.elapsed() < STOP_WAIT + Duration::from_secs(1), "{:?}", stopping.elapsed());
        assert!(!temp(&destination), "stop returned with the temp folder still there");
        drop(conn);
    }

    /// A peer mid-handshake when `stop` began reaches the host after the cancels went out.
    #[test]
    fn an_ask_that_arrives_during_stop_is_cancelled_and_never_shown() {
        let scratch = Scratch::new("stop-race");
        let device = node(&scratch, "device");
        device.engine().shared.live().stopping = true;
        let cancel = Cancel::new();
        let prompt = Prompt {
            exchange: 7,
            transfer_id: TRANSFER_ID.to_owned(),
            device_id: "ab".repeat(32),
            sender_name: "late".to_owned(),
            trust: Trust::Paired,
            items: Vec::new(),
            total_size: 0,
            preview_jpeg: None,
            cancel: cancel.clone(),
        };
        device.engine().shared.auto_accepted(prompt);
        assert!(cancel.is_requested());
        assert!(device.engine().shared.live().transfers.is_empty());
        thread::sleep(Duration::from_millis(50));
        device.assert_silent();
    }

    #[test]
    fn stop_leaves_the_port_closed_and_no_sink_running() {
        let scratch = Scratch::new("stop-idle");
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let mut secrets = MemorySecretStore::default();
        let engine = Engine::start(config(&scratch, "device"), &mut secrets, move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        })
        .expect("start");
        let port = engine.port();
        assert!(!engine.on_event_thread());
        engine.stop();
        let addr: SocketAddr = ([127, 0, 0, 1], port).into();
        assert!(std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    fn start_error(config: Config) -> EngineError {
        Engine::start(config, &mut MemorySecretStore::default(), |_| {}).expect_err("refused")
    }

    #[test]
    fn a_bad_config_is_refused() {
        let scratch = Scratch::new("config");
        let mut bad = config(&scratch, "device");
        bad.name.clear();
        assert!(matches!(start_error(bad), EngineError::Invalid(_)));
        let mut bad = config(&scratch, "device");
        bad.model = "x".repeat(256);
        assert!(matches!(start_error(bad), EngineError::Invalid(_)));
        let mut bad = config(&scratch, "device");
        bad.listen = Some("nowhere".to_owned());
        assert!(matches!(start_error(bad), EngineError::Invalid(_)));

        let good = config(&scratch, "device");
        fs::create_dir_all(&good.data_dir).expect("data");
        fs::write(good.data_dir.join(PEER_FILE), "not json").expect("peers");
        assert!(matches!(start_error(good.clone()), EngineError::Store(_)));
        assert_eq!(fs::read(good.data_dir.join(PEER_FILE)).expect("peers"), b"not json");

        let json = r#"{"name":"a","model":"b","data_dir":"c","destination":"d","typo":1}"#;
        assert!(matches!(Config::from_json(json), Err(EngineError::Invalid(_))));
        assert!(matches!(Config::from_json("{"), Err(EngineError::Invalid(_))));
        let json = r#"{"name":"a","model":"b","data_dir":"c","destination":"d"}"#;
        let parsed = Config::from_json(json).expect("defaults");
        assert!(!parsed.heif && parsed.listen.is_none());
        let json = r#"{"name":"a","model":"b","data_dir":"c","destination":"d","heif":true}"#;
        assert!(Config::from_json(json).expect("heif").heif);
    }

    #[test]
    fn a_secret_store_failure_stops_the_start() {
        struct Broken;
        impl SecretStore for Broken {
            fn get(&self, _: &str) -> Result<Option<Vec<u8>>, StoreError> {
                Err(StoreError::Platform("locked".to_owned()))
            }
            fn set(&mut self, _: &str, _: &[u8]) -> Result<(), StoreError> {
                Err(StoreError::Platform("locked".to_owned()))
            }
        }
        let scratch = Scratch::new("secrets");
        let config = config(&scratch, "device");
        let data_dir = config.data_dir.clone();
        let failed = Engine::start(config, &mut Broken, |_| {}).expect_err("refused");
        assert!(matches!(failed, EngineError::Identity(_)));
        assert!(!data_dir.exists(), "nothing happens before the identity is known");
    }

    #[test]
    fn a_bad_request_is_refused_at_the_call() {
        let scratch = Scratch::new("requests");
        let device = node(&scratch, "device");
        let mut empty = device.request(Path::new("a"));
        empty.paths.clear();
        assert!(matches!(device.engine().send(empty), Err(EngineError::Invalid(_))));
        let mut short_id = device.request(Path::new("a"));
        short_id.device_id = Some("abc".to_owned());
        assert!(matches!(device.engine().send(short_id), Err(EngineError::Invalid(_))));
        let json = r#"{"host":"h","port":1,"pathz":[]}"#;
        assert!(matches!(SendRequest::from_json(json), Err(EngineError::Invalid(_))));
        assert!(matches!(PairRequest::from_json("[]"), Err(EngineError::Invalid(_))));
        let json = r#"{"host":"h","port":1,"paths":["a"],"texts":["b"]}"#;
        assert_eq!(SendRequest::from_json(json).expect("parsed").texts, ["b"]);
        device.assert_silent();
    }

    #[test]
    fn a_second_stop_does_nothing() {
        let scratch = Scratch::new("stop-twice");
        let device = node(&scratch, "device");
        device.engine().stop();
        device.engine().stop();
        let request = device.request(Path::new("a"));
        assert!(matches!(device.engine().send(request), Err(EngineError::Stopping)));
    }

    /// The port is closed, so an error from a connection would replace these.
    #[test]
    fn a_text_or_link_that_can_never_go_is_refused_before_connecting() {
        let scratch = Scratch::new("inline");
        let device = node(&scratch, "device");
        let send = |texts: Vec<String>, urls: Vec<String>| {
            device.engine().send(SendRequest {
                host: "127.0.0.1".to_owned(),
                port: 1,
                device_id: None,
                paths: Vec::new(),
                texts,
                urls,
                preview_jpeg: None,
                image: None,
            })
        };
        let large = "a".repeat(wire::MAX_TEXT_SIZE as usize + 1);
        assert!(matches!(
            send(vec![large], Vec::new()),
            Err(EngineError::Send(SendError::TextTooLarge(_)))
        ));
        assert!(matches!(
            send(vec!["a".repeat(wire::MAX_TEXT_SIZE as usize); 5], Vec::new()),
            Err(EngineError::Send(SendError::AskTextTooLarge(_)))
        ));
        assert!(matches!(
            send(vec![String::new()], Vec::new()),
            Err(EngineError::Send(SendError::NothingToSend))
        ));
        assert!(matches!(
            send(Vec::new(), vec!["javascript:alert(1)".to_owned()]),
            Err(EngineError::Send(SendError::BadUrl))
        ));
        device.assert_silent();
    }

    #[test]
    fn events_keep_their_json_spelling() {
        let event = Event::Progress {
            id: 3,
            bytes_done: 1,
            bytes_total: 2,
            current_name: None,
            seconds_left: Some(4),
        };
        assert_eq!(
            event.to_json(),
            r#"{"event":"progress","id":3,"bytes_done":1,"bytes_total":2,"seconds_left":4}"#
        );
        let outcome = Outcome::Cancelled(CancelReason::Timeout);
        let event = ended(1, "send", None, None, outcome);
        assert_eq!(
            event.to_json(),
            r#"{"event":"ended","id":1,"direction":"send","state":"cancelled","reason":"timeout","files":[],"texts":[],"urls":[]}"#
        );
        let peer = Peer {
            device_id: "ab".to_owned(),
            name: "a\0b".to_owned(),
            os: Os::Windows,
            auto_accept: false,
            allow_control: false,
            custom_name: None,
        };
        let json = pairing_event(None, Ok(peer)).to_json();
        assert_eq!(
            json,
            r#"{"event":"paired","device_id":"ab","name":"a\u0000b","os":"windows","auto_accept":false}"#
        );
        assert!(!json.contains('\0'));
    }

    #[test]
    fn every_failure_has_a_reason_code() {
        let cases = [
            (Failure::NotAccepting, "not_accepting"),
            (Failure::Refused(RejectReason::InsufficientStorage), "insufficient_storage"),
            (Failure::Refused(RejectReason::NotAllowed), "not_allowed"),
            (Failure::Refused(RejectReason::InvalidAsk), "invalid_ask"),
            (Failure::Protocol("rule"), "protocol"),
            (Failure::InvalidAsk("rule"), "invalid_ask"),
            (Failure::AskTooLarge(1), "ask_too_large"),
            (Failure::NoRandomness, "internal"),
            (Failure::AckFailed, "ack_failed"),
        ];
        for (failure, code) in cases {
            assert_eq!(failure_reason(&failure), code);
        }
        assert_eq!(pairing_reason(&PairingError::CodeExpired), "code_expired");
        assert_eq!(pairing_reason(&PairingError::CodeInvalidated), "code_invalidated");
        assert_eq!(pairing_reason(&PairingError::InvalidCode), "invalid_code");
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().expect("socket address")
    }

    #[test]
    fn dialling_tries_ipv4_first_and_keeps_the_resolver_order_in_each_family() {
        let resolved = [
            addr("[fe80::a:b:c:d]:60105"),
            addr("192.0.2.7:60105"),
            addr("[fd00::1]:60105"),
            addr("10.0.0.2:60105"),
        ];
        assert_eq!(
            dial_order(resolved),
            [resolved[1], resolved[3], resolved[0], resolved[2]],
        );
        assert_eq!(dial_order([resolved[0], resolved[2]]), [resolved[0], resolved[2]]);
        assert!(dial_order([]).is_empty());
    }

    /// No loopback address drops a SYN on every platform, so the blackhole is a connector that
    /// records the limit it was given and fails, as a timed-out connect would.
    #[test]
    fn only_the_last_address_gets_the_whole_connect_limit() {
        let addrs = dial_order([addr("[fe80::1]:1"), addr("192.0.2.1:1"), addr("[fe80::2]:1")]);
        let mut tried = Vec::new();
        let result = try_each(&addrs, &Cancel::new(), |addr, limit| {
            tried.push((addr, limit));
            Err::<(), _>(TransportError::Io(io::ErrorKind::TimedOut.into()))
        });
        assert!(result.is_err());
        assert_eq!(
            tried,
            [
                (addrs[0], SPARE_CONNECT_LIMIT),
                (addrs[1], SPARE_CONNECT_LIMIT),
                (addrs[2], transport::HANDSHAKE_TIMEOUT),
            ],
        );
        assert!(SPARE_CONNECT_LIMIT < transport::HANDSHAKE_TIMEOUT);

        let mut limits = Vec::new();
        let one = try_each(&addrs[..1], &Cancel::new(), |_, limit| {
            limits.push(limit);
            Ok(())
        });
        assert!(one.is_ok());
        assert_eq!(limits, [transport::HANDSHAKE_TIMEOUT]);
    }

    #[test]
    fn dialling_stops_at_the_first_address_that_works() {
        let addrs = [addr("[::1]:1"), addr("127.0.0.1:2"), addr("127.0.0.1:3")];
        let mut tried = Vec::new();
        let result = try_each(&addrs, &Cancel::new(), |addr, _| {
            tried.push(addr);
            if addr == addrs[1] {
                Ok(addr)
            } else {
                Err(TransportError::Io(io::ErrorKind::TimedOut.into()))
            }
        });
        assert_eq!(result.expect("second address"), addrs[1]);
        assert_eq!(tried, addrs[..2]);
    }

    #[test]
    fn a_cancelled_dial_tries_nothing() {
        let cancel = Cancel::new();
        cancel.request();
        let result = try_each(&[addr("127.0.0.1:1")], &cancel, |_, _| -> Result<(), _> {
            panic!("a cancelled dial must not connect")
        });
        assert!(result.is_err());
    }

    #[test]
    fn a_dial_passes_a_refused_address_and_reaches_the_peer() {
        let refused =
            std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).expect("port");
        let (working, peer, done) = silent_peer();
        let identity = Identity::load_or_create(&mut MemorySecretStore::default()).expect("identity");
        let started = Instant::now();
        let conn = try_each(&[refused, working], &Cancel::new(), |addr, limit| {
            transport::connect_within(addr, &identity, PeerPolicy::AnyValid, limit)
        });
        let elapsed = started.elapsed();
        assert!(conn.is_ok(), "the working address must be reached");
        // Windows retries a refused loopback SYN for about 2 s, macOS fails at once; either
        // way the refused address ends within its spare limit, far from the full one.
        assert!(elapsed < SPARE_CONNECT_LIMIT + Duration::from_secs(2), "took {elapsed:?}");
        drop(conn);
        let _ = done.send(());
        peer.join().expect("peer thread");
    }

    mod control {
        use super::*;
        use crate::input::Button;

        fn control_request(target: &Node) -> ControlRequest {
            ControlRequest {
                host: "127.0.0.1".to_owned(),
                port: target.engine().port(),
                device_id: target.engine().device_id().to_owned(),
            }
        }

        /// A controlled `mac` whose input sink collects into the returned list.
        fn controllable(mac: &Node) -> Arc<Mutex<Vec<(u64, InputEvent)>>> {
            let inputs = Arc::new(Mutex::new(Vec::new()));
            let into = Arc::clone(&inputs);
            mac.engine().set_input_sink(Some(Arc::new(move |id, event| into.lock().unwrap().push((id, event)))));
            mac.engine().set_controllable(true);
            inputs
        }

        #[test]
        fn a_paired_device_that_allows_it_takes_input_and_hears_the_end() {
            let scratch = Scratch::new("control");
            let (pc, mac) = (node(&scratch, "pc"), node(&scratch, "mac"));
            paired_pair(&pc, &mac);
            let inputs = controllable(&mac);

            pc.engine().look_up(pc.look_up_request(&mac)).expect("look up");
            assert_eq!(pc.wait("looked_up")["control"], false);
            mac.engine().set_allow_control(pc.engine().device_id(), true).expect("allow");
            pc.engine().look_up(pc.look_up_request(&mac)).expect("look up");
            assert_eq!(pc.wait("looked_up")["control"], true);

            let (id, controller) = pc.engine().control(control_request(&mac)).expect("control");
            let started = mac.wait("control_started");
            assert_eq!(started["device_id"], pc.engine().device_id());
            assert_eq!(started["direction"], "controlled");
            let accepted = pc.wait("control_started");
            assert_eq!((accepted["id"].as_u64(), &accepted["direction"]), (Some(id), &json!("controlling")));
            let controlled = id_of(&started);
            assert!(controller.send(InputEvent::Key { usage: 0x04, down: true }));
            assert!(controller.send(InputEvent::Button { button: Button::Left, down: true }));
            assert!(controller.send(InputEvent::Button { button: Button::Left, down: false }));
            let deadline = Instant::now() + WAIT;
            while inputs.lock().unwrap().len() < 3 && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            drop(controller);

            let ended = pc.wait("control_ended");
            assert_eq!((ended["id"].as_u64(), &ended["direction"]), (Some(id), &json!("controlling")));
            assert_eq!((&ended["state"], &ended["reason"]), (&json!("cancelled"), &json!("user")));
            let ended = mac.wait("control_ended");
            assert_eq!(id_of(&ended), controlled);
            assert_eq!((&ended["direction"], &ended["state"]), (&json!("controlled"), &json!("cancelled")));
            assert_eq!(
                *inputs.lock().unwrap(),
                vec![
                    (controlled, InputEvent::Key { usage: 0x04, down: true }),
                    (controlled, InputEvent::Button { button: Button::Left, down: true }),
                    (controlled, InputEvent::Button { button: Button::Left, down: false }),
                    (controlled, InputEvent::Key { usage: 0x04, down: false }),
                ]
            );
        }

        #[test]
        fn without_allow_control_or_an_input_sink_the_session_is_refused() {
            let scratch = Scratch::new("control-refused");
            let (pc, mac) = (node(&scratch, "pc"), node(&scratch, "mac"));
            paired_pair(&pc, &mac);
            mac.engine().set_controllable(true);
            mac.engine().set_allow_control(pc.engine().device_id(), true).expect("allow");
            // No input sink yet.
            let (id, _controller) = pc.engine().control(control_request(&mac)).expect("control");
            let ended = pc.wait("control_ended");
            assert_eq!(id_of(&ended), id);
            assert_eq!((&ended["state"], &ended["reason"]), (&json!("failed"), &json!("not_allowed")));

            controllable(&mac);
            mac.engine().set_allow_control(pc.engine().device_id(), false).expect("allow");
            pc.engine().control(control_request(&mac)).expect("control");
            assert_eq!(pc.wait("control_ended")["reason"], "not_allowed");
            assert!(matches!(
                mac.engine().set_allow_control(&"b".repeat(64), true),
                Err(EngineError::UnknownId)
            ));
        }

        #[test]
        fn the_controlled_side_ends_it_with_cancel_and_stop_ends_what_runs() {
            let scratch = Scratch::new("control-cancel");
            let (pc, mut mac) = (node(&scratch, "pc"), node(&scratch, "mac"));
            paired_pair(&pc, &mac);
            controllable(&mac);
            mac.engine().set_allow_control(pc.engine().device_id(), true).expect("allow");

            let (_, controller) = pc.engine().control(control_request(&mac)).expect("control");
            let started = id_of(&mac.wait("control_started"));
            mac.engine().cancel(started).expect("cancel");
            assert_eq!(mac.wait("control_ended")["reason"], "user");
            assert_eq!(pc.wait("control_ended")["reason"], "user");
            drop(controller);

            let (_, _controller) = pc.engine().control(control_request(&mac)).expect("control");
            mac.wait("control_started");
            mac.engine.take().expect("running").stop();
            assert_eq!(pc.wait("control_ended")["state"], "cancelled");
        }

        #[test]
        fn turning_the_switch_off_or_removing_the_device_ends_its_session() {
            let scratch = Scratch::new("control-switch");
            let (pc, mac) = (node(&scratch, "pc"), node(&scratch, "mac"));
            paired_pair(&pc, &mac);
            controllable(&mac);
            let pc_id = pc.engine().device_id().to_owned();
            mac.engine().set_allow_control(&pc_id, true).expect("allow");

            let (_, _controller) = pc.engine().control(control_request(&mac)).expect("control");
            mac.wait("control_started");
            mac.engine().set_allow_control(&pc_id, false).expect("switch off");
            assert_eq!(mac.wait("control_ended")["state"], "cancelled");
            assert_eq!(pc.wait("control_ended")["state"], "cancelled");

            mac.engine().set_allow_control(&pc_id, true).expect("allow");
            let (_, _controller) = pc.engine().control(control_request(&mac)).expect("control");
            mac.wait("control_started");
            mac.engine().forget_peer(&pc_id).expect("forget");
            assert_eq!(mac.wait("control_ended")["state"], "cancelled");
            assert_eq!(pc.wait("control_ended")["state"], "cancelled");
        }

        #[test]
        fn a_malformed_control_request_is_refused_before_dialing() {
            let scratch = Scratch::new("control-malformed");
            let pc = node(&scratch, "pc");
            let request = ControlRequest { host: "127.0.0.1".to_owned(), port: 1, device_id: "abc".to_owned() };
            assert!(matches!(pc.engine().control(request), Err(EngineError::Invalid(_))));
        }
    }
}
