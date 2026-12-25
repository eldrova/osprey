//! The transfer session (docs/protocol.md sections 5 and 6, FR-7, FR-9).
//!
//! One exchange runs on one connection: Discover, Ask, AskResponse, Data, Complete, Ack, or a
//! pairing exchange after Discover. The session owns the socket and the order of messages.
//! `send` and `receive` own the disk, and `pairing` owns the code.
//!
//! Sending device: `transport::connect`, then `discover`, then `send`. The two are separate
//! because the sender needs `DiscoverResponse.media` before it can build its manifest, and
//! pairing starts from `discover` as well.
//!
//! Receiving device: `Server::start` takes a `Listener` and a `Host`. Each accepted socket
//! gets its own thread, so a silent peer holds that thread and nothing else. While eight
//! handshakes run, the next peer waits in the kernel's backlog. That also spares its 10 s
//! handshake limit, which `Listener::accept` starts.
//!
//! Every wait has a limit from protocol section 8, and each limit is a total deadline, so a
//! peer that sends one byte at a time cannot outlast it.
//!
//! Either side stops a transfer through a `Cancel` token: the sender passes one to `send`, and
//! the receiver gets one in its `Prompt`. Data frames have no type, so a sender inside an item
//! puts a zero-length frame before its `Cancel` (protocol section 3). A receiver that sends
//! `Cancel` during Data then reads until the sender closes, because closing with data unread
//! makes TCP send a reset, which can destroy the `Cancel` on its way. Once `Complete` has
//! gone out or come in, a transfer can no longer be cancelled: the two sides could then end
//! as `cancelled` and `done`.
//!
//! Accepted text and links reach the host in `Outcome::Done`, through `Host::ended`. Nothing in
//! the core opens a link, or writes a text to the disk: what happens next is the UI's choice.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;

use crate::base64;
use crate::engine::PROGRESS_INTERVAL;
use crate::input::{self, Batch, Held, InputEvent};
use crate::pairing::{self, LocalDevice, PairStart, PairingError, PeerClaim, PendingCode};
use crate::png;
use crate::receive::{Delivered, Plan, ReceiveError, Receiver, Refusal};
use crate::send::{Manifest, Progress, SendError, Sender};
use crate::store::{Peer, PeerStore, StoreError};
pub use crate::transport::Cancel;
use crate::transport::{Connection, Listener, TransportError};
use crate::wire::{self, AckStatus, CancelReason, Item, Media, Message, Os, RejectReason, Trust, WireError};

/// The only protocol version.
pub const PROTOCOL_VERSION: u32 = 1;
/// Handshakes running at once. A further peer waits in the backlog until one ends.
pub const MAX_HANDSHAKES: usize = 8;
/// Handshakes running at once from one address. A further connection from it is closed at
/// once, so one address never holds every place, and its extra sockets leave the backlog. Four,
/// not two: one device's look-up, direct try and send can overlap, and a third would be reset.
pub const HANDSHAKES_PER_ADDRESS: usize = 4;
/// Exchanges running at once, past the handshake. Any LAN peer can finish TLS, so without
/// this the handshake limit would bound nothing. A further peer is closed.
pub const MAX_SESSIONS: usize = 16;
/// Of those, the most that unpaired peers hold. Any peer on the network can be unpaired, so
/// the rest stay for paired ones.
pub const MAX_UNPAIRED_SESSIONS: usize = 8;
/// Limit for `DiscoverResponse`, and for `Discover` on the receiving side.
pub const DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the receiver waits for `Ask` or `PairStart` after `DiscoverResponse`.
pub const FIRST_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `DISCOVER_TIMEOUT` for an unpaired peer. Every sender writes `Discover` first.
pub const UNPAIRED_DISCOVER_TIMEOUT: Duration = Duration::from_secs(2);
/// `FIRST_REQUEST_TIMEOUT` for an unpaired peer. A sender builds its list of items between
/// `DiscoverResponse` and Ask, which walks the disk, so this leaves room for a large folder.
pub const UNPAIRED_FIRST_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a person has to answer an Ask.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(60);
/// Limit for each data frame on the receiver, and for write progress on the sender.
pub const DATA_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the sender waits for `Ack` after `Complete`.
pub const ACK_TIMEOUT: Duration = Duration::from_secs(30);
/// What each declared item adds to `ACK_TIMEOUT`, as the receiver moves and closes them first.
pub const ACK_TIME_PER_ITEM: Duration = Duration::from_millis(10);
/// How long the controlled side waits for the next frame of a control session. The
/// controlling side sends a heartbeat every `input::HEARTBEAT_MS`, so this is several missed.
pub const CONTROL_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// How many input events wait for the controlling side's writer before newer ones are dropped.
pub const CONTROL_QUEUE: usize = 4096;

/// How long a receiver reads on after sending `Cancel` during Data. The sender stops within
/// the 2 s that protocol section 5.9 gives it, so this gives it the same.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// How often an open prompt looks for a closed connection or a `Cancel`.
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Write limit for a `Cancel` a person asked for. The peer may have stopped reading, and the
/// person should not wait for it.
const CANCEL_WRITE_LIMIT: Duration = Duration::from_secs(1);
/// Pause after `accept` fails, for example when the process is out of file descriptors.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

const MAX_NAME_LEN: usize = 255;
const MAX_ITEM_ID_LEN: usize = 32;
const MAX_PREVIEW_JPEG: usize = 65_536;

#[derive(Debug, Clone, Copy)]
struct Limits {
    discover: Duration,
    first_request: Duration,
    unpaired_discover: Duration,
    unpaired_first_request: Duration,
    ask: Duration,
    data: Duration,
    ack: Duration,
    drain: Duration,
    control_idle: Duration,
    heartbeat: Duration,
    /// Every test client shares 127.0.0.1, so tests that hold many sockets raise this.
    handshakes_per_address: usize,
}

impl Limits {
    const DEFAULT: Limits = Limits {
        handshakes_per_address: HANDSHAKES_PER_ADDRESS,
        discover: DISCOVER_TIMEOUT,
        first_request: FIRST_REQUEST_TIMEOUT,
        unpaired_discover: UNPAIRED_DISCOVER_TIMEOUT,
        unpaired_first_request: UNPAIRED_FIRST_REQUEST_TIMEOUT,
        ask: ASK_TIMEOUT,
        data: DATA_TIMEOUT,
        ack: ACK_TIMEOUT,
        drain: DRAIN_TIMEOUT,
        control_idle: CONTROL_IDLE_TIMEOUT,
        heartbeat: Duration::from_millis(input::HEARTBEAT_MS),
    };

    fn ack_for(self, items: usize) -> Duration {
        let items = u32::try_from(items).unwrap_or(u32::MAX);
        self.ack.saturating_add(ACK_TIME_PER_ITEM.saturating_mul(items))
    }
}

/// This device as peers see it. `DiscoverResponse` and pairing are built from one value,
/// because pairing fails unless the two match byte for byte. `name` and `model` are 1 to 255
/// bytes, as section 5.3 requires of the other side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub device_id: String,
    pub name: String,
    pub model: String,
    pub os: Os,
    pub media: Media,
}

impl Device {
    /// The value to pass to `pairing::initiate`.
    pub fn local(&self) -> LocalDevice<'_> {
        LocalDevice { device_id: &self.device_id, name: &self.name, os: self.os }
    }
}

/// What `discover` learned about the receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub name: String,
    pub model: String,
    pub os: Os,
    pub trust: Trust,
    pub media: Media,
    /// False means `send` stops here, as section 5.3 requires.
    pub accepting: bool,
    /// The peer takes keyboard and mouse control from this device now (section 5.11).
    pub control: bool,
}

impl PeerInfo {
    /// The value to pass to `pairing::initiate`.
    pub fn claim(&self) -> PeerClaim<'_> {
        PeerClaim { name: &self.name, os: self.os }
    }
}

/// What to send.
#[derive(Debug)]
pub struct Outgoing {
    pub sender_name: String,
    pub manifest: Manifest,
    pub preview_jpeg: Option<String>,
}

/// How a session ended, spelled as docs/protocol.md section 6 spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Done,
    Declined,
    TimedOut,
    Cancelled,
    Failed,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Done => "done",
            State::Declined => "declined",
            State::TimedOut => "timed_out",
            State::Cancelled => "cancelled",
            State::Failed => "failed",
        }
    }
}

/// How a session ended, with what the UI needs to say about it.
#[derive(Debug)]
pub enum Outcome {
    /// `delivered` holds what arrived on the receiving side, and nothing on the sending side.
    Done { delivered: Delivered },
    Declined,
    TimedOut,
    Cancelled(CancelReason),
    Failed(Failure),
}

impl Outcome {
    pub fn state(&self) -> State {
        match self {
            Outcome::Done { .. } => State::Done,
            Outcome::Declined => State::Declined,
            Outcome::TimedOut => State::TimedOut,
            Outcome::Cancelled(_) => State::Cancelled,
            Outcome::Failed(_) => State::Failed,
        }
    }
}

/// Why a session failed. Displaying one never echoes a peer's text.
#[derive(Debug)]
pub enum Failure {
    /// The connection was lost, or a limit ran out.
    Connection(WireError),
    /// The peer broke the protocol.
    Protocol(&'static str),
    /// The receiver said it would not consider an Ask from this device.
    NotAccepting,
    /// The receiver takes no `image` item: it did not say `media.image`, as a build from before
    /// images does not.
    NoImages,
    /// One side refused the Ask for a reason other than a person declining.
    Refused(RejectReason),
    /// This device's own Ask breaks a rule of section 5.4.
    InvalidAsk(&'static str),
    /// The Ask does not fit one control frame. Send fewer files at once.
    AskTooLarge(u64),
    /// The system has no randomness for a transfer id.
    NoRandomness,
    /// The sender failed.
    Send(SendError),
    /// The receiver could not take the transfer.
    Refusal(Refusal),
    /// The receiver failed.
    Receive(ReceiveError),
    /// The peer store failed, so this device cannot tell who is paired.
    Store(StoreError),
    /// The receiver reported `Ack` with status `failed`.
    AckFailed,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Connection(err) => write!(f, "connection failed: {err}"),
            Failure::Protocol(rule) => write!(f, "protocol error: {rule}"),
            Failure::NotAccepting => write!(f, "the other device is not accepting from this one"),
            Failure::NoImages => write!(f, "the other device does not take images; it may need updating"),
            Failure::Refused(reason) => write!(f, "refused: {reason:?}"),
            Failure::InvalidAsk(rule) => write!(f, "cannot send: {rule}"),
            Failure::AskTooLarge(len) => write!(
                f,
                "too many items for one transfer: the list is {len} bytes and the limit is {} bytes",
                wire::MAX_FRAME_LEN
            ),
            Failure::NoRandomness => write!(f, "no system randomness"),
            Failure::Send(err) => write!(f, "{err}"),
            Failure::Refusal(err) => write!(f, "{err}"),
            Failure::Receive(err) => write!(f, "{err}"),
            Failure::Store(err) => write!(f, "peer store failed: {err}"),
            Failure::AckFailed => write!(f, "the other device could not finish the transfer"),
        }
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Failure::Connection(err) => Some(err),
            Failure::Send(err) => Some(err),
            Failure::Refusal(err) => Some(err),
            Failure::Receive(err) => Some(err),
            Failure::Store(err) => Some(err),
            _ => None,
        }
    }
}

impl From<WireError> for Failure {
    fn from(err: WireError) -> Self {
        match err {
            WireError::Io(_) => Failure::Connection(err),
            // serde's text can quote the peer's bytes.
            WireError::Json(_) => Failure::Protocol("malformed control frame"),
            WireError::InvalidMessage(rule) => Failure::Protocol(rule),
            WireError::EmptyFrame => Failure::Protocol("empty frame"),
            WireError::FrameTooLarge(_) => Failure::Protocol("oversize frame"),
        }
    }
}

impl From<Failure> for Outcome {
    fn from(failure: Failure) -> Self {
        Outcome::Failed(failure)
    }
}

impl From<WireError> for Outcome {
    fn from(err: WireError) -> Self {
        Outcome::Failed(err.into())
    }
}

/// A `Cancel` that carries a timeout ends in `timed_out`, because the two timers of one Ask
/// run a moment apart, and whichever fires first must not leave the other side `cancelled`.
fn cancelled(reason: CancelReason) -> Outcome {
    match reason {
        CancelReason::Timeout => Outcome::TimedOut,
        reason => Outcome::Cancelled(reason),
    }
}

fn send_message(conn: &mut Connection, message: &Message) -> Result<(), WireError> {
    wire::write_message(conn, message)?;
    conn.flush().map_err(WireError::Io)
}

/// Tells the peer why this ends. Best effort, because the connection may be why.
fn tell(conn: &mut Connection, reason: CancelReason) {
    let _ = send_message(conn, &Message::Cancel { reason });
}

/// Tells the peer why this ends, from a sender in the Data phase. While the peer expects a
/// data frame, a bare `Cancel` would land in its file.
fn tell_during_data(conn: &mut Connection, in_item: bool, reason: CancelReason) {
    if !in_item || wire::write_data_break(conn).is_ok() {
        tell(conn, reason);
    }
}

/// Ends on the local `Cancel`.
fn cancel_by_user(conn: &mut Connection, in_item: bool) -> Outcome {
    let _ = conn.set_io_timeout(Some(CANCEL_WRITE_LIMIT));
    tell_during_data(conn, in_item, CancelReason::User);
    Outcome::Cancelled(CancelReason::User)
}

fn read_by(conn: &mut Connection, deadline: Instant) -> Result<Message, WireError> {
    conn.set_read_deadline(Some(deadline));
    wire::read_control(conn)
}

/// Ends on a frame that could not be read. Only a frame that arrived whole and broke a rule
/// gets a `Cancel`, because writing to a lost or stalled connection could block.
fn read_failed(conn: &mut Connection, err: WireError) -> Outcome {
    read_failed_in_item(conn, false, err)
}

fn read_failed_in_item(conn: &mut Connection, in_item: bool, err: WireError) -> Outcome {
    if conn.cancel_requested() {
        return cancel_by_user(conn, in_item);
    }
    if !matches!(err, WireError::Io(_)) {
        tell_during_data(conn, in_item, CancelReason::Error);
    }
    err.into()
}

fn violation(conn: &mut Connection, rule: &'static str) -> Outcome {
    tell(conn, CancelReason::Error);
    Failure::Protocol(rule).into()
}

fn is_timeout(err: &WireError) -> bool {
    matches!(err, WireError::Io(err) if err.kind() == io::ErrorKind::TimedOut)
}

fn set_write_limit(conn: &mut Connection, limit: Duration) -> Result<(), Outcome> {
    conn.set_io_timeout(Some(limit)).map_err(|err| WireError::Io(err).into())
}

pub(crate) fn name_in_range(name: &str) -> bool {
    (1..=MAX_NAME_LEN).contains(&name.len())
}

/// Canonical lowercase 8-4-4-4-12 hex.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// A random version 4 uuid.
fn new_transfer_id() -> Result<String, Failure> {
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).map_err(|_| Failure::NoRandomness)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        id.push_str(&format!("{byte:02x}"));
    }
    Ok(id)
}

fn check_item(item: &Item) -> Result<(), &'static str> {
    if !(1..=MAX_ITEM_ID_LEN).contains(&item.id.len()) {
        return Err("an item id is out of range");
    }
    let (path, size, content, preview) = match item.kind.as_str() {
        "file" => (true, true, false, false),
        "dir" => (true, false, false, false),
        "text" => (false, true, false, true),
        "url" => (false, false, true, false),
        "image" => (false, true, false, false),
        _ => return Err("an item has an unknown kind"),
    };
    if item.path.is_some() != path {
        return Err("an item's path is missing or forbidden");
    }
    if item.size.is_some() != size {
        return Err("an item's size is missing or forbidden");
    }
    if item.content.is_some() != content {
        return Err("an item's content is missing or forbidden");
    }
    if item.preview.is_some() != preview {
        return Err("an item's preview is missing or forbidden");
    }
    if item.mtime.is_some() && !path {
        return Err("an item's mtime is forbidden");
    }
    if item.kind == "text" && item.size.is_some_and(|size| size > wire::MAX_TEXT_SIZE) {
        return Err("a text item is over its limit");
    }
    let image_size = png::HEADER_LEN as u64..=wire::MAX_IMAGE_SIZE;
    if item.kind == "image" && !item.size.is_some_and(|size| image_size.contains(&size)) {
        return Err("an image item's size is out of range");
    }
    if let Some(start) = &item.preview
        && (start.len() > wire::MAX_TEXT_PREVIEW || start.len() as u64 > item.size.unwrap_or(0))
    {
        return Err("a text item's preview is over its limit or longer than the text");
    }
    if let Some(url) = &item.content
        && !wire::is_valid_url(url)
    {
        return Err("a url item is over its limit or is not a clean http or https link");
    }
    Ok(())
}

/// The checks of section 5.4 that do not need the disk. `Plan::new` makes the rest: paths,
/// repeated ids and the total. Both sides run this, so a bad Ask fails where it is made.
fn check_ask(
    transfer_id: &str,
    sender_name: &str,
    items: &[Item],
    preview_jpeg: Option<&str>,
) -> Result<(), &'static str> {
    if !is_uuid(transfer_id) {
        return Err("transfer_id is not a uuid");
    }
    if !name_in_range(sender_name) {
        return Err("sender_name is out of range");
    }
    if items.is_empty() {
        return Err("no items");
    }
    items.iter().try_for_each(check_item)?;
    let text = items.iter().filter(|item| item.kind == "text");
    if text.filter_map(|item| item.size).sum::<u64>() > wire::MAX_ASK_TEXT {
        return Err("the text items are over their shared limit");
    }
    if items.len() > 1 && items.iter().any(|item| item.kind == "image") {
        return Err("an image item shares its Ask");
    }
    if let Some(preview) = preview_jpeg {
        let jpeg = base64::decode(preview).ok_or("preview_jpeg is not base64")?;
        if jpeg.len() > MAX_PREVIEW_JPEG || !jpeg.starts_with(&[0xff, 0xd8, 0xff]) {
            return Err("preview_jpeg is too large or not a JPEG");
        }
    }
    Ok(())
}

/// Runs `Discover` and `DiscoverResponse`. Start pairing or `send` from here.
pub fn discover(conn: &mut Connection) -> Result<PeerInfo, Outcome> {
    discover_within(Limits::DEFAULT, conn)
}

fn discover_within(limits: Limits, conn: &mut Connection) -> Result<PeerInfo, Outcome> {
    set_write_limit(conn, limits.discover)?;
    send_message(conn, &Message::Discover { version: PROTOCOL_VERSION })?;
    let reply = read_by(conn, Instant::now() + limits.discover);
    // Pairing may start long after this, once a person has typed the code. It sets its own
    // limits, and an expired deadline would fail its first read.
    conn.set_read_deadline(None);
    match reply.map_err(|err| read_failed(conn, err))? {
        Message::DiscoverResponse { version, name, model, os, trust, media, accepting, control } => {
            if version != PROTOCOL_VERSION {
                return Err(violation(conn, "DiscoverResponse has another version"));
            }
            if !name_in_range(&name) || !name_in_range(&model) {
                return Err(violation(conn, "DiscoverResponse has a name out of range"));
            }
            Ok(PeerInfo { name, model, os, trust, media, accepting, control })
        }
        Message::Cancel { reason } => Err(cancelled(reason)),
        _ => Err(violation(conn, "expected DiscoverResponse")),
    }
}

/// Runs Ask to Ack on a connection that has been through `discover`. `on_progress` runs after
/// each frame, on this thread. `cancel` stops the transfer at any point before `Complete`.
/// A write already blocked on a peer that stopped reading finishes first, or fails at the
/// 30 s write limit, and the outcome is `cancelled` either way.
pub fn send(
    conn: &mut Connection,
    peer: &PeerInfo,
    outgoing: Outgoing,
    cancel: &Cancel,
    on_progress: &mut dyn FnMut(Progress<'_>),
) -> Outcome {
    send_within(Limits::DEFAULT, conn, peer, outgoing, cancel, on_progress)
}

fn send_within(
    limits: Limits,
    conn: &mut Connection,
    peer: &PeerInfo,
    outgoing: Outgoing,
    cancel: &Cancel,
    on_progress: &mut dyn FnMut(Progress<'_>),
) -> Outcome {
    match run_send(limits, conn, peer, outgoing, cancel, on_progress) {
        Ok(()) => Outcome::Done { delivered: Delivered::default() },
        // A write that failed under a request to stop is that request, not a new failure.
        Err(Outcome::Failed(Failure::Connection(_)))
            if conn.cancel_requested() =>
        {
            Outcome::Cancelled(CancelReason::User)
        }
        Err(outcome) => outcome,
    }
}

fn run_send(
    limits: Limits,
    conn: &mut Connection,
    peer: &PeerInfo,
    outgoing: Outgoing,
    cancel: &Cancel,
    on_progress: &mut dyn FnMut(Progress<'_>),
) -> Result<(), Outcome> {
    if !peer.accepting {
        return Err(Failure::NotAccepting.into());
    }
    let Outgoing { sender_name, manifest, preview_jpeg } = outgoing;
    if manifest.has_image() && !peer.media.image {
        return Err(Failure::NoImages.into());
    }
    let transfer_id = new_transfer_id()?;
    check_ask(&transfer_id, &sender_name, manifest.items(), preview_jpeg.as_deref())
        .map_err(Failure::InvalidAsk)?;

    conn.watch_cancel(Some(cancel.clone()));
    if conn.cancel_requested() {
        return Err(cancel_by_user(conn, false));
    }
    set_write_limit(conn, limits.data)?;
    let ask = Message::Ask {
        transfer_id: transfer_id.clone(),
        sender_name,
        items: manifest.items().to_vec(),
        total_size: manifest.total_size(),
        preview_jpeg,
    };
    match send_message(conn, &ask) {
        // `write_frame` refuses it before writing, so the peer saw nothing.
        Err(WireError::FrameTooLarge(len)) => return Err(Failure::AskTooLarge(len).into()),
        sent => sent?,
    }
    drop(ask);

    await_accept(limits, conn)?;

    let items = manifest.items().len();
    let mut sender = Sender::new(manifest, Instant::now());
    send_data(limits, conn, &mut sender, on_progress)?;
    // Too late from here on: the receiver is about to move files into place.
    conn.watch_cancel(None);
    send_message(conn, &Message::Complete { transfer_id: transfer_id.clone() })?;
    await_ack(limits.ack_for(items), conn, &transfer_id)
}

fn await_accept(limits: Limits, conn: &mut Connection) -> Result<(), Outcome> {
    match read_by(conn, Instant::now() + limits.ask) {
        Ok(Message::AskResponse { accepted: true, .. }) => Ok(()),
        Ok(Message::AskResponse { reason: Some(RejectReason::Declined), .. }) => Err(Outcome::Declined),
        Ok(Message::AskResponse { reason: Some(reason), .. }) => Err(Failure::Refused(reason).into()),
        Ok(Message::Cancel { reason }) => Err(cancelled(reason)),
        Ok(_) => Err(violation(conn, "expected AskResponse")),
        Err(err) if is_timeout(&err) => {
            tell(conn, CancelReason::Timeout);
            Err(Outcome::TimedOut)
        }
        Err(err) => Err(read_failed(conn, err)),
    }
}

/// Sends every item. One TLS stream cannot be read and written from two threads, so it looks
/// for an incoming frame between frames, without waiting.
fn send_data(
    limits: Limits,
    conn: &mut Connection,
    sender: &mut Sender,
    on_progress: &mut dyn FnMut(Progress<'_>),
) -> Result<(), Outcome> {
    loop {
        if conn.cancel_requested() {
            return Err(cancel_by_user(conn, sender.in_item()));
        }
        if conn.poll_incoming().map_err(WireError::Io)? {
            let frame = read_by(conn, Instant::now() + limits.data);
            return Err(match frame {
                Ok(Message::Cancel { reason }) => cancelled(reason),
                Ok(_) => {
                    tell_during_data(conn, sender.in_item(), CancelReason::Error);
                    Failure::Protocol("a control frame during Data").into()
                }
                Err(err) => read_failed_in_item(conn, sender.in_item(), err),
            });
        }
        match sender.step(conn) {
            Ok(true) => on_progress(sender.progress(Instant::now())),
            Ok(false) => return Ok(()),
            // A frame that could not be written is the connection, and a frame can be left
            // part written, so nothing more can be said.
            Err(SendError::Wire(err)) => return Err(Failure::Connection(err).into()),
            Err(err) => {
                tell_during_data(conn, sender.in_item(), CancelReason::Error);
                return Err(Failure::Send(err).into());
            }
        }
    }
}

fn await_ack(limit: Duration, conn: &mut Connection, transfer_id: &str) -> Result<(), Outcome> {
    match read_by(conn, Instant::now() + limit) {
        Ok(Message::Ack { transfer_id: acked, status }) if acked == transfer_id => match status {
            AckStatus::Ok => Ok(()),
            AckStatus::Failed => Err(Failure::AckFailed.into()),
        },
        Ok(Message::Cancel { reason }) => Err(cancelled(reason)),
        Ok(_) => Err(violation(conn, "expected Ack for this transfer")),
        Err(err) => Err(read_failed(conn, err)),
    }
}

/// An Ask waiting for a person. The UI builds its Incoming state from this.
#[derive(Debug)]
pub struct Prompt {
    /// Tells this exchange from every other one on this `Server`. A peer picks `transfer_id`,
    /// so two peers can claim the same one, and only this can be a key.
    pub exchange: u64,
    pub transfer_id: String,
    /// The fingerprint TLS verified, not a claim of the peer.
    pub device_id: String,
    pub sender_name: String,
    pub trust: Trust,
    pub items: Vec<Item>,
    pub total_size: u64,
    pub preview_jpeg: Option<String>,
    /// Stops this transfer from the moment of the Ask until `Complete` arrives. It ends with
    /// `Outcome::Cancelled`, reported through `ended`.
    pub cancel: Cancel,
}

enum Decision {
    Accept,
    Decline,
}

/// The answer to one `Prompt`, from any thread. An answer after the prompt ended does nothing.
#[derive(Debug)]
pub struct Answer {
    reply: mpsc::Sender<Decision>,
}

impl Answer {
    pub fn accept(self) {
        let _ = self.reply.send(Decision::Accept);
    }

    pub fn decline(self) {
        let _ = self.reply.send(Decision::Decline);
    }
}

/// How one Ask ended on this device. Exchanges that never reached an Ask are not reported:
/// a peer that only asked who this device is has done nothing to show.
#[derive(Debug)]
pub struct Report {
    /// The `exchange` of the `Prompt` this ends, if the Ask got that far.
    pub exchange: u64,
    /// The fingerprint TLS verified.
    pub device_id: String,
    /// `None` when the Ask was too malformed to carry one.
    pub transfer_id: Option<String>,
    pub outcome: Outcome,
}

/// What a receiving device provides. The server calls these from session threads, at once on
/// several, so none of them may block.
pub trait Host: Send + Sync {
    fn device(&self) -> Device;

    /// True while the 10-minute visible mode is on.
    fn visible(&self) -> bool;

    /// True while this device cannot take another Ask, so it is refused as `busy`.
    fn busy(&self) -> bool;

    fn peers(&self) -> &Mutex<dyn PeerStore + Send>;

    /// The code on show, if any.
    fn pending_code(&self) -> Option<Arc<PendingCode>>;

    /// The folder received files go to.
    fn destination(&self) -> PathBuf;

    /// Shows an Ask. Keep `answer` and return. Dropping it leaves the Ask unanswered, so it
    /// times out. The prompt closes when `ended` reports its `transfer_id`.
    fn prompt(&self, prompt: Prompt, answer: Answer);

    /// A paired device with auto-accept on sent this Ask, so nobody is asked and data follows.
    /// `ended` reports its `transfer_id` as usual.
    fn auto_accepted(&self, prompt: Prompt);

    fn ended(&self, report: Report);

    /// Where an accepted transfer stands, at most once per `PROGRESS_INTERVAL`, the first data
    /// frame always. It comes only between the accept and `ended`, from the session's thread,
    /// so it cannot follow `ended`. A host that shows no progress leaves this out.
    fn progress(&self, _exchange: u64, _progress: Progress<'_>) {}

    fn pairing_ended(&self, result: Result<Peer, PairingError>);

    /// True while this device can be controlled at all: the app may post input events. Each
    /// peer also needs `Peer::allow_control`. A host without control leaves this out.
    fn can_be_controlled(&self) -> bool {
        false
    }

    /// A control session from `device_id` began. `cancel` ends it from this side.
    fn control_started(&self, _exchange: u64, _device_id: &str, _cancel: Cancel) {}

    /// One input event of control session `exchange`, on the session's thread, in order. A
    /// heartbeat never comes here, nor a release of what is not down, nor a button that goes
    /// down while down. A key that goes down while down is a key repeat. When the session
    /// ends, everything still held down comes up through here first. Must not block.
    fn control_input(&self, _exchange: u64, _event: InputEvent) {}

    /// A control session ended, after its last `control_input`.
    fn control_ended(&self, _exchange: u64, _device_id: &str, _outcome: &Outcome) {}
}

/// A counting semaphore. `Slot` gives its place back on drop, whichever way a thread ends.
struct Slots {
    limit: usize,
    state: Mutex<SlotState>,
    freed: Condvar,
}

#[derive(Default)]
struct SlotState {
    used: usize,
    closed: bool,
    #[cfg(test)]
    peak: usize,
}

struct Slot {
    slots: Arc<Slots>,
}

impl Slots {
    fn new(limit: usize) -> Arc<Slots> {
        Arc::new(Slots { limit, state: Mutex::default(), freed: Condvar::new() })
    }

    fn lock(&self) -> MutexGuard<'_, SlotState> {
        // A count stays valid even if another thread panicked while holding it.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn take(self: &Arc<Self>, state: &mut SlotState) -> Slot {
        state.used += 1;
        #[cfg(test)]
        {
            state.peak = state.peak.max(state.used);
        }
        Slot { slots: Arc::clone(self) }
    }

    /// Waits for a free place. `None` once `close` ran.
    fn acquire(self: &Arc<Self>) -> Option<Slot> {
        let mut state = self.lock();
        while state.used >= self.limit && !state.closed {
            state = self.freed.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        (!state.closed).then(|| self.take(&mut state))
    }

    fn try_acquire(self: &Arc<Self>) -> Option<Slot> {
        let mut state = self.lock();
        (state.used < self.limit).then(|| self.take(&mut state))
    }

    fn close(&self) {
        self.lock().closed = true;
        self.freed.notify_all();
    }

    fn is_closed(&self) -> bool {
        self.lock().closed
    }

    #[cfg(test)]
    fn peak(&self) -> usize {
        self.lock().peak
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.slots.lock().used -= 1;
        self.slots.freed.notify_one();
    }
}

/// Handshakes running per peer address. An address leaves the map with its last one.
#[derive(Default)]
struct Addresses {
    running: Mutex<HashMap<IpAddr, usize>>,
}

/// One running handshake from `ip`, counted until dropped.
struct Turn {
    addresses: Arc<Addresses>,
    ip: IpAddr,
}

impl Addresses {
    fn lock(&self) -> MutexGuard<'_, HashMap<IpAddr, usize>> {
        self.running.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn try_take(self: &Arc<Self>, ip: IpAddr, limit: usize) -> Option<Turn> {
        let mut running = self.lock();
        let count = running.entry(ip).or_insert(0);
        if *count >= limit {
            if *count == 0 {
                running.remove(&ip);
            }
            return None;
        }
        *count += 1;
        Some(Turn { addresses: Arc::clone(self), ip })
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut running = self.addresses.lock();
        if let Some(count) = running.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                running.remove(&self.ip);
            }
        }
    }
}

/// The session places past the handshake. An unpaired peer takes one of `MAX_UNPAIRED_SESSIONS`
/// as well, so strangers can never hold the places a paired peer needs.
struct Places {
    all: Arc<Slots>,
    unpaired: Arc<Slots>,
}

/// Held for the whole exchange. Dropping it gives both places back.
struct Place {
    _all: Slot,
    _unpaired: Option<Slot>,
}

impl Places {
    fn new() -> Arc<Places> {
        Arc::new(Places { all: Slots::new(MAX_SESSIONS), unpaired: Slots::new(MAX_UNPAIRED_SESSIONS) })
    }

    fn try_take(&self, paired: bool) -> Option<Place> {
        let unpaired = if paired { None } else { Some(self.unpaired.try_acquire()?) };
        Some(Place { _all: self.all.try_acquire()?, _unpaired: unpaired })
    }
}

/// The receives whose report went out but whose drain or temp folder removal still runs.
/// A device that stops waits for them, because its process ends once `stop` returns, and a
/// temp folder left in the destination stays there on macOS.
#[derive(Clone, Default)]
pub struct Lingering(Arc<(Mutex<usize>, Condvar)>);

/// Held from before a report until its cleanup is done. Dropping it counts the cleanup done.
struct Linger(Lingering);

impl Lingering {
    fn count(&self) -> MutexGuard<'_, usize> {
        self.0.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn hold(&self) -> Linger {
        *self.count() += 1;
        Linger(self.clone())
    }

    /// Waits until no cleanup is left or `deadline` passes. True when none is left.
    pub fn wait_until(&self, deadline: Instant) -> bool {
        let mut count = self.count();
        while *count > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            count = match self.0.1.wait_timeout(count, left) {
                Ok((count, _)) => count,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        true
    }
}

impl Drop for Linger {
    fn drop(&mut self) {
        *self.0.count() -= 1;
        self.0.0.1.notify_all();
    }
}

/// The accept loop of a receiving device. Stops on `stop` or drop. Exchanges already running
/// carry on to their end, because a transfer should not die with the listener.
pub struct Server {
    addr: SocketAddr,
    handshakes: Arc<Slots>,
    accept_thread: Option<JoinHandle<()>>,
    lingering: Lingering,
}

impl Server {
    /// Starts accepting on its own thread. While idle, that thread is blocked in `accept`.
    pub fn start(listener: Listener, host: Arc<dyn Host>) -> Result<Server, TransportError> {
        Server::start_within(Limits::DEFAULT, listener, host)
    }

    fn start_within(
        limits: Limits,
        listener: Listener,
        host: Arc<dyn Host>,
    ) -> Result<Server, TransportError> {
        let addr = listener.local_addr()?;
        let handshakes = Slots::new(MAX_HANDSHAKES);
        let loop_slots = Arc::clone(&handshakes);
        let lingering = Lingering::default();
        let loop_lingering = lingering.clone();
        let accept_thread = thread::Builder::new()
            .name("osprey-accept".to_owned())
            .spawn(move || accept_loop(limits, listener, host, loop_slots, loop_lingering))?;
        Ok(Server { addr, handshakes, accept_thread: Some(accept_thread), lingering })
    }

    /// The cleanups of receives that already reported. They outlive the server, so take this
    /// before stopping it.
    pub fn lingering(&self) -> Lingering {
        self.lingering.clone()
    }

    /// The bound address. The advertised port comes from here.
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stops accepting. New peers are refused by the closed socket.
    pub fn stop(self) {}

    fn shut_down(&mut self) {
        self.handshakes.close();
        // `accept` has no timeout, so a connection is what wakes it. Without one the thread
        // stays blocked, and joining it would hang.
        let woke = TcpStream::connect_timeout(&wake_address(self.addr), Duration::from_secs(1));
        if let Some(thread) = self.accept_thread.take()
            && woke.is_ok()
        {
            let _ = thread.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shut_down();
    }
}

fn wake_address(bound: SocketAddr) -> SocketAddr {
    let ip = match bound.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, bound.port())
}

/// Whether a connection from `ip` may come from the local network: loopback, the private IPv4
/// ranges, link-local, or IPv6 unique-local. Carrier-grade NAT (100.64.0.0/10, also what
/// Tailscale uses) and every public address are refused. `ip` is canonical, so an IPv4-mapped
/// IPv6 address arrives as IPv4.
fn is_local_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unicast_link_local() || ip.is_unique_local(),
    }
}

fn accept_loop(
    limits: Limits,
    listener: Listener,
    host: Arc<dyn Host>,
    handshakes: Arc<Slots>,
    lingering: Lingering,
) {
    let sessions = Places::new();
    let addresses = Arc::new(Addresses::default());
    let mut next_exchange = 0;
    // The place comes first, so a peer that has to wait does it in the backlog, before
    // `accept` starts its handshake limit.
    while let Some(handshake) = handshakes.acquire() {
        let Ok(incoming) = listener.accept() else {
            if !handshakes.is_closed() {
                thread::sleep(ACCEPT_RETRY);
            }
            continue;
        };
        if handshakes.is_closed() {
            return;
        }
        // Dropping `incoming` closes it, and the place goes back with `handshake`.
        let ip = incoming.peer_addr().ip().to_canonical();
        // Osprey is for the local network: a peer from a routable address (a VPN, a hotel's
        // public addressing, a forwarded port) never reaches the TLS handshake.
        if !is_local_peer(ip) {
            continue;
        }
        let Some(turn) = addresses.try_take(ip, limits.handshakes_per_address) else {
            continue;
        };
        let host = Arc::clone(&host);
        let sessions = Arc::clone(&sessions);
        let lingering = lingering.clone();
        let number = next_exchange;
        next_exchange += 1;
        let spawned = thread::Builder::new().name("osprey-session".to_owned()).spawn(move || {
            let connection = incoming.handshake();
            // The fingerprint TLS verified decides, and a store that cannot be read pins nobody.
            let session = connection.ok().and_then(|connection| {
                let paired = matches!(lookup(&*host, connection.peer_fingerprint()), Ok(Some(_)));
                Some((connection, paired, sessions.try_take(paired)?))
            });
            drop((handshake, turn));
            if let Some((connection, paired, _place)) = session {
                serve_connection(limits, connection, &*host, number, paired, &lingering);
            }
        });
        // A failed spawn drops the closure, which closes the socket and frees the place.
        drop(spawned);
    }
}

/// What follows the report of a transfer that ended early. Neither may delay it, as a user is
/// waiting for the report, and a peer has 2 s to give it.
#[derive(Default)]
struct Cleanup {
    /// This side sent `Cancel` during Data, so `drain` is owed. It can use its whole limit.
    drain: bool,
    /// Dropping it removes the temp folder, which can take seconds with thousands of files.
    receiver: Option<Box<Receiver>>,
}

enum Exchange {
    /// Nothing the user needs to hear about.
    Quiet,
    Transfer { transfer_id: Option<String>, outcome: Outcome, cleanup: Cleanup },
    Pairing(Result<Peer, PairingError>),
    Control(Outcome),
}

fn serve_connection(
    limits: Limits,
    mut conn: Connection,
    host: &dyn Host,
    number: u64,
    paired: bool,
    lingering: &Lingering,
) {
    let device_id = conn.peer_fingerprint().to_owned();
    match exchange(limits, &mut conn, host, number, paired) {
        Exchange::Quiet => {}
        Exchange::Transfer { transfer_id, outcome, cleanup } => {
            // Counted before the report, so a `stop` that sees every transfer reported also
            // sees this cleanup.
            let linger = (cleanup.drain || cleanup.receiver.is_some()).then(|| lingering.hold());
            host.ended(Report { exchange: number, device_id, transfer_id, outcome });
            if cleanup.drain {
                drain(limits, &mut conn);
            }
            drop(cleanup.receiver);
            drop(linger);
        }
        Exchange::Pairing(result) => host.pairing_ended(result),
        Exchange::Control(outcome) => host.control_ended(number, &device_id, &outcome),
    }
}

fn lookup(host: &dyn Host, device_id: &str) -> Result<Option<Peer>, StoreError> {
    host.peers().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(device_id)
}

/// What the peer may do here, read once at `Discover`. The name, the close after
/// `DiscoverResponse` and the frame limit all follow from one reading, because pairing fails
/// unless the name sent here is the one pairing uses.
#[derive(Debug, Clone, Copy)]
struct Standing {
    paired: bool,
    visible: bool,
    pairing: bool,
    /// Paired, with control allowed, and the host can be controlled now.
    control: bool,
}

impl Standing {
    fn read(host: &dyn Host, device_id: &str) -> Result<Standing, StoreError> {
        let peer = lookup(host, device_id)?;
        Ok(Standing {
            paired: peer.is_some(),
            visible: host.visible(),
            pairing: host.pending_code().is_some(),
            control: peer.is_some_and(|peer| peer.allow_control) && host.can_be_controlled(),
        })
    }

    /// May send an Ask that reaches the checks of section 5.4.
    fn may_ask(self) -> bool {
        self.paired || self.visible
    }

    /// May go on past `DiscoverResponse`, to an Ask or to pairing, so it hears the real name.
    fn welcome(self) -> bool {
        self.may_ask() || self.pairing
    }
}

/// The name and model a stranger hears: the first 8 characters of the device id, which the
/// TXT `id` already carries, and what both apps show for a device with no name.
fn placeholder(device_id: &str) -> String {
    device_id.chars().take(8).collect()
}

/// Runs everything up to `Ask` or `PairStart`, then hands over. `paired` is the standing at
/// the handshake, which sets the wait for `Discover`.
fn exchange(limits: Limits, conn: &mut Connection, host: &dyn Host, number: u64, paired: bool) -> Exchange {
    let discover = if paired { limits.discover } else { limits.unpaired_discover };
    if conn.set_io_timeout(Some(discover)).is_err() {
        return Exchange::Quiet;
    }
    let version = match read_by(conn, Instant::now() + discover) {
        Ok(Message::Discover { version }) => version,
        Ok(_) => {
            tell(conn, CancelReason::Error);
            return Exchange::Quiet;
        }
        Err(err) => {
            read_failed(conn, err);
            return Exchange::Quiet;
        }
    };
    if version != PROTOCOL_VERSION {
        tell(conn, CancelReason::Version);
        return Exchange::Quiet;
    }

    // The peer's fingerprint decides, never a claim, and it is decided again at Ask.
    let device = host.device();
    let Ok(standing) = Standing::read(host, conn.peer_fingerprint()) else {
        tell(conn, CancelReason::Error);
        return Exchange::Quiet;
    };
    // A stranger that can neither ask nor pair learns only what the TXT `id` already says.
    let (name, model) = if standing.welcome() {
        (device.name.clone(), device.model.clone())
    } else {
        (placeholder(&device.device_id), placeholder(&device.device_id))
    };
    let response = Message::DiscoverResponse {
        version: PROTOCOL_VERSION,
        name,
        model,
        os: device.os,
        trust: if standing.paired { Trust::Paired } else { Trust::Unpaired },
        media: device.media,
        accepting: standing.may_ask(),
        control: standing.control,
    };
    if send_message(conn, &response).is_err() {
        return Exchange::Quiet;
    }
    // A stranger with nothing to do here gets as long as it had for `Discover`: an Ask could
    // only be refused and pairing needs a code, so its place soon goes to someone else.
    let first_request = match (standing.paired, standing.welcome()) {
        (true, _) => limits.first_request,
        (false, true) => limits.unpaired_first_request,
        (false, false) => limits.unpaired_discover,
    };
    conn.set_read_deadline(Some(Instant::now() + first_request));
    // Only a peer that may ask can send a frame the size of an Ask, and the limit is checked
    // from the header, before decoding buffers the frame many times over.
    let limit = if standing.may_ask() { wire::MAX_FRAME_LEN } else { wire::MAX_CONTROL_LEN };
    let body = match wire::read_frame_up_to(conn, limit) {
        Ok(body) => body,
        // Closing here is normal: a sender may only have asked who this device is.
        Err(WireError::Io(_)) => return Exchange::Quiet,
        Err(err) => {
            read_failed(conn, err);
            return Exchange::Quiet;
        }
    };
    match wire::decode_message(&body) {
        Ok(Message::Ask { transfer_id, sender_name, items, total_size, preview_jpeg }) => {
            let ask = Ask { transfer_id, sender_name, items, total_size, preview_jpeg };
            // A refused Ask can carry anything here, and the UI shows only what it can match.
            let transfer_id = Some(ask.transfer_id.clone()).filter(|id| is_uuid(id));
            let mut cleanup = Cleanup::default();
            let outcome = handle_ask(limits, conn, host, number, ask, &mut cleanup);
            Exchange::Transfer { transfer_id, outcome, cleanup }
        }
        // A peer that heard the placeholder would fail key confirmation and spend an attempt.
        Ok(Message::PairStart { .. }) if !standing.welcome() => {
            tell(conn, CancelReason::Error);
            Exchange::Quiet
        }
        Ok(Message::PairStart { pake_msg, name, os }) => {
            let start = PairStart { pake_msg: &pake_msg, name: &name, os };
            pair(conn, host, &device, start)
        }
        Ok(Message::ControlStart {}) => {
            // Decided again from the store and the host, as an Ask is: either may have changed
            // since `Discover`.
            let allowed = Standing::read(host, conn.peer_fingerprint()).is_ok_and(|now| now.control);
            if !allowed {
                let refusal = Message::ControlResponse { accepted: false, reason: Some(RejectReason::NotAllowed) };
                let _ = send_message(conn, &refusal);
                return Exchange::Quiet;
            }
            if send_message(conn, &Message::ControlResponse { accepted: true, reason: None }).is_err() {
                return Exchange::Quiet;
            }
            Exchange::Control(receive_control(limits, conn, host, number))
        }
        Ok(Message::Cancel { .. }) => Exchange::Quiet,
        Err(_) if is_ask(&body) => {
            let outcome = refuse_malformed_ask(conn, host);
            Exchange::Transfer { transfer_id: None, outcome, cleanup: Cleanup::default() }
        }
        Ok(_) | Err(_) => {
            tell(conn, CancelReason::Error);
            Exchange::Quiet
        }
    }
}

/// The controlled side of section 5.11, after an accepted `ControlStart`: hands each event to
/// the host until a break and `Cancel`, a broken frame, a silent `CONTROL_IDLE_TIMEOUT` or the
/// host's own cancel, and then lets go of everything held.
fn receive_control(limits: Limits, conn: &mut Connection, host: &dyn Host, number: u64) -> Outcome {
    let cancel = Cancel::new();
    conn.watch_cancel(Some(cancel.clone()));
    let _ = conn.set_nodelay(true);
    let _ = set_write_limit(conn, CANCEL_WRITE_LIMIT);
    host.control_started(number, conn.peer_fingerprint(), cancel);
    let mut held = Held::default();
    let mut body = Vec::new();
    let outcome = loop {
        conn.set_read_deadline(Some(Instant::now() + limits.control_idle));
        match wire::read_frame_into(conn, &mut body) {
            Ok(()) => match input::decode_frame(&body) {
                Ok(events) => {
                    for event in events {
                        if event != InputEvent::Heartbeat && held.note(event) {
                            host.control_input(number, event);
                        }
                    }
                }
                Err(_) => break violation(conn, "a malformed input frame"),
            },
            // A break: the controlling side ends, and its `Cancel` follows.
            Err(WireError::EmptyFrame) => {
                break match read_by(conn, Instant::now() + limits.discover) {
                    Ok(Message::Cancel { reason }) => cancelled(reason),
                    Ok(_) => violation(conn, "a break not followed by Cancel"),
                    Err(err) => read_failed(conn, err),
                };
            }
            Err(_) if conn.cancel_requested() => {
                tell(conn, CancelReason::User);
                break Outcome::Cancelled(CancelReason::User);
            }
            Err(err) if is_timeout(&err) => {
                tell(conn, CancelReason::Timeout);
                break Outcome::TimedOut;
            }
            Err(err) => break read_failed(conn, err),
        }
    };
    for event in held.release_all() {
        host.control_input(number, event);
    }
    outcome
}

/// The controlling side of section 5.11, on a connection that has been through `discover`:
/// asks for control, calls `on_accepted` once the peer took it, then sends what `events` brings
/// until it closes or `cancel` is requested, and ends with a break and `Cancel`. Events queued
/// before `on_accepted` go once it is accepted, so a caller should start capturing only then. A heartbeat goes when nothing else went for
/// `input::HEARTBEAT_MS`. Moves that queued while a write was under way go as one step.
pub fn control(
    conn: &mut Connection,
    peer: &PeerInfo,
    events: &mpsc::Receiver<InputEvent>,
    cancel: &Cancel,
    on_accepted: &mut dyn FnMut(),
) -> Outcome {
    control_within(Limits::DEFAULT, conn, peer, events, cancel, on_accepted)
}

fn control_within(
    limits: Limits,
    conn: &mut Connection,
    peer: &PeerInfo,
    events: &mpsc::Receiver<InputEvent>,
    cancel: &Cancel,
    on_accepted: &mut dyn FnMut(),
) -> Outcome {
    if !peer.control {
        return Failure::Refused(RejectReason::NotAllowed).into();
    }
    if let Err(outcome) = set_write_limit(conn, limits.discover) {
        return outcome;
    }
    if let Err(err) = send_message(conn, &Message::ControlStart {}) {
        return err.into();
    }
    match read_by(conn, Instant::now() + limits.discover) {
        Ok(Message::ControlResponse { accepted: true, .. }) => {}
        Ok(Message::ControlResponse { reason: Some(reason), .. }) => return Failure::Refused(reason).into(),
        Ok(Message::Cancel { reason }) => return cancelled(reason),
        Ok(_) => return violation(conn, "expected ControlResponse"),
        Err(err) => return read_failed(conn, err),
    }
    on_accepted();
    let _ = conn.set_nodelay(true);
    // A write the peer does not take within this means the link is gone.
    if let Err(outcome) = set_write_limit(conn, limits.control_idle) {
        return outcome;
    }
    let end = |conn: &mut Connection| {
        let _ = conn.set_io_timeout(Some(CANCEL_WRITE_LIMIT));
        tell_during_data(conn, true, CancelReason::User);
        Outcome::Cancelled(CancelReason::User)
    };
    let mut batch = Batch::default();
    loop {
        if cancel.is_requested() {
            return end(conn);
        }
        match events.recv_timeout(limits.heartbeat) {
            Ok(event) => {
                batch.push(event);
                while !batch.is_full() {
                    match events.try_recv() {
                        Ok(event) => batch.push(event),
                        Err(_) => break,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => batch.push(InputEvent::Heartbeat),
            Err(RecvTimeoutError::Disconnected) => return end(conn),
        }
        if cancel.is_requested() {
            return end(conn);
        }
        // The controlled side speaks only to end the session.
        match conn.poll_incoming() {
            Ok(false) => {}
            Ok(true) => {
                return match read_by(conn, Instant::now() + limits.discover) {
                    Ok(Message::Cancel { reason }) => cancelled(reason),
                    Ok(_) => {
                        tell_during_data(conn, true, CancelReason::Error);
                        Failure::Protocol("a control frame during control").into()
                    }
                    Err(err) => read_failed(conn, err),
                };
            }
            Err(err) => return Failure::Connection(WireError::Io(err)).into(),
        }
        for frame in batch.take() {
            if let Err(err) = wire::write_frame(conn, &frame).and_then(|()| conn.flush().map_err(WireError::Io)) {
                return Failure::Connection(err).into();
            }
        }
    }
}

/// Reads only the tag, so a broken Ask can be told from a frame of no known type.
fn is_ask(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Tag {
        #[serde(rename = "type")]
        kind: String,
    }
    serde_json::from_slice::<Tag>(body).is_ok_and(|tag| tag.kind == "Ask")
}

/// Runs pairing without holding the store's lock across the exchange, so a slow peer here
/// does not hold up every other connection's lookup.
pub struct SharedPeers<'a>(pub &'a Mutex<dyn PeerStore + Send>);

impl SharedPeers<'_> {
    fn lock(&self) -> MutexGuard<'_, dyn PeerStore + Send + 'static> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl PeerStore for SharedPeers<'_> {
    fn list(&self) -> Result<Vec<Peer>, StoreError> {
        self.lock().list()
    }

    fn get(&self, device_id: &str) -> Result<Option<Peer>, StoreError> {
        self.lock().get(device_id)
    }

    fn put(&mut self, peer: Peer) -> Result<(), StoreError> {
        self.lock().put(peer)
    }

    fn remove(&mut self, device_id: &str) -> Result<(), StoreError> {
        self.lock().remove(device_id)
    }
}

fn pair(conn: &mut Connection, host: &dyn Host, device: &Device, start: PairStart<'_>) -> Exchange {
    let Some(code) = host.pending_code() else {
        tell(conn, CancelReason::Error);
        return Exchange::Quiet;
    };
    // `respond` sets its own limits.
    conn.set_read_deadline(None);
    let mut peers = SharedPeers(host.peers());
    Exchange::Pairing(pairing::respond(conn, device.local(), start, &code, &mut peers))
}

struct Ask {
    transfer_id: String,
    sender_name: String,
    items: Vec<Item>,
    total_size: u64,
    preview_jpeg: Option<String>,
}

fn refuse(conn: &mut Connection, reason: RejectReason) -> Outcome {
    let _ = send_message(conn, &Message::AskResponse { accepted: false, reason: Some(reason) });
    Failure::Refused(reason).into()
}

/// A peer that may not ask learns only that, whatever it sent.
fn refuse_malformed_ask(conn: &mut Connection, host: &dyn Host) -> Outcome {
    match lookup(host, conn.peer_fingerprint()) {
        Ok(Some(_)) => refuse(conn, RejectReason::InvalidAsk),
        Ok(None) if host.visible() => refuse(conn, RejectReason::InvalidAsk),
        Ok(None) => refuse(conn, RejectReason::NotAllowed),
        Err(err) => {
            tell(conn, CancelReason::Error);
            Failure::Store(err).into()
        }
    }
}

/// Takes one Ask from the permission check to the end of the transfer. Nothing touches the
/// disk or reaches the user before the permission check.
fn handle_ask(
    limits: Limits,
    conn: &mut Connection,
    host: &dyn Host,
    exchange: u64,
    ask: Ask,
    cleanup: &mut Cleanup,
) -> Outcome {
    let device_id = conn.peer_fingerprint().to_owned();
    let paired = match lookup(host, &device_id) {
        Ok(paired) => paired,
        Err(err) => {
            tell(conn, CancelReason::Error);
            return Failure::Store(err).into();
        }
    };
    // Asked again here: visible mode can end after `DiscoverResponse`, and a peer can ignore
    // `accepting`.
    if paired.is_none() && !host.visible() {
        return refuse(conn, RejectReason::NotAllowed);
    }
    if host.busy() {
        return refuse(conn, RejectReason::Busy);
    }
    if check_ask(&ask.transfer_id, &ask.sender_name, &ask.items, ask.preview_jpeg.as_deref()).is_err() {
        return refuse(conn, RejectReason::InvalidAsk);
    }
    let plan = match Plan::new(host.destination(), &ask.items, ask.total_size) {
        Ok(plan) => plan,
        Err(refusal) => {
            return match refusal.reason() {
                Some(reason) => refuse(conn, reason),
                None => {
                    tell(conn, CancelReason::Error);
                    Failure::Refusal(refusal).into()
                }
            };
        }
    };

    // Decided by the fingerprint, from the record read at this Ask (FR-8). Off by default, and
    // a peer with no record has none to turn it on in.
    let auto_accept = paired.as_ref().is_some_and(|peer| peer.auto_accept);
    let cancel = Cancel::new();
    conn.watch_cancel(Some(cancel.clone()));
    let transfer_id = ask.transfer_id.clone();
    let prompt = Prompt {
        exchange,
        transfer_id: ask.transfer_id,
        device_id,
        sender_name: ask.sender_name,
        trust: if paired.is_some() { Trust::Paired } else { Trust::Unpaired },
        items: ask.items,
        total_size: ask.total_size,
        // A stranger's JPEG would be decoded before anyone accepts, so only a paired peer's
        // preview reaches the apps' decoders.
        preview_jpeg: if paired.is_some() { ask.preview_jpeg } else { None },
        cancel,
    };
    if auto_accept {
        host.auto_accepted(prompt);
    } else {
        let (reply, answers) = mpsc::channel();
        host.prompt(prompt, Answer { reply });
        match await_answer(limits, conn, &answers) {
            Ok(Decision::Accept) => {}
            Ok(Decision::Decline) => {
                let declined = Some(RejectReason::Declined);
                let _ = send_message(conn, &Message::AskResponse { accepted: false, reason: declined });
                return Outcome::Declined;
            }
            Err(outcome) => return outcome,
        }
    }

    // Before the accept goes out, so a failure here is not an accept that then breaks.
    let receiver = match plan.begin() {
        Ok(receiver) => receiver,
        Err(err) => {
            tell(conn, CancelReason::Error);
            return Failure::Receive(err).into();
        }
    };
    if let Err(outcome) = set_write_limit(conn, limits.data) {
        return outcome;
    }
    if let Err(err) = send_message(conn, &Message::AskResponse { accepted: true, reason: None }) {
        return err.into();
    }
    let reporter = Reporter { host, exchange, last: None };
    receive_data(limits, conn, receiver, &transfer_id, reporter, cleanup)
}

/// Waits for the person, while watching the connection, so a peer that leaves or cancels
/// closes the prompt. The peer owes nothing here, so any other frame is a violation, which
/// is what keeps data from starting before an accept.
fn await_answer(
    limits: Limits,
    conn: &mut Connection,
    answers: &mpsc::Receiver<Decision>,
) -> Result<Decision, Outcome> {
    let deadline = Instant::now() + limits.ask;
    loop {
        if conn.cancel_requested() {
            return Err(cancel_by_user(conn, false));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            tell(conn, CancelReason::Timeout);
            return Err(Outcome::TimedOut);
        }
        let wait = left.min(POLL_INTERVAL);
        match answers.recv_timeout(wait) {
            Ok(decision) => return Ok(decision),
            Err(RecvTimeoutError::Timeout) => {}
            // The host dropped its answer, which leaves the Ask unanswered.
            Err(RecvTimeoutError::Disconnected) => thread::sleep(wait),
        }
        if conn.poll_incoming().map_err(WireError::Io)? {
            return Err(match read_by(conn, Instant::now() + limits.discover) {
                Ok(Message::Cancel { reason }) => cancelled(reason),
                Ok(_) => violation(conn, "a frame before the answer"),
                Err(err) => read_failed(conn, err),
            });
        }
    }
}

/// Runs the Data phase. Nothing moves to the destination before `Complete`, so a report of
/// `failed` or `cancelled` means the destination is as it was, apart from the hidden temp
/// folder, which goes straight after the report.
fn receive_data(
    limits: Limits,
    conn: &mut Connection,
    mut receiver: Receiver,
    transfer_id: &str,
    mut reporter: Reporter<'_>,
    cleanup: &mut Cleanup,
) -> Outcome {
    match receive_items(limits, conn, &mut receiver, transfer_id, &mut reporter) {
        Ok(()) => finish(conn, receiver, transfer_id),
        Err(outcome) => {
            let drain = told_the_peer(conn, &outcome);
            *cleanup = Cleanup { drain, receiver: Some(Box::new(receiver)) };
            outcome
        }
    }
}

/// Hands a receiving transfer's progress to the host at the rate `Host::progress` promises.
/// It runs once per data frame, so all it costs there is a look at the clock.
struct Reporter<'a> {
    host: &'a dyn Host,
    exchange: u64,
    last: Option<Instant>,
}

impl Reporter<'_> {
    fn data_taken(&mut self, receiver: &Receiver) {
        let now = Instant::now();
        if self.last.is_some_and(|last| now.duration_since(last) < PROGRESS_INTERVAL) {
            return;
        }
        self.last = Some(now);
        self.host.progress(self.exchange, receiver.progress(now));
    }
}

/// Reads up to `Complete`.
fn receive_items(
    limits: Limits,
    conn: &mut Connection,
    receiver: &mut Receiver,
    transfer_id: &str,
    reporter: &mut Reporter<'_>,
) -> Result<(), Outcome> {
    // One buffer for every data frame of the transfer.
    let mut frame = Vec::new();
    loop {
        conn.set_read_deadline(Some(Instant::now() + limits.data));
        if receiver.wants_data() {
            match wire::read_frame_into(conn, &mut frame) {
                Ok(()) => {}
                Err(WireError::EmptyFrame) => return Err(item_broken_off(conn)),
                Err(err) => return Err(read_failed(conn, err)),
            }
            if let Err(err) = receiver.chunk_from(&mut frame) {
                tell(conn, CancelReason::Error);
                return Err(Failure::Receive(err).into());
            }
            reporter.data_taken(receiver);
            continue;
        }
        match wire::read_control(conn) {
            Ok(Message::FileStart { item_id, size }) => {
                if let Err(err) = receiver.file_start(&item_id, size) {
                    tell(conn, CancelReason::Error);
                    return Err(Failure::Receive(err).into());
                }
            }
            Ok(Message::Complete { transfer_id: finished }) if finished == transfer_id => return Ok(()),
            Ok(Message::Cancel { reason }) => return Err(cancelled(reason)),
            Ok(_) => return Err(violation(conn, "an unexpected frame during Data")),
            Err(err) => return Err(read_failed(conn, err)),
        }
    }
}

/// A zero-length frame came where data was due. Only a `Cancel` may follow it.
fn item_broken_off(conn: &mut Connection) -> Outcome {
    match wire::read_control(conn) {
        Ok(Message::Cancel { reason }) => cancelled(reason),
        Ok(_) => violation(conn, "a break in an item with no Cancel after it"),
        Err(err) => read_failed(conn, err),
    }
}

/// True when this ending of the Data phase sent the peer a `Cancel`. A lost connection has
/// nobody to tell, and a `Cancel` from the peer needs no answer.
fn told_the_peer(conn: &Connection, outcome: &Outcome) -> bool {
    match outcome {
        Outcome::Failed(Failure::Connection(_)) => false,
        Outcome::Failed(_) => true,
        _ => conn.cancel_requested(),
    }
}

/// Reads and drops what the sender still has on the way, until it closes. A close with data
/// unread makes TCP send a reset, and a reset can destroy the `Cancel` before the sender reads
/// it. A sender blocked writing to this side also never reaches its next look for a `Cancel`
/// unless these reads free it.
fn drain(limits: Limits, conn: &mut Connection) {
    conn.watch_cancel(None);
    conn.set_read_deadline(Some(Instant::now() + limits.drain));
    let mut discard = [0; 16 * 1024];
    while conn.read(&mut discard).is_ok_and(|count| count > 0) {}
}

/// Delivers the items, then answers. `Ack` `ok` is sent only after `complete` returned.
fn finish(conn: &mut Connection, receiver: Receiver, transfer_id: &str) -> Outcome {
    let (status, outcome) = match receiver.complete() {
        Ok(delivered) => (AckStatus::Ok, Outcome::Done { delivered }),
        Err(err) => (AckStatus::Failed, Failure::Receive(err).into()),
    };
    // The files are in place or rolled back by now, whether this reaches the sender or not.
    let _ = send_message(conn, &Message::Ack { transfer_id: transfer_id.to_owned(), status });
    outcome
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::fs::{self, File};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use ring::digest;
    use unicode_normalization::UnicodeNormalization;

    use super::*;
    use crate::identity::Identity;
    use crate::pairing::initiate;
    use crate::send::{CHUNK_SIZE, expand};
    use crate::store::MemorySecretStore;
    use crate::transport::{PeerPolicy, connect};

    const MIB: usize = 1024 * 1024;
    /// Keeps a broken test from blocking the suite.
    const TEST_IO: Duration = Duration::from_secs(20);
    const TRANSFER_ID: &str = "123e4567-e89b-42d3-a456-426614174000";

    #[test]
    fn only_local_network_peers_are_served() {
        let local = [
            "127.0.0.1", "10.1.2.3", "172.16.0.9", "172.31.255.1", "192.168.1.20", "169.254.10.10",
            "::1", "fe80::1", "fd12:3456::1",
        ];
        for ip in local {
            assert!(is_local_peer(ip.parse().unwrap()), "{ip}");
        }
        let routable = [
            "8.8.8.8", "100.64.0.1", "100.100.1.1", "172.32.0.1", "11.0.0.1", "2001:db8::1",
            "2a00:1450::1",
        ];
        for ip in routable {
            assert!(!is_local_peer(ip.parse().unwrap()), "{ip}");
        }
        let mapped: IpAddr = "::ffff:192.168.1.20".parse().unwrap();
        assert!(is_local_peer(mapped.to_canonical()));
        let mapped: IpAddr = "::ffff:8.8.8.8".parse().unwrap();
        assert!(!is_local_peer(mapped.to_canonical()));
    }

    #[derive(Default)]
    struct MemoryPeers(HashMap<String, Peer>);

    impl PeerStore for MemoryPeers {
        fn list(&self) -> Result<Vec<Peer>, StoreError> {
            Ok(self.0.values().cloned().collect())
        }

        fn get(&self, device_id: &str) -> Result<Option<Peer>, StoreError> {
            Ok(self.0.get(device_id).cloned())
        }

        fn put(&mut self, peer: Peer) -> Result<(), StoreError> {
            self.0.insert(peer.device_id.clone(), peer);
            Ok(())
        }

        fn remove(&mut self, device_id: &str) -> Result<(), StoreError> {
            self.0.remove(device_id);
            Ok(())
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Reply {
        Accept,
        Decline,
        /// Keeps the answer and never uses it.
        Hold,
        /// Drops the answer unused.
        Forget,
    }

    struct TestHost {
        device: Device,
        visible: AtomicBool,
        busy: AtomicBool,
        peers: Mutex<MemoryPeers>,
        code: Mutex<Option<Arc<PendingCode>>>,
        destination: PathBuf,
        temp_at_report: AtomicBool,
        reply: Mutex<Reply>,
        prompts: AtomicUsize,
        auto_accepts: AtomicUsize,
        last_prompt: Mutex<Option<Prompt>>,
        held: Mutex<Vec<Answer>>,
        report_tx: Mutex<mpsc::Sender<Report>>,
        reports: Mutex<mpsc::Receiver<Report>>,
        pairing_tx: Mutex<mpsc::Sender<Result<Peer, PairingError>>>,
        pairings: Mutex<mpsc::Receiver<Result<Peer, PairingError>>>,
        controllable: AtomicBool,
        inputs: Mutex<Vec<InputEvent>>,
        control_cancel: Mutex<Option<Cancel>>,
        control_tx: Mutex<mpsc::Sender<(State, Option<CancelReason>)>>,
        controls: Mutex<mpsc::Receiver<(State, Option<CancelReason>)>>,
    }

    impl Host for TestHost {
        fn device(&self) -> Device {
            self.device.clone()
        }

        fn visible(&self) -> bool {
            self.visible.load(Ordering::SeqCst)
        }

        fn busy(&self) -> bool {
            self.busy.load(Ordering::SeqCst)
        }

        fn peers(&self) -> &Mutex<dyn PeerStore + Send> {
            &self.peers
        }

        fn pending_code(&self) -> Option<Arc<PendingCode>> {
            self.code.lock().unwrap().clone()
        }

        fn destination(&self) -> PathBuf {
            self.destination.clone()
        }

        fn auto_accepted(&self, prompt: Prompt) {
            self.auto_accepts.fetch_add(1, Ordering::SeqCst);
            *self.last_prompt.lock().unwrap() = Some(prompt);
        }

        fn prompt(&self, prompt: Prompt, answer: Answer) {
            self.prompts.fetch_add(1, Ordering::SeqCst);
            *self.last_prompt.lock().unwrap() = Some(prompt);
            match *self.reply.lock().unwrap() {
                Reply::Accept => answer.accept(),
                Reply::Decline => answer.decline(),
                Reply::Hold => self.held.lock().unwrap().push(answer),
                Reply::Forget => drop(answer),
            }
        }

        fn ended(&self, report: Report) {
            self.temp_at_report.store(has_temp_folder(&self.destination), Ordering::SeqCst);
            self.report_tx.lock().unwrap().send(report).unwrap();
        }

        fn pairing_ended(&self, result: Result<Peer, PairingError>) {
            self.pairing_tx.lock().unwrap().send(result).unwrap();
        }

        fn can_be_controlled(&self) -> bool {
            self.controllable.load(Ordering::SeqCst)
        }

        fn control_started(&self, _exchange: u64, _device_id: &str, cancel: Cancel) {
            *self.control_cancel.lock().unwrap() = Some(cancel);
        }

        fn control_input(&self, _exchange: u64, event: InputEvent) {
            self.inputs.lock().unwrap().push(event);
        }

        fn control_ended(&self, _exchange: u64, _device_id: &str, outcome: &Outcome) {
            let reason = match outcome {
                Outcome::Cancelled(reason) => Some(*reason),
                _ => None,
            };
            self.control_tx.lock().unwrap().send((outcome.state(), reason)).unwrap();
        }
    }

    /// A source folder and a destination, removed on drop.
    struct Scratch {
        base: PathBuf,
        source: PathBuf,
        destination: PathBuf,
    }

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let base = std::env::temp_dir().join(format!("osprey-session-{}-{test}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            let source = base.join("source");
            let destination = base.join("destination");
            fs::create_dir_all(&source).unwrap();
            fs::create_dir_all(&destination).unwrap();
            Scratch { base, source, destination }
        }

        fn write(&self, relative: &str, content: &[u8]) -> PathBuf {
            let path = self.source.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        /// The path the receiver reports for `names` under the destination. On Windows that is
        /// the long form, `\\?\C:\...`, which the engine takes off before a host sees it.
        fn arrived_at(&self, names: &[&str]) -> PathBuf {
            let mut path = crate::volume::receive_root(self.destination.clone());
            for name in names {
                path.push(name);
            }
            path
        }

        /// Every name in the destination, hidden ones included.
        fn received(&self) -> Vec<String> {
            names_in(&self.destination)
        }

        /// What arrived, once the temp folder that outlives a report is gone.
        fn settled(&self) -> Vec<String> {
            let limit = Instant::now() + TEST_IO;
            while has_temp_folder(&self.destination) && Instant::now() < limit {
                thread::sleep(Duration::from_millis(1));
            }
            self.received()
        }
    }

    fn names_in(folder: &Path) -> Vec<String> {
        let names = fs::read_dir(folder).unwrap();
        let mut names: Vec<_> =
            names.map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    /// Some tests remove the destination, and a missing folder holds no temp folder.
    fn has_temp_folder(folder: &Path) -> bool {
        folder.exists() && names_in(folder).iter().any(|name| name.starts_with(".osprey-receive-"))
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn identity() -> Identity {
        Identity::load_or_create(&mut MemorySecretStore::default()).expect("identity")
    }

    fn device(identity: &Identity) -> Device {
        Device {
            device_id: identity.device_id().to_owned(),
            name: "Eldrova's PC".to_owned(),
            model: "Desktop".to_owned(),
            os: Os::Windows,
            media: Media { heif: false, image: false },
        }
    }

    fn loopback() -> SocketAddr {
        "127.0.0.1:0".parse().unwrap()
    }

    /// A server with a scripted host, and a client identity to reach it with.
    struct Rig {
        scratch: Scratch,
        host: Arc<TestHost>,
        server: Server,
        client: Identity,
    }

    impl Rig {
        fn new(test: &str) -> Rig {
            Rig::with_limits(test, Limits::DEFAULT)
        }

        fn with_limits(test: &str, limits: Limits) -> Rig {
            let scratch = Scratch::new(test);
            let server_id = identity();
            let (report_tx, reports) = mpsc::channel();
            let (pairing_tx, pairings) = mpsc::channel();
            let (control_tx, controls) = mpsc::channel();
            let host = Arc::new(TestHost {
                device: device(&server_id),
                visible: AtomicBool::new(true),
                busy: AtomicBool::new(false),
                peers: Mutex::default(),
                code: Mutex::new(None),
                destination: scratch.destination.clone(),
                temp_at_report: AtomicBool::new(false),
                reply: Mutex::new(Reply::Accept),
                prompts: AtomicUsize::new(0),
                auto_accepts: AtomicUsize::new(0),
                last_prompt: Mutex::new(None),
                held: Mutex::new(Vec::new()),
                report_tx: Mutex::new(report_tx),
                reports: Mutex::new(reports),
                pairing_tx: Mutex::new(pairing_tx),
                pairings: Mutex::new(pairings),
                controllable: AtomicBool::new(true),
                inputs: Mutex::new(Vec::new()),
                control_cancel: Mutex::new(None),
                control_tx: Mutex::new(control_tx),
                controls: Mutex::new(controls),
            });
            let listener = Listener::bind(loopback(), &server_id).expect("bind");
            let server = Server::start_within(limits, listener, Arc::clone(&host) as Arc<dyn Host>)
                .expect("server");
            Rig { scratch, host, server, client: identity() }
        }

        fn replying(self, reply: Reply) -> Rig {
            *self.host.reply.lock().unwrap() = reply;
            self
        }

        fn hidden(self) -> Rig {
            self.host.visible.store(false, Ordering::SeqCst);
            self
        }

        fn pair_client(&self) {
            self.pair_client_with(false);
        }

        fn pair_client_with(&self, auto_accept: bool) {
            self.pair_client_as(auto_accept, false);
        }

        fn pair_client_as(&self, auto_accept: bool, allow_control: bool) {
            let peer = Peer {
                device_id: self.client.device_id().to_owned(),
                name: "Eldrova's Mac".to_owned(),
                os: Os::Macos,
                auto_accept,
                allow_control,
                custom_name: None,
            };
            self.host.peers.lock().unwrap().put(peer).unwrap();
        }

        fn auto_accepts(&self) -> usize {
            self.host.auto_accepts.load(Ordering::SeqCst)
        }

        /// The `Cancel` of the transfer the host heard about last.
        fn cancel(&self) -> Cancel {
            self.host.last_prompt.lock().unwrap().as_ref().expect("a prompt").cancel.clone()
        }

        fn dial(&self) -> Connection {
            let mut conn = connect(self.server.local_addr(), &self.client, PeerPolicy::AnyValid).expect("connect");
            conn.set_io_timeout(Some(TEST_IO)).expect("timeout");
            conn
        }

        /// A hand-driven sender that has been through `Discover`.
        fn discovered(&self) -> (Connection, bool) {
            let mut conn = self.dial();
            send_message(&mut conn, &Message::Discover { version: 1 }).unwrap();
            let Message::DiscoverResponse { accepting, .. } = wire::read_message(&mut conn).unwrap() else {
                panic!("expected DiscoverResponse");
            };
            (conn, accepting)
        }

        fn report(&self) -> Report {
            self.host.reports.lock().unwrap().recv_timeout(TEST_IO).expect("a report")
        }

        fn assert_no_report(&self) {
            let quiet = Duration::from_millis(100);
            assert!(self.host.reports.lock().unwrap().recv_timeout(quiet).is_err(), "unexpected report");
        }

        fn prompts(&self) -> usize {
            self.host.prompts.load(Ordering::SeqCst)
        }

        /// Runs `discover` and `send` as a real sender would.
        fn send(&self, input: &Path) -> Outcome {
            self.send_manifest(expand(&[input]).expect("expand"))
        }

        fn send_manifest(&self, manifest: Manifest) -> Outcome {
            let mut conn = self.dial();
            let peer = discover(&mut conn).expect("discover");
            send(&mut conn, &peer, outgoing(manifest), &Cancel::new(), &mut |_| {})
        }

        fn wait_for_prompts(&self, count: usize) {
            let limit = Instant::now() + TEST_IO;
            while self.prompts() < count {
                assert!(Instant::now() < limit, "the prompt never came");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn outgoing(manifest: Manifest) -> Outgoing {
        Outgoing { sender_name: "Eldrova's Mac".to_owned(), manifest, preview_jpeg: None }
    }

    fn file_item(id: &str, path: &str, size: u64) -> Item {
        Item {
            id: id.to_owned(),
            kind: "file".to_owned(),
            path: Some(path.to_owned()),
            size: Some(size),
            content: None,
            preview: None,
            mtime: None,
        }
    }

    fn ask(items: Vec<Item>, total_size: u64) -> Message {
        Message::Ask {
            transfer_id: TRANSFER_ID.to_owned(),
            sender_name: "Eldrova's Mac".to_owned(),
            items,
            total_size,
            preview_jpeg: None,
        }
    }

    fn small_ask() -> Message {
        ask(vec![file_item("1", "a.txt", 5)], 5)
    }

    fn write(conn: &mut Connection, message: &Message) {
        send_message(conn, message).expect("write");
    }

    fn read(conn: &mut Connection) -> Message {
        wire::read_message(conn).expect("read")
    }

    /// Runs `script` as the far end of a hand-driven receiver.
    fn fake_receiver<T: Send + 'static>(
        script: impl FnOnce(&mut Connection) -> T + Send + 'static,
    ) -> (SocketAddr, JoinHandle<T>) {
        let server_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("address");
        let script = thread::spawn(move || {
            let mut conn = listener.accept().expect("accept").handshake().expect("handshake");
            conn.set_io_timeout(Some(TEST_IO)).expect("timeout");
            script(&mut conn)
        });
        (addr, script)
    }

    fn answer_discover(conn: &mut Connection, accepting: bool) {
        assert_eq!(read(conn), Message::Discover { version: 1 });
        write(conn, &response(accepting));
    }

    fn response(accepting: bool) -> Message {
        Message::DiscoverResponse {
            version: 1,
            name: "PC".to_owned(),
            model: "Desktop".to_owned(),
            os: Os::Windows,
            trust: Trust::Unpaired,
            media: Media { heif: false, image: false },
            accepting,
            control: false,
        }
    }

    /// The transfer id of the Ask, after answering it with an accept.
    fn accept_ask(conn: &mut Connection) -> String {
        answer_discover(conn, true);
        let Message::Ask { transfer_id, .. } = read(conn) else {
            panic!("expected Ask");
        };
        write(conn, &Message::AskResponse { accepted: true, reason: None });
        transfer_id
    }

    /// Reads a one-item transfer of `size` bytes up to `Complete`.
    fn read_item(conn: &mut Connection, size: u64) {
        let Message::FileStart { .. } = read(conn) else {
            panic!("expected FileStart");
        };
        let mut left = size;
        while left > 0 {
            left -= wire::read_frame(conn).expect("data").len() as u64;
        }
        assert!(matches!(read(conn), Message::Complete { .. }));
    }

    /// Runs `send` against `script` for the file at `input`.
    fn send_to(
        input: &Path,
        limits: Limits,
        script: impl FnOnce(&mut Connection) + Send + 'static,
    ) -> Outcome {
        send_watched(input, limits, &Cancel::new(), &mut |_| {}, script)
    }

    /// `send_to`, with the sender's `Cancel` and progress callback in the test's hands.
    fn send_watched(
        input: &Path,
        limits: Limits,
        cancel: &Cancel,
        on_progress: &mut dyn FnMut(Progress<'_>),
        script: impl FnOnce(&mut Connection) + Send + 'static,
    ) -> Outcome {
        send_timed(input, limits, cancel, on_progress, script).0
    }

    /// `send_watched`, plus when the sender stopped, which can be long before the script ends.
    fn send_timed(
        input: &Path,
        limits: Limits,
        cancel: &Cancel,
        on_progress: &mut dyn FnMut(Progress<'_>),
        script: impl FnOnce(&mut Connection) + Send + 'static,
    ) -> (Outcome, Instant) {
        let manifest = expand(&[input]).expect("expand");
        send_manifest_timed(manifest, limits, cancel, on_progress, script)
    }

    /// `send_timed` for a manifest the test built.
    fn send_manifest_timed(
        manifest: Manifest,
        limits: Limits,
        cancel: &Cancel,
        on_progress: &mut dyn FnMut(Progress<'_>),
        script: impl FnOnce(&mut Connection) + Send + 'static,
    ) -> (Outcome, Instant) {
        let (addr, script) = fake_receiver(script);
        let mut conn = connect(addr, &identity(), PeerPolicy::AnyValid).expect("connect");
        let outcome = match discover_within(limits, &mut conn) {
            Ok(peer) => send_within(limits, &mut conn, &peer, outgoing(manifest), cancel, on_progress),
            Err(outcome) => outcome,
        };
        let stopped = Instant::now();
        drop(conn);
        script.join().expect("script");
        (outcome, stopped)
    }

    /// Bytes that differ per seed, generated a word at a time.
    fn noise(seed: u64, length: usize) -> Vec<u8> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut bytes = Vec::with_capacity(length + 8);
        while bytes.len() < length {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            bytes.extend_from_slice(&state.to_le_bytes());
        }
        bytes.truncate(length);
        bytes
    }

    fn sha256(path: &Path) -> String {
        let mut file = File::open(path).unwrap();
        let mut context = digest::Context::new(&digest::SHA256);
        let mut buffer = vec![0; MIB];
        loop {
            match file.read(&mut buffer).unwrap() {
                0 => break,
                count => context.update(&buffer[..count]),
            }
        }
        context.finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// Relative NFC path, with `/` between names on every OS, to file hash, or to `None` for a
    /// folder. Links and macOS metadata files are left out, because the sender skips them.
    fn tree(root: &Path) -> BTreeMap<String, Option<String>> {
        let mut found = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(path) = pending.pop() {
            for entry in fs::read_dir(&path).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                let kind = entry.file_type().unwrap();
                if name == ".DS_Store" || name.starts_with("._") || kind.is_symlink() {
                    continue;
                }
                let path = entry.path();
                let names = path.strip_prefix(root).unwrap().iter().map(|name| name.to_str().unwrap());
                let relative = names.collect::<Vec<_>>().join("/").nfc().collect();
                if kind.is_dir() {
                    pending.push(entry.path());
                    found.insert(relative, None);
                } else {
                    found.insert(relative, Some(sha256(&entry.path())));
                }
            }
        }
        found
    }

    /// A link at `at` to something outside the folder, which the sender must skip.
    #[cfg(unix)]
    fn link_outside(_scratch: &Scratch, at: &Path) {
        std::os::unix::fs::symlink("/etc/hosts", at).unwrap();
    }

    /// A directory junction, since a symlink on Windows needs Developer Mode or an elevated
    /// process, and the sender skips both the same way.
    #[cfg(windows)]
    fn link_outside(scratch: &Scratch, at: &Path) {
        let outside = scratch.base.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"never sent").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(at)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink /J: {}", String::from_utf8_lossy(&made.stdout));
        assert!(fs::symlink_metadata(at).unwrap().file_type().is_symlink());
    }

    #[test]
    fn a_mixed_folder_of_at_least_200_mib_arrives_intact() {
        let rig = Rig::new("mixed");
        let album = rig.scratch.source.join("album");
        let mut seed = 1;
        let mut add = |relative: &str, size: usize| {
            seed += 1;
            rig.scratch.write(&format!("album/{relative}"), &noise(seed, size))
        };
        add("large/one.bin", 120 * MIB);
        add("large/two.bin", 64 * MIB + 3);
        add("edges/below.bin", MIB - 1);
        add("edges/exact.bin", MIB);
        add("edges/above.bin", MIB + 1);
        add("edges/two chunks.bin", 2 * MIB);
        add("empty.bin", 0);
        add("deep/a/b/c/d/e/f/nested.txt", 4097);
        add("names/Türkçe ğüşıöç.txt", 11);
        add(&"names/cafe\u{301}.txt".nfd().collect::<String>(), 12);
        for index in 0..200 {
            add(&format!("small/file-{index:03}.bin"), index * 1031 + 1);
        }
        fs::create_dir_all(album.join("empty folder/empty inside")).unwrap();
        add(".DS_Store", 9);
        add("._resource", 9);
        link_outside(&rig.scratch, &album.join("link"));

        let expected = tree(&album);
        assert!(expected.contains_key("names/caf\u{e9}.txt"));
        assert!(expected.contains_key("empty folder/empty inside"));

        let manifest = expand(&[&album]).expect("expand");
        assert!(manifest.total_size() >= 200 * MIB as u64, "only {} bytes", manifest.total_size());
        let total = manifest.total_size();

        let started = Instant::now();
        let mut conn = rig.dial();
        let peer = discover(&mut conn).expect("discover");
        let mut last_done = 0;
        let outcome = send(&mut conn, &peer, outgoing(manifest), &Cancel::new(), &mut |progress| {
            assert!(progress.bytes_done >= last_done, "progress went backwards");
            assert_eq!(progress.bytes_total, total);
            last_done = progress.bytes_done;
        });
        println!("{total} bytes took {:?}", started.elapsed());

        assert!(matches!(outcome, Outcome::Done { .. }), "sender ended with {outcome:?}");
        assert_eq!(last_done, total);
        let report = rig.report();
        let Outcome::Done { delivered: Delivered { files, .. } } = report.outcome else {
            panic!("receiver ended with {:?}", report.outcome);
        };
        let declared_files = expected.values().filter(|hash| hash.is_some()).count();
        assert_eq!(files.len(), declared_files);

        assert_eq!(rig.scratch.received(), ["album"], "only the folder arrives, with no temp folder");
        let arrived = tree(&rig.scratch.destination.join("album"));
        assert_eq!(arrived.len(), expected.len());
        for (path, hash) in &expected {
            assert_eq!(arrived.get(path), Some(hash), "{path} differs");
        }
    }

    #[test]
    fn a_file_arrives_and_the_prompt_says_who_sent_it() {
        let rig = Rig::new("single");
        let input = rig.scratch.write("note.txt", b"hello");

        let outcome = rig.send(&input);

        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
        let report = rig.report();
        assert_eq!(report.device_id, rig.client.device_id());
        let transfer_id = report.transfer_id.expect("a transfer id");
        assert!(is_uuid(&transfer_id));
        let Outcome::Done { delivered: Delivered { files, .. } } = report.outcome else {
            panic!("receiver ended with {:?}", report.outcome);
        };
        assert_eq!(files, [rig.scratch.arrived_at(&["note.txt"])]);
        assert_eq!(fs::read(&files[0]).unwrap(), b"hello");

        let prompt = rig.host.last_prompt.lock().unwrap().take().expect("a prompt");
        assert_eq!(prompt.transfer_id, transfer_id);
        assert_eq!(prompt.device_id, rig.client.device_id());
        assert_eq!(prompt.sender_name, "Eldrova's Mac");
        assert_eq!(prompt.trust, Trust::Unpaired);
        assert_eq!(prompt.total_size, 5);
        assert_eq!(prompt.items.len(), 1);
    }

    #[test]
    fn data_does_not_start_before_the_accept() {
        let scratch = Scratch::new("before-accept");
        let input = scratch.write("note.txt", b"hello");
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            answer_discover(conn, true);
            let Message::Ask { transfer_id, .. } = read(conn) else {
                panic!("expected Ask");
            };
            thread::sleep(Duration::from_millis(200));
            assert!(!conn.poll_incoming().unwrap(), "the sender moved before the accept");
            write(conn, &Message::AskResponse { accepted: true, reason: None });
            read_item(conn, 5);
            write(conn, &Message::Ack { transfer_id, status: AckStatus::Ok });
        });
        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
    }

    fn small_complete() -> Message {
        Message::Complete { transfer_id: TRANSFER_ID.to_owned() }
    }

    #[test]
    fn decline_ends_both_sides_declined_with_nothing_written() {
        let rig = Rig::new("decline").replying(Reply::Decline);
        let input = rig.scratch.write("note.txt", b"hello");

        let outcome = rig.send(&input);

        assert_eq!(outcome.state(), State::Declined, "{outcome:?}");
        assert_eq!(rig.report().outcome.state(), State::Declined);
        assert_eq!(rig.prompts(), 1);
        assert!(rig.scratch.settled().is_empty(), "no temp folder and no file");
    }

    #[test]
    fn a_declined_sender_sends_nothing_more() {
        let scratch = Scratch::new("declined-sender");
        let input = scratch.write("note.txt", b"hello");
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            answer_discover(conn, true);
            assert!(matches!(read(conn), Message::Ask { .. }));
            let reason = Some(RejectReason::Declined);
            write(conn, &Message::AskResponse { accepted: false, reason });
            let err = wire::read_frame(conn).expect_err("no frame may follow a decline");
            assert!(matches!(&err, WireError::Io(err) if err.kind() == io::ErrorKind::UnexpectedEof));
        });
        assert_eq!(outcome.state(), State::Declined);
    }

    #[test]
    fn a_declined_peer_cannot_start_data_anyway() {
        let rig = Rig::new("declined-peer").replying(Reply::Decline);
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &small_ask());
        let answer = read(&mut conn);
        let declined = Some(RejectReason::Declined);
        assert_eq!(answer, Message::AskResponse { accepted: false, reason: declined });

        // The socket may already be gone, and either result is fine. Nothing may land.
        let _ = send_message(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        let _ = wire::write_frame(&mut conn, b"hello");
        assert_eq!(rig.report().outcome.state(), State::Declined);
        assert!(wire::read_frame(&mut conn).is_err(), "the receiver closes after a decline");
        assert!(rig.scratch.settled().is_empty());
    }

    #[test]
    fn the_real_limits_are_the_ones_the_protocol_names() {
        assert_eq!(ASK_TIMEOUT, Duration::from_secs(60));
        assert_eq!(DISCOVER_TIMEOUT, Duration::from_secs(5));
        assert_eq!(DATA_TIMEOUT, Duration::from_secs(30));
        assert_eq!(ACK_TIMEOUT, Duration::from_secs(30));
        assert_eq!(DRAIN_TIMEOUT, Duration::from_secs(2));
        assert_eq!(MAX_HANDSHAKES, 8);
        assert_eq!((MAX_SESSIONS, MAX_UNPAIRED_SESSIONS), (16, 8));
        assert_eq!((HANDSHAKES_PER_ADDRESS, Limits::DEFAULT.handshakes_per_address), (4, 4));
        assert_eq!(FIRST_REQUEST_TIMEOUT, Duration::from_secs(30));
        assert_eq!(UNPAIRED_DISCOVER_TIMEOUT, Duration::from_secs(2));
        assert_eq!(UNPAIRED_FIRST_REQUEST_TIMEOUT, Duration::from_secs(10));
        assert_eq!(Limits::DEFAULT.first_request, FIRST_REQUEST_TIMEOUT);
        assert_eq!(Limits::DEFAULT.unpaired_discover, UNPAIRED_DISCOVER_TIMEOUT);
        assert_eq!(Limits::DEFAULT.unpaired_first_request, UNPAIRED_FIRST_REQUEST_TIMEOUT);
        assert_eq!(Limits::DEFAULT.ask, ASK_TIMEOUT);
        assert_eq!(Limits::DEFAULT.discover, DISCOVER_TIMEOUT);
        assert_eq!(Limits::DEFAULT.data, DATA_TIMEOUT);
        assert_eq!(Limits::DEFAULT.ack, ACK_TIMEOUT);
        assert_eq!(Limits::DEFAULT.ack_for(0), ACK_TIMEOUT);
        assert_eq!(Limits::DEFAULT.ack_for(12_000), ACK_TIMEOUT + Duration::from_secs(120));
        assert!(Limits::DEFAULT.ack_for(usize::MAX) > Limits::DEFAULT.ack_for(12_000));
        assert_eq!(Limits::DEFAULT.drain, DRAIN_TIMEOUT);
    }

    fn short_ask() -> Limits {
        Limits { ask: Duration::from_millis(400), ..Limits::DEFAULT }
    }

    #[test]
    fn an_unanswered_ask_times_out_on_both_sides() {
        for reply in [Reply::Hold, Reply::Forget] {
            let rig = Rig::with_limits("unanswered", short_ask()).replying(reply);
            let input = rig.scratch.write("note.txt", b"hello");
            let (mut conn, _) = rig.discovered();
            drop(input);

            write(&mut conn, &small_ask());
            let started = Instant::now();
            assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Timeout });
            assert!(started.elapsed() >= Duration::from_millis(350), "{:?}", started.elapsed());
            assert_eq!(rig.report().outcome.state(), State::TimedOut);
            assert_eq!(rig.prompts(), 1);
            assert!(rig.scratch.settled().is_empty());
        }
    }

    #[test]
    fn a_real_sender_and_receiver_both_end_timed_out() {
        let rig = Rig::with_limits("both-timed-out", short_ask()).replying(Reply::Hold);
        let input = rig.scratch.write("note.txt", b"hello");
        let manifest = expand(&[&input]).unwrap();
        let mut conn = rig.dial();
        let peer = discover_within(short_ask(), &mut conn).unwrap();

        let outcome =
            send_within(short_ask(), &mut conn, &peer, outgoing(manifest), &Cancel::new(), &mut |_| {});

        assert_eq!(outcome.state(), State::TimedOut, "{outcome:?}");
        assert_eq!(rig.report().outcome.state(), State::TimedOut);
    }

    #[test]
    #[ignore = "takes a full minute; run it by hand against the real limit"]
    fn an_unanswered_ask_takes_the_full_60_seconds() {
        let rig = Rig::new("sixty-seconds").replying(Reply::Hold);
        let input = rig.scratch.write("note.txt", b"hello");
        let started = Instant::now();

        let outcome = rig.send(&input);
        let sender_took = started.elapsed();

        assert_eq!(outcome.state(), State::TimedOut, "{outcome:?}");
        assert_eq!(rig.report().outcome.state(), State::TimedOut);
        let receiver_took = started.elapsed();
        println!("sender {sender_took:?}, receiver {receiver_took:?}");
        assert!(sender_took >= ASK_TIMEOUT, "{sender_took:?}");
        assert!(receiver_took < ASK_TIMEOUT + Duration::from_secs(2), "{receiver_took:?}");
    }

    #[test]
    fn a_sender_times_out_alone_and_says_so() {
        let scratch = Scratch::new("sender-times-out");
        let input = scratch.write("note.txt", b"hello");
        let outcome = send_to(&input, short_ask(), |conn| {
            answer_discover(conn, true);
            assert!(matches!(read(conn), Message::Ask { .. }));
            assert_eq!(read(conn), Message::Cancel { reason: CancelReason::Timeout });
        });
        assert_eq!(outcome.state(), State::TimedOut, "{outcome:?}");
    }

    #[test]
    fn a_timeout_from_the_receiver_ends_the_sender_timed_out_not_cancelled() {
        let scratch = Scratch::new("receiver-timeout");
        let input = scratch.write("note.txt", b"hello");
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            answer_discover(conn, true);
            assert!(matches!(read(conn), Message::Ask { .. }));
            write(conn, &Message::Cancel { reason: CancelReason::Timeout });
        });
        assert_eq!(outcome.state(), State::TimedOut, "{outcome:?}");
    }

    #[test]
    fn a_late_answer_does_nothing() {
        let rig = Rig::with_limits("late-answer", short_ask()).replying(Reply::Hold);
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &small_ask());
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Timeout });
        assert_eq!(rig.report().outcome.state(), State::TimedOut);

        rig.host.held.lock().unwrap().pop().expect("the answer").accept();
        assert!(rig.scratch.settled().is_empty());
    }

    #[test]
    fn an_unpaired_sender_stops_at_discover_while_the_receiver_is_hidden() {
        let rig = Rig::new("hidden").hidden();
        let input = rig.scratch.write("note.txt", b"hello");
        let manifest = expand(&[&input]).unwrap();
        let mut conn = rig.dial();

        let peer = discover(&mut conn).unwrap();
        assert!(!peer.accepting);
        assert_eq!(peer.trust, Trust::Unpaired);
        let outcome = send(&mut conn, &peer, outgoing(manifest), &Cancel::new(), &mut |_| {});

        assert!(matches!(outcome, Outcome::Failed(Failure::NotAccepting)), "{outcome:?}");
        assert_eq!(rig.prompts(), 0);
        drop(conn);
        rig.assert_no_report();
    }

    #[test]
    fn a_sender_writes_no_ask_when_the_peer_is_not_accepting() {
        let scratch = Scratch::new("not-accepting");
        let input = scratch.write("note.txt", b"hello");
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            answer_discover(conn, false);
            assert!(wire::read_frame(conn).is_err(), "no Ask may follow accepting false");
        });
        assert!(matches!(outcome, Outcome::Failed(Failure::NotAccepting)), "{outcome:?}");
    }

    #[test]
    fn a_busy_device_refuses_an_ask_without_a_prompt() {
        let rig = Rig::new("busy");
        rig.host.busy.store(true, Ordering::SeqCst);
        let (mut conn, _) = rig.discovered();

        write(&mut conn, &small_ask());

        let busy = Some(RejectReason::Busy);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: busy });
        let report = rig.report();
        assert!(
            matches!(report.outcome, Outcome::Failed(Failure::Refused(RejectReason::Busy))),
            "{:?}",
            report.outcome
        );
        assert_eq!(rig.prompts(), 0);
        assert!(rig.scratch.settled().is_empty());
    }

    #[test]
    fn a_hidden_device_says_not_allowed_even_when_busy() {
        let rig = Rig::new("hidden-busy").hidden();
        rig.host.busy.store(true, Ordering::SeqCst);
        let (mut conn, _) = rig.discovered();

        write(&mut conn, &small_ask());

        let not_allowed = Some(RejectReason::NotAllowed);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: not_allowed });
    }

    /// Writes only a frame header that promises `len` bytes.
    fn promise(conn: &mut Connection, len: u32) {
        conn.write_all(&len.to_be_bytes()).and_then(|()| conn.flush()).expect("header");
    }

    #[test]
    fn an_oversize_control_frame_is_refused_at_its_header() {
        let rig = Rig::new("oversize-discover");
        let mut conn = rig.dial();
        let started = Instant::now();
        promise(&mut conn, wire::MAX_CONTROL_LEN + 1);
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());

        // A hidden device with a code on show reads no Ask from a stranger past the small limit.
        let rig = Rig::new("oversize-ask").hidden();
        *rig.host.code.lock().unwrap() = Some(Arc::new(PendingCode::issue().unwrap()));
        let (mut conn, _) = rig.discovered();
        let started = Instant::now();
        promise(&mut conn, wire::MAX_CONTROL_LEN + 1);
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    }

    #[test]
    fn a_hidden_device_soon_closes_on_an_idle_stranger() {
        let rig = Rig::new("stranger-closed").hidden();
        let (mut conn, accepting) = rig.discovered();
        assert!(!accepting);

        let started = Instant::now();
        assert!(wire::read_frame(&mut conn).is_err(), "the session must close");
        let waited = started.elapsed();
        assert!(waited < UNPAIRED_DISCOVER_TIMEOUT + Duration::from_secs(1), "{waited:?}");
        rig.assert_no_report();
    }

    #[test]
    fn a_stranger_that_heard_the_placeholder_cannot_spend_a_code_shown_later() {
        let rig = Rig::new("stranger-pairs").hidden();
        let (mut conn, _) = rig.discovered();
        let code = Arc::new(PendingCode::issue().unwrap());
        *rig.host.code.lock().unwrap() = Some(Arc::clone(&code));

        write(&mut conn, &Message::PairStart { pake_msg: "AAAA".into(), name: "Mac".into(), os: Os::Macos });
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        assert!(!code.report_failure(), "the code counted an attempt");
    }

    #[test]
    fn an_unpaired_sender_that_ignores_accepting_is_refused_without_a_prompt() {
        let rig = Rig::new("ignores-accepting").hidden();
        let (mut conn, accepting) = rig.discovered();
        assert!(!accepting);

        write(&mut conn, &small_ask());

        let not_allowed = Some(RejectReason::NotAllowed);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: not_allowed });
        let report = rig.report();
        assert!(
            matches!(report.outcome, Outcome::Failed(Failure::Refused(RejectReason::NotAllowed))),
            "{:?}",
            report.outcome
        );
        assert_eq!(rig.prompts(), 0);
        assert!(rig.scratch.settled().is_empty());
    }

    #[test]
    fn visible_mode_ending_after_discover_stops_the_ask() {
        let rig = Rig::new("visible-ends");
        let (mut conn, accepting) = rig.discovered();
        assert!(accepting);

        rig.host.visible.store(false, Ordering::SeqCst);
        write(&mut conn, &small_ask());

        let not_allowed = Some(RejectReason::NotAllowed);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: not_allowed });
        assert_eq!(rig.prompts(), 0);
    }

    #[test]
    fn a_paired_sender_reaches_ask_while_the_receiver_is_hidden() {
        let rig = Rig::new("paired-hidden").hidden();
        rig.pair_client();
        let input = rig.scratch.write("note.txt", b"hello");
        let mut conn = rig.dial();
        let peer = discover(&mut conn).unwrap();
        assert!(peer.accepting);
        assert_eq!(peer.trust, Trust::Paired);

        let manifest = expand(&[&input]).unwrap();
        let outcome = send(&mut conn, &peer, outgoing(manifest), &Cancel::new(), &mut |_| {});

        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
        let prompt = rig.host.last_prompt.lock().unwrap().take().expect("a prompt");
        assert_eq!(prompt.trust, Trust::Paired);
    }

    #[test]
    fn a_peer_unpaired_after_discover_loses_its_place() {
        let rig = Rig::new("unpaired-later").hidden();
        rig.pair_client();
        let (mut conn, accepting) = rig.discovered();
        assert!(accepting);

        rig.host.peers.lock().unwrap().remove(rig.client.device_id()).unwrap();
        write(&mut conn, &small_ask());

        let not_allowed = Some(RejectReason::NotAllowed);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: not_allowed });
        assert_eq!(rig.prompts(), 0);
    }

    /// A stranger with its own identity, through `Discover`, whose connection stays open.
    fn stranger_discovered(rig: &Rig, stranger: &Identity) -> Option<Connection> {
        let mut conn = connect(rig.server.local_addr(), stranger, PeerPolicy::AnyValid).ok()?;
        conn.set_io_timeout(Some(TEST_IO)).expect("timeout");
        send_message(&mut conn, &Message::Discover { version: 1 }).ok()?;
        matches!(wire::read_message(&mut conn), Ok(Message::DiscoverResponse { .. })).then_some(conn)
    }

    #[test]
    fn strangers_holding_sessions_on_a_hidden_device_cannot_lock_out_a_paired_peer() {
        let rig = Rig::new("lockout-hidden").hidden();
        rig.pair_client();
        let stranger = identity();
        let held: Vec<_> = (0..MAX_SESSIONS).filter_map(|_| stranger_discovered(&rig, &stranger)).collect();
        assert!(held.len() <= MAX_UNPAIRED_SESSIONS, "{} strangers got a session", held.len());

        let peer = discover(&mut rig.dial()).expect("the paired peer gets a session");
        assert_eq!(peer.trust, Trust::Paired);
        drop(held);
    }

    #[test]
    fn strangers_take_at_most_half_the_sessions_in_visible_mode() {
        let rig = Rig::new("lockout-visible");
        rig.pair_client();
        let stranger = identity();
        let held: Vec<_> = (0..MAX_SESSIONS).filter_map(|_| stranger_discovered(&rig, &stranger)).collect();
        assert_eq!(held.len(), MAX_UNPAIRED_SESSIONS, "strangers past their share are closed");

        let peer = discover(&mut rig.dial()).expect("the paired peer gets a session");
        assert_eq!(peer.trust, Trust::Paired);
        drop(held);
        // An ended stranger frees its place, once its session thread sees the close.
        eventually(|| stranger_discovered(&rig, &stranger));
    }

    /// Retries `attempt` for up to 3 s, for a place that a server thread gives back on its own.
    fn eventually<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
        let limit = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(done) = attempt() {
                return done;
            }
            assert!(Instant::now() < limit, "the place never came back");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_hidden_device_tells_a_stranger_no_name_or_model() {
        let rig = Rig::new("placeholder").hidden();
        let placeholder: String = rig.host.device.device_id.chars().take(8).collect();
        let stranger = discover(&mut rig.dial()).unwrap();
        assert_eq!((stranger.name.as_str(), stranger.model.as_str()), (placeholder.as_str(), placeholder.as_str()));

        *rig.host.code.lock().unwrap() = Some(Arc::new(PendingCode::issue().unwrap()));
        let pairing = discover(&mut rig.dial()).unwrap();
        assert_eq!((pairing.name.as_str(), pairing.model.as_str()), ("Eldrova's PC", "Desktop"), "a code is on show");
        *rig.host.code.lock().unwrap() = None;

        rig.host.visible.store(true, Ordering::SeqCst);
        assert_eq!(discover(&mut rig.dial()).unwrap().name, "Eldrova's PC", "visible mode is on");
        rig.host.visible.store(false, Ordering::SeqCst);

        rig.pair_client();
        let paired = discover(&mut rig.dial()).unwrap();
        assert_eq!((paired.name.as_str(), paired.model.as_str()), ("Eldrova's PC", "Desktop"));
    }

    #[test]
    fn a_broken_ask_from_a_peer_that_may_not_ask_learns_nothing_else() {
        let rig = Rig::new("broken-hidden").hidden();
        let (mut conn, _) = rig.discovered();
        wire::write_frame(&mut conn, br#"{"type":"Ask","transfer_id":7}"#).unwrap();
        conn.flush().unwrap();
        let not_allowed = Some(RejectReason::NotAllowed);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: not_allowed });
        assert_eq!(rig.report().transfer_id, None);
    }

    /// For tests of the other handshake limits, where every socket comes from 127.0.0.1.
    fn one_address() -> Limits {
        Limits { handshakes_per_address: usize::MAX, ..Limits::DEFAULT }
    }

    /// True once the server closed `sock`, within `limit`.
    fn closed_within(sock: &mut TcpStream, limit: Duration) -> bool {
        sock.set_read_timeout(Some(limit)).expect("timeout");
        match sock.read(&mut [0u8; 1]) {
            Ok(read) => read == 0,
            Err(err) => !matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut),
        }
    }

    #[test]
    fn one_address_runs_at_most_four_handshakes_and_the_rest_are_closed_at_once() {
        let rig = Rig::new("per-address");
        let addr = rig.server.local_addr();
        let mut quiet: Vec<_> = (0..6).map(|_| silent(addr)).collect();
        // Short looks, so the held sockets are all read well inside `CLIENT_HELLO_TIMEOUT`.
        let closed =
            quiet.iter_mut().map(|sock| closed_within(sock, Duration::from_millis(200))).filter(|&closed| closed).count();
        assert_eq!(closed, 6 - HANDSHAKES_PER_ADDRESS);

        // Closing them frees the held turns, and the address may try again.
        drop(quiet);
        let peer = eventually(|| {
            let mut conn = connect(addr, &rig.client, PeerPolicy::AnyValid).ok()?;
            discover(&mut conn).ok()
        });
        assert!(peer.accepting);
    }

    /// Opens a socket that sends nothing and sits in a handshake.
    fn silent(addr: SocketAddr) -> TcpStream {
        TcpStream::connect(addr).expect("silent connect")
    }

    fn wait_for_peak(slots: &Slots, count: usize) {
        let limit = Instant::now() + TEST_IO;
        while slots.peak() < count {
            assert!(Instant::now() < limit, "peak stayed at {}", slots.peak());
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_silent_peer_does_not_delay_a_whole_session() {
        let rig = Rig::with_limits("silent-peer", one_address());
        let input = rig.scratch.write("note.txt", b"hello");
        let quiet: Vec<_> = (0..3).map(|_| silent(rig.server.local_addr())).collect();
        wait_for_peak(&rig.server.handshakes, 3);

        let started = Instant::now();
        let outcome = rig.send(&input);

        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        drop(quiet);
    }

    #[test]
    fn at_most_eight_handshakes_run_and_a_finished_one_frees_its_place() {
        let rig = Rig::with_limits("eight-handshakes", one_address());
        let addr = rig.server.local_addr();
        let mut quiet: Vec<_> = (0..MAX_HANDSHAKES).map(|_| silent(addr)).collect();
        // More wait in the backlog, and must not start a handshake.
        quiet.extend((0..4).map(|_| silent(addr)));
        wait_for_peak(&rig.server.handshakes, MAX_HANDSHAKES);

        let client = identity();
        let (done_tx, done) = mpsc::channel();
        let waiting = thread::spawn(move || {
            let _ = done_tx.send(connect(addr, &client, PeerPolicy::AnyValid).map(|_| ()));
        });
        assert!(
            done.recv_timeout(Duration::from_millis(500)).is_err(),
            "a ninth handshake ran beside eight others"
        );
        assert_eq!(rig.server.handshakes.peak(), MAX_HANDSHAKES);

        // Closing a socket ends its handshake at once. The four behind it end the same way.
        drop(quiet);
        let result = done.recv_timeout(Duration::from_secs(5)).expect("the peer got its place");
        result.expect("handshake");
        waiting.join().unwrap();
        assert_eq!(rig.server.handshakes.peak(), MAX_HANDSHAKES);
    }

    #[test]
    fn silent_sockets_give_their_handshake_places_back_in_time_for_a_paired_peer() {
        let rig = Rig::with_limits("silent-places", one_address());
        rig.pair_client();
        let addr = rig.server.local_addr();
        let mut quiet: Vec<_> = (0..MAX_HANDSHAKES).map(|_| silent(addr)).collect();
        quiet.extend((0..4).map(|_| silent(addr)));

        let started = Instant::now();
        let peer = connect(addr, &rig.client, PeerPolicy::Pinned(rig.host.device.device_id.clone()))
            .map_err(|err| err.to_string())
            .and_then(|mut conn| discover(&mut conn).map_err(|outcome| format!("{outcome:?}")));
        let waited = started.elapsed();
        assert!(peer.is_ok(), "after {waited:?}: {peer:?}");
        // The ClientHello limit is 2 s, and the four in the backlog take their places beside it.
        assert!(waited < Duration::from_secs(4), "{waited:?}");
        drop(quiet);
    }

    #[test]
    fn a_session_gives_its_handshake_place_back() {
        let rig = Rig::new("place-back").replying(Reply::Hold);
        rig.pair_client();
        let mut sessions = Vec::new();
        for count in 1..=MAX_HANDSHAKES + 2 {
            let (mut conn, _) = rig.discovered();
            write(&mut conn, &small_ask());
            rig.wait_for_prompts(count);
            sessions.push(conn);
        }
        assert_eq!(rig.prompts(), MAX_HANDSHAKES + 2);
    }

    #[test]
    fn a_session_past_the_limit_is_closed() {
        let rig = Rig::new("session-limit").replying(Reply::Hold);
        rig.pair_client();
        let mut sessions = Vec::new();
        for count in 1..=MAX_SESSIONS {
            let (mut conn, _) = rig.discovered();
            write(&mut conn, &small_ask());
            rig.wait_for_prompts(count);
            sessions.push(conn);
        }

        let mut late = rig.dial();
        // The server may have closed already, so this write can fail.
        let _ = send_message(&mut late, &Message::Discover { version: 1 });
        assert!(wire::read_frame(&mut late).is_err(), "the server took a session past its limit");

        // An ended session frees its place. Dropping its connection ends it.
        sessions.pop();
        assert_eq!(rig.report().outcome.state(), State::Failed);
        let (_conn, accepting) = rig.discovered();
        assert!(accepting);
    }

    #[test]
    fn stop_ends_the_accept_loop_while_it_waits_for_a_place() {
        let rig = Rig::with_limits("stop", one_address());
        let addr = rig.server.local_addr();
        let quiet: Vec<_> = (0..MAX_HANDSHAKES).map(|_| silent(addr)).collect();
        wait_for_peak(&rig.server.handshakes, MAX_HANDSHAKES);
        // The peak is reached inside `acquire`. Give the loop time to take the eighth socket
        // and come back to wait for a ninth place.
        thread::sleep(Duration::from_millis(100));

        let Rig { server, scratch, .. } = rig;
        let started = Instant::now();
        server.stop();
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert!(TcpStream::connect(addr).is_err(), "the port stays open after stop");
        drop((quiet, scratch));
    }

    fn with_item(item: Item) -> Message {
        ask(vec![item], 0)
    }

    fn url_item(content: &str) -> Item {
        Item {
            id: "1".to_owned(),
            kind: "url".to_owned(),
            path: None,
            size: None,
            content: Some(content.to_owned()),
            preview: None,
            mtime: None,
        }
    }

    fn text_item(id: &str, preview: &str, size: u64) -> Item {
        Item {
            id: id.to_owned(),
            kind: "text".to_owned(),
            path: None,
            size: Some(size),
            content: None,
            preview: Some(preview.to_owned()),
            mtime: None,
        }
    }

    /// `count` texts of `size` bytes, each with no preview.
    fn texts_of(count: u64, size: u64) -> Vec<Item> {
        (1..=count).map(|id| text_item(&id.to_string(), "", size)).collect()
    }

    fn dir_item(path: &str) -> Item {
        Item { size: None, kind: "dir".to_owned(), ..file_item("1", path, 0) }
    }

    fn image_item(id: &str, size: u64) -> Item {
        Item { path: None, kind: "image".to_owned(), ..file_item(id, "a", size) }
    }

    fn with_preview(preview: String) -> Message {
        let Message::Ask { transfer_id, sender_name, items, total_size, .. } = small_ask() else {
            unreachable!()
        };
        Message::Ask { transfer_id, sender_name, items, total_size, preview_jpeg: Some(preview) }
    }

    fn jpeg(length: usize) -> String {
        let mut bytes = vec![0xff, 0xd8, 0xff];
        bytes.resize(length, 0);
        base64::encode(&bytes)
    }

    fn with_ids(transfer_id: &str, sender_name: &str) -> Message {
        Message::Ask {
            transfer_id: transfer_id.to_owned(),
            sender_name: sender_name.to_owned(),
            items: vec![file_item("1", "a.txt", 5)],
            total_size: 5,
            preview_jpeg: None,
        }
    }

    #[test]
    fn an_ask_that_breaks_section_5_4_is_refused_without_a_prompt() {
        let long_id = "1".repeat(33);
        let text = text_item("1", "x", MIB as u64 + 1);
        let long_preview = "p".repeat(wire::MAX_TEXT_PREVIEW + 1);
        let mut text_no_preview = text_item("1", "", 1);
        text_no_preview.preview = None;
        let mut text_with_path = text_item("1", "a", 1);
        text_with_path.path = Some("a".to_owned());
        let mut text_with_content = text_item("1", "a", 1);
        text_with_content.content = Some("a".to_owned());
        let mut text_with_mtime = text_item("1", "a", 1);
        text_with_mtime.mtime = Some(1);
        let mut file_with_preview = file_item("1", "a.txt", 0);
        file_with_preview.preview = Some(String::new());
        let mut dir_with_preview = dir_item("a");
        dir_with_preview.preview = Some(String::new());
        let mut url_with_preview = url_item("http://example.com");
        url_with_preview.preview = Some("http".to_owned());
        let mut with_content = file_item("1", "a.txt", 0);
        with_content.content = Some("http://example.com".to_owned());
        let mut url_with_size = url_item("http://example.com");
        url_with_size.size = Some(0);
        let mut url_with_path = url_item("http://example.com");
        url_with_path.path = Some("a".to_owned());
        let mut url_with_mtime = url_item("http://example.com");
        url_with_mtime.mtime = Some(1);
        let mut dir_with_size = dir_item("a");
        dir_with_size.size = Some(0);
        let mut no_path = file_item("1", "a", 0);
        no_path.path = None;
        let mut no_size = file_item("1", "a", 0);
        no_size.size = None;
        let image_max = wire::MAX_IMAGE_SIZE;
        let mut image_no_size = image_item("1", 100);
        image_no_size.size = None;
        let mut image_with_path = image_item("1", 100);
        image_with_path.path = Some("a.png".to_owned());
        let mut image_with_preview = image_item("1", 100);
        image_with_preview.preview = Some(String::new());
        let mut image_with_content = image_item("1", 100);
        image_with_content.content = Some("a".to_owned());
        let mut image_with_mtime = image_item("1", 100);
        image_with_mtime.mtime = Some(1);

        let cases: Vec<(&str, Message)> = vec![
            ("uppercase uuid", with_ids(&TRANSFER_ID.to_uppercase(), "Mac")),
            ("short uuid", with_ids("123e4567", "Mac")),
            ("no hyphens", with_ids(&TRANSFER_ID.replace('-', "0"), "Mac")),
            ("empty name", with_ids(TRANSFER_ID, "")),
            ("long name", with_ids(TRANSFER_ID, &"n".repeat(256))),
            ("no items", ask(vec![], 0)),
            ("empty id", with_item(file_item("", "a.txt", 0))),
            ("long id", with_item(file_item(&long_id, "a.txt", 0))),
            ("unknown kind", with_item(Item { kind: "folder".into(), ..dir_item("a") })),
            ("file without path", with_item(no_path)),
            ("file without size", with_item(no_size)),
            ("file with content", with_item(with_content)),
            ("dir with size", with_item(dir_with_size)),
            ("text over its limit", ask(vec![text], MIB as u64 + 1)),
            ("texts over their shared limit", ask(texts_of(5, MIB as u64), 5 * MIB as u64)),
            ("text with no preview", ask(vec![text_no_preview], 1)),
            ("text with a path", ask(vec![text_with_path], 1)),
            ("text with content", ask(vec![text_with_content], 1)),
            ("text with mtime", ask(vec![text_with_mtime], 1)),
            ("preview over its limit", ask(vec![text_item("1", &long_preview, 300)], 300)),
            ("preview longer than the text", ask(vec![text_item("1", "abc", 2)], 2)),
            ("file with a preview", with_item(file_with_preview)),
            ("dir with a preview", with_item(dir_with_preview)),
            ("url with a preview", with_item(url_with_preview)),
            ("url with spaces", with_item(url_item("http://example.com/a b"))),
            ("url with a newline", with_item(url_item("http://example.com/\nb"))),
            ("url with a bidi control", with_item(url_item("http://example.com/\u{202E}b"))),
            ("url with an empty host", with_item(url_item("http:///etc/passwd"))),
            ("file url", with_item(url_item("file:///etc/passwd"))),
            ("url with size", with_item(url_with_size)),
            ("url with path", with_item(url_with_path)),
            ("url with mtime", with_item(url_with_mtime)),
            ("ftp url", with_item(url_item("ftp://example.com/a"))),
            ("javascript url", with_item(url_item("javascript:alert(1)"))),
            ("url with no host", with_item(url_item("http://"))),
            ("url over its limit", with_item(url_item(&format!("http://{}", "a".repeat(2042))))),
            ("preview not base64", with_preview("not base64!".to_owned())),
            ("preview not a jpeg", with_preview(base64::encode(b"GIF89a"))),
            ("preview too large", with_preview(jpeg(MAX_PREVIEW_JPEG + 1))),
            ("wrong total", ask(vec![file_item("1", "a.txt", 5)], 6)),
            ("repeated id", ask(vec![file_item("1", "a", 0), file_item("1", "b", 0)], 0)),
            ("bad path", with_item(file_item("1", "../a.txt", 0))),
            ("image without size", with_item(image_no_size)),
            ("image with a path", ask(vec![image_with_path], 100)),
            ("image with a preview", ask(vec![image_with_preview], 100)),
            ("image with content", ask(vec![image_with_content], 100)),
            ("image with mtime", ask(vec![image_with_mtime], 100)),
            ("image under a header", ask(vec![image_item("1", 32)], 32)),
            ("image over its limit", ask(vec![image_item("1", image_max + 1)], image_max + 1)),
            ("two images", ask(vec![image_item("1", 100), image_item("2", 100)], 200)),
            ("image and text", ask(vec![image_item("1", 100), text_item("2", "", 1)], 101)),
            ("text and image", ask(vec![text_item("1", "", 1), image_item("2", 100)], 101)),
            ("a link and an image", ask(vec![url_item("http://a.example"), image_item("2", 100)], 100)),
            ("image of the wrong total", ask(vec![image_item("1", 100)], 99)),
        ];

        let rig = Rig::new("bad-asks");
        for (name, message) in cases {
            let (mut conn, _) = rig.discovered();
            write(&mut conn, &message);
            let invalid = Some(RejectReason::InvalidAsk);
            let answer = read(&mut conn);
            assert_eq!(answer, Message::AskResponse { accepted: false, reason: invalid }, "{name}");
            let report = rig.report();
            assert!(
                matches!(report.outcome, Outcome::Failed(Failure::Refused(RejectReason::InvalidAsk))),
                "{name}: {:?}",
                report.outcome
            );
            if let Some(id) = report.transfer_id {
                assert!(is_uuid(&id), "{name}: a report carried a text that is no uuid");
            }
        }
        assert_eq!(rig.prompts(), 0);
        assert!(rig.scratch.settled().is_empty());
    }

    #[test]
    fn an_ask_at_every_limit_reaches_the_prompt() {
        let cases: Vec<Message> = vec![
            with_ids(TRANSFER_ID, &"n".repeat(255)),
            with_item(file_item(&"1".repeat(32), "a.txt", 0)),
            with_item(url_item(&format!("http://{}", "a".repeat(2041)))),
            with_item(url_item("HTTPS://example.com")),
            with_preview(jpeg(MAX_PREVIEW_JPEG)),
            ask(vec![text_item("1", "a", MIB as u64)], MIB as u64),
            ask(texts_of(4, MIB as u64), 4 * MIB as u64),
            ask(vec![text_item("1", &format!("{}\u{11F}", "a".repeat(254)), 300)], 300),
        ];
        let rig = Rig::new("limits").replying(Reply::Decline);
        let total = cases.len();
        for message in cases {
            let (mut conn, _) = rig.discovered();
            write(&mut conn, &message);
            let declined = Some(RejectReason::Declined);
            assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: declined });
        }
        assert_eq!(rig.prompts(), total);
    }

    fn holds(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }

    /// The bytes of the text that the preview leaves out. Only data frames may carry them.
    const PAST_THE_PREVIEW: &str = "the rest of this text waits for the accept";

    fn long_text() -> (String, Manifest) {
        let text = format!("{}{PAST_THE_PREVIEW}", "p".repeat(wire::MAX_TEXT_PREVIEW));
        let mut manifest = Manifest::default();
        manifest.add_text(text.clone()).unwrap();
        (text, manifest)
    }

    /// Reads the Ask as raw bytes, and looks for anything more while no answer has gone out.
    fn read_ask_and_wait(conn: &mut Connection) -> Vec<u8> {
        answer_discover(conn, true);
        let body = wire::read_frame(conn).expect("Ask");
        thread::sleep(Duration::from_millis(200));
        assert!(!conn.poll_incoming().unwrap(), "a frame followed the Ask before an answer");
        body
    }

    #[test]
    fn the_full_text_is_not_on_the_wire_before_the_accept() {
        let (text, manifest) = long_text();
        let script = move |conn: &mut Connection| {
            let body = read_ask_and_wait(conn);
            assert!(!holds(&body, PAST_THE_PREVIEW.as_bytes()), "the Ask carries the full text");
            let Message::Ask { transfer_id, items, total_size, .. } = wire::decode_message(&body).unwrap() else {
                panic!("expected Ask");
            };
            assert_eq!(items[0].preview.as_deref(), Some(&text[..wire::MAX_TEXT_PREVIEW]));
            assert_eq!(total_size, text.len() as u64);

            write(conn, &Message::AskResponse { accepted: true, reason: None });
            let Message::FileStart { item_id, size } = read(conn) else {
                panic!("expected FileStart");
            };
            assert_eq!((item_id.as_str(), size), ("1", text.len() as u64));
            let data = wire::read_frame(conn).expect("data");
            assert_eq!(data, text.as_bytes(), "the rest comes after the accept");
            assert!(matches!(read(conn), Message::Complete { .. }));
            write(conn, &Message::Ack { transfer_id, status: AckStatus::Ok });
        };
        let (outcome, _) =
            send_manifest_timed(manifest, Limits::DEFAULT, &Cancel::new(), &mut |_| {}, script);
        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
    }

    #[test]
    fn a_declined_text_is_never_sent() {
        let (_, manifest) = long_text();
        let script = |conn: &mut Connection| {
            let body = read_ask_and_wait(conn);
            assert!(!holds(&body, PAST_THE_PREVIEW.as_bytes()));
            let declined = Some(RejectReason::Declined);
            write(conn, &Message::AskResponse { accepted: false, reason: declined });
            let next = wire::read_frame(conn);
            assert!(matches!(next, Err(WireError::Io(_))), "{next:?}");
        };
        let (outcome, _) =
            send_manifest_timed(manifest, Limits::DEFAULT, &Cancel::new(), &mut |_| {}, script);
        assert!(matches!(outcome, Outcome::Declined), "{outcome:?}");
    }

    /// A text a preview could hold whole. Only data frames may carry it.
    const SHORT_TEXT: &str = "hunter2-otp-493021";

    fn short_text() -> Manifest {
        let mut manifest = Manifest::default();
        manifest.add_text(SHORT_TEXT.to_owned()).unwrap();
        manifest
    }

    #[test]
    fn a_short_text_is_not_on_the_wire_before_the_accept() {
        let script = |conn: &mut Connection| {
            let body = read_ask_and_wait(conn);
            assert!(!holds(&body, SHORT_TEXT.as_bytes()), "the Ask carries the text");
            let Message::Ask { transfer_id, items, total_size, .. } = wire::decode_message(&body).unwrap() else {
                panic!("expected Ask");
            };
            assert_eq!(items[0].preview.as_deref(), Some(""));
            assert_eq!(total_size, SHORT_TEXT.len() as u64);

            write(conn, &Message::AskResponse { accepted: true, reason: None });
            assert!(matches!(read(conn), Message::FileStart { .. }));
            let data = wire::read_frame(conn).expect("data");
            assert_eq!(data, SHORT_TEXT.as_bytes(), "the text comes after the accept");
            assert!(matches!(read(conn), Message::Complete { .. }));
            write(conn, &Message::Ack { transfer_id, status: AckStatus::Ok });
        };
        let (outcome, _) =
            send_manifest_timed(short_text(), Limits::DEFAULT, &Cancel::new(), &mut |_| {}, script);
        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
    }

    #[test]
    fn a_declined_short_text_never_reaches_the_peer() {
        let script = |conn: &mut Connection| {
            let body = read_ask_and_wait(conn);
            assert!(!holds(&body, SHORT_TEXT.as_bytes()), "the Ask carries the text");
            let declined = Some(RejectReason::Declined);
            write(conn, &Message::AskResponse { accepted: false, reason: declined });
            let next = wire::read_frame(conn);
            assert!(matches!(next, Err(WireError::Io(_))), "{next:?}");
        };
        let (outcome, _) =
            send_manifest_timed(short_text(), Limits::DEFAULT, &Cancel::new(), &mut |_| {}, script);
        assert!(matches!(outcome, Outcome::Declined), "{outcome:?}");
    }

    #[test]
    fn text_and_links_arrive_as_events_and_never_as_files() {
        let rig = Rig::new("text-events");
        let folder = rig.scratch.source.join("folder");
        rig.scratch.write("folder/a.txt", b"first");
        rig.scratch.write("folder/b.txt", b"second");
        let mut manifest = expand(&[&folder]).unwrap();
        manifest.add_text("Merhaba d\u{fc}nya".to_owned()).unwrap();
        manifest.add_url("https://example.com/a?b=c".to_owned()).unwrap();
        manifest.add_text("second text".to_owned()).unwrap();

        let outcome = rig.send_manifest(manifest);

        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
        let report = rig.report();
        let Outcome::Done { delivered } = report.outcome else {
            panic!("receiver ended with {:?}", report.outcome);
        };
        assert_eq!(delivered.texts, ["Merhaba d\u{fc}nya", "second text"]);
        assert_eq!(delivered.urls, ["https://example.com/a?b=c"]);
        let scratch = &rig.scratch;
        let files = [scratch.arrived_at(&["folder", "a.txt"]), scratch.arrived_at(&["folder", "b.txt"])];
        assert_eq!(delivered.files, files);
        assert_eq!(scratch.received(), ["folder"]);
        assert_eq!(names_in(&scratch.destination.join("folder")), ["a.txt", "b.txt"]);

        let prompt = rig.host.last_prompt.lock().unwrap();
        let items = &prompt.as_ref().expect("a prompt").items;
        assert_eq!(items[3].preview.as_deref(), Some(""));
        assert_eq!(items[4].content.as_deref(), Some("https://example.com/a?b=c"));
    }

    #[test]
    fn a_text_of_exactly_1_mib_arrives_with_characters_cut_by_frames() {
        let rig = Rig::new("text-limit");
        let text = format!("a{}bbb", "\u{1F600}".repeat((MIB - 1) / 4));
        assert_eq!(text.len(), MIB);
        assert!(!text.is_char_boundary(CHUNK_SIZE), "a frame must cut a character");
        let mut manifest = Manifest::default();
        manifest.add_text(text.clone()).unwrap();

        let outcome = rig.send_manifest(manifest);

        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
        let report = rig.report();
        let Outcome::Done { delivered } = report.outcome else {
            panic!("receiver ended with {:?}", report.outcome);
        };
        assert_eq!(delivered.texts, [text]);
        assert!(rig.scratch.received().is_empty());
        assert!(!rig.host.temp_at_report.load(Ordering::SeqCst));
    }

    #[test]
    fn text_and_links_arrive_with_no_destination_folder() {
        let rig = Rig::new("text-no-folder");
        fs::remove_dir_all(&rig.scratch.destination).unwrap();
        let mut manifest = Manifest::default();
        manifest.add_text("hello".to_owned()).unwrap();
        manifest.add_url("http://example.com".to_owned()).unwrap();

        let outcome = rig.send_manifest(manifest);

        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
        assert_eq!(rig.report().outcome.state(), State::Done);
        assert!(!rig.scratch.destination.exists());
    }

    /// Runs a hand-driven sender whose text breaks a rule only the whole text can show.
    fn expect_bad_text(rig: &Rig, preview: &str, frames: &[&[u8]], expected: fn(&ReceiveError) -> bool) {
        let size = frames.iter().map(|frame| frame.len() as u64).sum();
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &ask(vec![text_item("1", preview, size)], size));
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: true, reason: None });
        write(&mut conn, &Message::FileStart { item_id: "1".to_owned(), size });
        for frame in frames {
            wire::write_frame(&mut conn, frame).unwrap();
            conn.flush().unwrap();
        }
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        match rig.report().outcome {
            Outcome::Failed(Failure::Receive(err)) if expected(&err) => {}
            other => panic!("expected the text to fail, got {other:?}"),
        }
        drop(conn);
        assert!(rig.scratch.settled().is_empty());
    }

    #[test]
    fn text_that_is_not_valid_utf8_aborts_the_transfer() {
        let rig = Rig::new("text-utf8");
        let not_utf8 = |err: &ReceiveError| matches!(err, ReceiveError::NotUtf8);
        expect_bad_text(&rig, "abc", &[b"abc\xff\xfe"], not_utf8);
        expect_bad_text(&rig, "", &[b"\xc0\x80"], not_utf8);
        // A character that starts in one frame and never ends.
        expect_bad_text(&rig, "ab", &[b"ab", b"\xf0\x9f\x98"], not_utf8);
    }

    #[test]
    fn text_that_differs_from_what_the_person_saw_aborts_the_transfer() {
        let rig = Rig::new("text-preview");
        let mismatch = |err: &ReceiveError| matches!(err, ReceiveError::PreviewMismatch);
        expect_bad_text(&rig, "harmless", &[b"something else"], mismatch);
    }

    #[test]
    fn a_cancel_inside_a_text_ends_both_sides_with_no_text_delivered() {
        let rig = Rig::new("text-cancel");
        let mut manifest = Manifest::default();
        manifest.add_text("x".repeat(MIB)).unwrap();
        let cancel = Cancel::new();
        let stop = cancel.clone();

        let mut conn = rig.dial();
        let peer = discover(&mut conn).expect("discover");
        let outcome = send(&mut conn, &peer, outgoing(manifest), &cancel, &mut |progress| {
            if progress.bytes_done > 0 {
                stop.request();
            }
        });

        assert!(matches!(outcome, Outcome::Cancelled(CancelReason::User)), "{outcome:?}");
        let report = rig.report();
        assert!(matches!(report.outcome, Outcome::Cancelled(CancelReason::User)), "{:?}", report.outcome);
        assert!(rig.scratch.settled().is_empty());
    }

    #[test]
    fn a_malformed_ask_gets_invalid_ask_and_other_garbage_gets_cancel() {
        let rig = Rig::new("malformed");
        let cases: [&[u8]; 3] = [
            br#"{"type":"Ask","transfer_id":7}"#,
            br#"{"type":"Ask"}"#,
            br#"{"type":"Ask","transfer_id":"x","sender_name":"a","total_size":0,"items":[{"kind":"file"}]}"#,
        ];
        for body in cases {
            let (mut conn, _) = rig.discovered();
            wire::write_frame(&mut conn, body).unwrap();
            conn.flush().unwrap();
            let invalid = Some(RejectReason::InvalidAsk);
            assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: invalid });
            assert_eq!(rig.report().transfer_id, None);
        }

        let cases: [&[u8]; 3] = [br#"{"type":"Nope"}"#, br#"[1,2]"#, br#"{"type":"Ack"}"#];
        for body in cases {
            let (mut conn, _) = rig.discovered();
            wire::write_frame(&mut conn, body).unwrap();
            conn.flush().unwrap();
            assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        }
        rig.assert_no_report();
        assert_eq!(rig.prompts(), 0);
    }

    #[test]
    fn a_frame_of_the_wrong_kind_after_discover_gets_cancel() {
        let rig = Rig::new("wrong-after-discover");
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        rig.assert_no_report();
    }

    #[test]
    fn ask_without_discover_is_refused() {
        let rig = Rig::new("no-discover");
        let mut conn = rig.dial();
        write(&mut conn, &small_ask());
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        assert_eq!(rig.prompts(), 0);
    }

    #[test]
    fn another_protocol_version_gets_cancel_version() {
        let rig = Rig::new("version");
        let mut conn = rig.dial();
        write(&mut conn, &Message::Discover { version: 2 });
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Version });
    }

    #[test]
    fn a_sender_reports_cancel_version_from_discover() {
        let scratch = Scratch::new("cancel-version");
        let input = scratch.write("note.txt", b"hello");
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            assert!(matches!(read(conn), Message::Discover { .. }));
            write(conn, &Message::Cancel { reason: CancelReason::Version });
        });
        assert!(matches!(outcome, Outcome::Cancelled(CancelReason::Version)), "{outcome:?}");
    }

    #[test]
    fn a_sender_refuses_a_bad_discover_response() {
        fn bad_version() -> Message {
            let Message::DiscoverResponse { name, model, os, trust, media, accepting, .. } = response(true)
            else {
                unreachable!()
            };
            Message::DiscoverResponse { version: 2, name, model, os, trust, media, accepting, control: false }
        }
        fn empty_name() -> Message {
            let Message::DiscoverResponse { version, model, os, trust, media, accepting, .. } = response(true)
            else {
                unreachable!()
            };
            Message::DiscoverResponse { version, name: String::new(), model, os, trust, media, accepting, control: false }
        }
        let scratch = Scratch::new("bad-response");
        let input = scratch.write("note.txt", b"hello");
        for reply in [bad_version(), empty_name(), Message::Discover { version: 1 }] {
            let outcome = send_to(&input, Limits::DEFAULT, move |conn| {
                assert!(matches!(read(conn), Message::Discover { .. }));
                write(conn, &reply);
                assert_eq!(read(conn), Message::Cancel { reason: CancelReason::Error });
            });
            assert!(matches!(outcome, Outcome::Failed(Failure::Protocol(_))), "{outcome:?}");
        }
    }

    #[test]
    fn a_sender_gives_up_on_a_silent_receiver_at_the_discover_limit() {
        let scratch = Scratch::new("silent-receiver");
        let input = scratch.write("note.txt", b"hello");
        let limits = Limits { discover: Duration::from_millis(200), ..Limits::DEFAULT };
        let started = Instant::now();
        let outcome = send_to(&input, limits, |conn| {
            assert!(matches!(read(conn), Message::Discover { .. }));
            assert!(wire::read_frame(conn).is_err(), "the sender hangs up");
        });
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert!(matches!(outcome, Outcome::Failed(Failure::Connection(_))), "{outcome:?}");
    }

    #[test]
    fn a_sender_fails_when_the_receiver_leaves_before_answering() {
        let scratch = Scratch::new("receiver-leaves");
        let input = scratch.write("note.txt", b"hello");
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            answer_discover(conn, true);
            assert!(matches!(read(conn), Message::Ask { .. }));
        });
        assert!(matches!(outcome, Outcome::Failed(Failure::Connection(_))), "{outcome:?}");
    }

    #[test]
    fn a_silent_or_dripping_peer_cannot_hold_a_session_past_the_limit() {
        let short = Duration::from_millis(300);
        let limits = Limits {
            discover: short,
            first_request: short,
            unpaired_discover: short,
            unpaired_first_request: short,
            ..Limits::DEFAULT
        };
        let rig = Rig::with_limits("drip", limits);

        // A drip inside `Discover`, then a drip inside the first request.
        for discovered in [false, true] {
            let mut conn = if discovered { rig.discovered().0 } else { rig.dial() };
            let started = Instant::now();
            let header = 200u32.to_be_bytes();
            let drip = header.into_iter().chain(std::iter::repeat_n(b' ', 200));
            let mut closed = false;
            for byte in drip {
                if conn.write_all(&[byte]).and_then(|()| conn.flush()).is_err()
                    || conn.poll_incoming().unwrap_or(true)
                {
                    closed = true;
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            assert!(closed, "the drip was never cut off");
            assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        }

        // Silence after `DiscoverResponse` ends quietly: that sender only looked.
        let (mut conn, _) = rig.discovered();
        assert!(wire::read_frame(&mut conn).is_err(), "the session must close");
        rig.assert_no_report();
    }

    #[test]
    fn pair_start_without_a_code_on_show_gets_cancel() {
        let rig = Rig::new("no-code");
        let (mut conn, _) = rig.discovered();
        write(
            &mut conn,
            &Message::PairStart { pake_msg: "AAAA".into(), name: "Mac".into(), os: Os::Macos },
        );
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        assert!(rig.host.peers.lock().unwrap().0.is_empty());
    }

    #[test]
    fn pairing_can_start_long_after_discover() {
        let limits = Limits { discover: Duration::from_millis(200), ..Limits::DEFAULT };
        let rig = Rig::new("slow-code");
        let code = Arc::new(PendingCode::issue().unwrap());
        *rig.host.code.lock().unwrap() = Some(Arc::clone(&code));
        let mut conn = rig.dial();
        let peer = discover_within(limits, &mut conn).unwrap();

        // The person is typing the code, and the limit on `DiscoverResponse` is over.
        thread::sleep(Duration::from_millis(400));

        let local = Device { device_id: rig.client.device_id().to_owned(), ..device(&rig.client) };
        let mut pinned = MemoryPeers::default();
        let paired = initiate(&mut conn, local.local(), peer.claim(), code.code(), &mut pinned);
        assert!(paired.is_ok(), "{paired:?}");
    }

    #[test]
    fn pair_start_with_a_code_on_show_pins_both_sides_and_the_next_send_is_paired() {
        let rig = Rig::new("pairing").hidden();
        let code = Arc::new(PendingCode::issue().unwrap());
        *rig.host.code.lock().unwrap() = Some(Arc::clone(&code));

        let mut conn = rig.dial();
        let peer = discover(&mut conn).unwrap();
        assert!(!peer.accepting, "pairing does not need the peer to accept transfers");
        let local = Device {
            device_id: rig.client.device_id().to_owned(),
            name: "Eldrova's Mac".to_owned(),
            model: "MacBook".to_owned(),
            os: Os::Macos,
            media: Media { heif: true, image: false },
        };
        let mut pinned = MemoryPeers::default();
        let paired = initiate(&mut conn, local.local(), peer.claim(), code.code(), &mut pinned).unwrap();
        assert_eq!(paired.name, "Eldrova's PC");

        let result = rig.host.pairings.lock().unwrap().recv_timeout(TEST_IO).expect("pairing ended");
        assert_eq!(result.expect("paired").device_id, rig.client.device_id());

        let mut conn = rig.dial();
        let peer = discover(&mut conn).unwrap();
        assert_eq!(peer.trust, Trust::Paired);
        assert!(peer.accepting);
    }

    /// A hand-driven sender past the accept of `ask`.
    fn accepted(rig: &Rig, message: &Message) -> Connection {
        let (mut conn, _) = rig.discovered();
        write(&mut conn, message);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: true, reason: None });
        conn
    }

    /// Waits until the receiver's temp folder is gone and returns the report.
    fn failed_and_clean(rig: &Rig) -> Report {
        let report = rig.report();
        assert_eq!(report.outcome.state(), State::Failed, "{:?}", report.outcome);
        assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
        report
    }

    #[test]
    fn complete_for_another_transfer_is_refused() {
        let rig = Rig::new("wrong-complete");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        wire::write_frame(&mut conn, b"hello").unwrap();
        let other = "00000000-0000-4000-8000-000000000000".to_owned();
        write(&mut conn, &Message::Complete { transfer_id: other });

        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        failed_and_clean(&rig);
    }

    #[test]
    fn data_for_an_undeclared_item_aborts() {
        let rig = Rig::new("undeclared");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::FileStart { item_id: "9".into(), size: 5 });

        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        let report = failed_and_clean(&rig);
        assert!(
            matches!(report.outcome, Outcome::Failed(Failure::Receive(ReceiveError::UndeclaredItem))),
            "{:?}",
            report.outcome
        );
    }

    #[test]
    fn data_past_the_declared_size_aborts() {
        let rig = Rig::new("overrun");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        wire::write_frame(&mut conn, b"hello!").unwrap();
        conn.flush().unwrap();

        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        failed_and_clean(&rig);
    }

    #[test]
    fn complete_before_the_data_answers_ack_failed() {
        let rig = Rig::new("early-complete");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &small_complete());

        let failed = Message::Ack { transfer_id: TRANSFER_ID.to_owned(), status: AckStatus::Failed };
        assert_eq!(read(&mut conn), failed);
        failed_and_clean(&rig);
    }

    #[test]
    fn ack_ok_comes_only_with_the_file_in_place() {
        let rig = Rig::new("ack-order");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        wire::write_frame(&mut conn, b"hello").unwrap();
        conn.flush().unwrap();
        thread::sleep(Duration::from_millis(100));
        let in_flight = rig.scratch.received();
        assert_eq!(in_flight.len(), 1);
        assert!(in_flight[0].starts_with(".osprey-receive-"), "{in_flight:?}");
        assert!(!rig.scratch.destination.join("a.txt").exists(), "the file moved before Complete");

        write(&mut conn, &small_complete());

        let ok = Message::Ack { transfer_id: TRANSFER_ID.to_owned(), status: AckStatus::Ok };
        assert_eq!(read(&mut conn), ok);
        assert_eq!(fs::read(rig.scratch.destination.join("a.txt")).unwrap(), b"hello");
        assert_eq!(rig.scratch.received(), ["a.txt"]);
    }

    #[test]
    fn a_control_frame_of_another_kind_during_data_aborts() {
        let rig = Rig::new("wrong-frame");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::Discover { version: 1 });

        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        failed_and_clean(&rig);
    }

    #[test]
    fn a_cancel_between_items_cancels_and_cleans_up() {
        let rig = Rig::new("cancel-between");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::Cancel { reason: CancelReason::User });

        let report = rig.report();
        assert!(matches!(report.outcome, Outcome::Cancelled(CancelReason::User)), "{:?}", report.outcome);
        assert!(rig.scratch.settled().is_empty());
    }

    #[test]
    fn a_stalled_sender_fails_at_the_data_limit() {
        let limits = Limits { data: Duration::from_millis(200), ..Limits::DEFAULT };
        let rig = Rig::with_limits("stalled", limits);
        let _conn = accepted(&rig, &small_ask());
        let report = failed_and_clean(&rig);
        assert!(matches!(report.outcome, Outcome::Failed(Failure::Connection(_))), "{:?}", report.outcome);
    }

    #[test]
    fn a_dripping_sender_fails_at_the_data_limit() {
        let limits = Limits { data: Duration::from_millis(300), ..Limits::DEFAULT };
        let rig = Rig::with_limits("drip-data", limits);
        let mut conn = accepted(&rig, &small_ask());
        let started = Instant::now();
        // Bytes keep arriving inside one frame header, well under the limit apart, and
        // never make a frame.
        let mut closed = false;
        for byte in std::iter::repeat_n(0u8, 3).chain(std::iter::repeat_n(b'x', 80)) {
            if conn.write_all(&[byte]).and_then(|()| conn.flush()).is_err()
                || conn.poll_incoming().unwrap_or(true)
            {
                closed = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(closed, "the drip was never cut off");
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        failed_and_clean(&rig);
    }

    #[test]
    fn a_lost_connection_during_data_fails_and_cleans_up() {
        let rig = Rig::new("lost");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        wire::write_frame(&mut conn, b"he").unwrap();
        conn.flush().unwrap();
        drop(conn);
        failed_and_clean(&rig);
    }

    /// Runs a real sender against the rig for a file big enough to still be in its first item
    /// when `act` runs, 8 MiB in. Returns the sender's outcome and when `act` ran.
    fn send_and_act(rig: &Rig, input: &Path, cancel: &Cancel, act: impl Fn()) -> (Outcome, Instant) {
        send_and_act_after(8 * MIB as u64, rig, input, cancel, act)
    }

    fn send_and_act_after(
        bytes: u64,
        rig: &Rig,
        input: &Path,
        cancel: &Cancel,
        act: impl Fn(),
    ) -> (Outcome, Instant) {
        let manifest = expand(&[input]).expect("expand");
        let mut conn = rig.dial();
        let peer = discover(&mut conn).expect("discover");
        let mut acted = None;
        let outcome = send(&mut conn, &peer, outgoing(manifest), cancel, &mut |progress| {
            if acted.is_none() && progress.bytes_done >= bytes {
                act();
                acted = Some(Instant::now());
            }
        });
        (outcome, acted.expect("the transfer ended before `act` ran"))
    }

    fn many_files(scratch: &Scratch, count: usize, size: usize) -> PathBuf {
        for index in 0..count {
            scratch.write(&format!("many/{index:05}"), &vec![7; size]);
        }
        scratch.source.join("many")
    }

    /// Times a real disk, so it runs by hand, in a release build, on an idle machine.
    #[test]
    #[ignore = "timing on a real disk"]
    fn a_sender_cancel_behind_many_small_files_reaches_the_receiver_in_time() {
        let rig = Rig::new("cancel-small-files");
        let input = many_files(&rig.scratch, 12_000, 100);
        let cancel = Cancel::new();
        let (outcome, asked) =
            send_and_act_after(200 * 1024, &rig, &input, &cancel, || cancel.request());
        let report = rig.report();

        println!("the receiver reported after {:?}", asked.elapsed());
        assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
        assert_user_cancel(&outcome);
        assert_user_cancel(&report.outcome);
    }

    /// Times a real disk, so it runs by hand, in a release build, on an idle machine.
    #[test]
    #[ignore = "timing on a real disk"]
    fn many_small_files_end_done_on_both_sides() {
        let rig = Rig::new("done-small-files");
        let input = many_files(&rig.scratch, 12_800, 10);
        let started = Instant::now();
        let outcome = rig.send(&input);
        println!("the sender ended after {:?}", started.elapsed());
        assert!(matches!(outcome, Outcome::Done { .. }), "{outcome:?}");
        assert!(matches!(rig.report().outcome, Outcome::Done { .. }));
    }

    const CANCEL_LIMIT: Duration = Duration::from_secs(2);

    fn assert_user_cancel(outcome: &Outcome) {
        assert!(matches!(outcome, Outcome::Cancelled(CancelReason::User)), "{outcome:?}");
    }

    #[test]
    fn a_sender_cancel_inside_an_item_reaches_the_receiver_in_time() {
        let rig = Rig::new("sender-cancels");
        let input = rig.scratch.write("big.bin", &vec![7; 64 * MIB]);
        let cancel = Cancel::new();
        let (outcome, asked) = send_and_act(&rig, &input, &cancel, || cancel.request());
        let report = rig.report();

        assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
        assert_user_cancel(&outcome);
        assert_user_cancel(&report.outcome);
        assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
    }

    #[test]
    fn the_report_of_a_cancel_does_not_wait_for_the_temp_folder() {
        let rig = Rig::new("report-before-cleanup");
        let input = rig.scratch.write("big.bin", &vec![7; 64 * MIB]);
        let cancel = Cancel::new();
        send_and_act(&rig, &input, &cancel, || cancel.request());
        assert_user_cancel(&rig.report().outcome);
        assert!(rig.host.temp_at_report.load(Ordering::SeqCst), "the removal came first");
        assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
    }

    #[test]
    fn a_receiver_cancel_inside_an_item_reaches_the_sender_in_time() {
        let rig = Rig::new("receiver-cancels");
        let input = rig.scratch.write("big.bin", &vec![7; 64 * MIB]);
        // A reset destroys the `Cancel` only some of the time, so one pass proves little.
        for _ in 0..5 {
            let (outcome, asked) = send_and_act(&rig, &input, &Cancel::new(), || rig.cancel().request());
            assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
            assert_user_cancel(&outcome);
            let report = rig.report();
            assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
            assert_user_cancel(&report.outcome);
            assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
        }
    }

    #[test]
    fn both_sides_cancelling_at_once_ends_cancelled_on_both() {
        let rig = Rig::new("both-cancel");
        let input = rig.scratch.write("big.bin", &vec![7; 64 * MIB]);
        let cancel = Cancel::new();
        let (outcome, asked) = send_and_act(&rig, &input, &cancel, || {
            cancel.request();
            rig.cancel().request();
        });
        assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
        // The sender closes with the receiver's `Cancel` unread. On macOS the receiver then saw
        // neither an end of stream nor an error in some runs, and the drain ran to its limit,
        // which is why the report comes first.
        let report = rig.report();
        assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
        assert_user_cancel(&outcome);
        assert_user_cancel(&report.outcome);
        assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
    }

    #[test]
    fn a_sender_cancel_during_the_prompt_closes_it_in_time() {
        let rig = Rig::new("sender-cancels-prompt").replying(Reply::Hold);
        let input = rig.scratch.write("note.txt", b"hello");
        let manifest = expand(&[&input]).unwrap();
        let mut conn = rig.dial();
        let peer = discover(&mut conn).unwrap();
        let cancel = Cancel::new();

        let outcome = thread::scope(|scope| {
            let sending = scope.spawn(|| {
                send(&mut conn, &peer, outgoing(manifest), &cancel, &mut |_| {})
            });
            rig.wait_for_prompts(1);
            let asked = Instant::now();
            cancel.request();
            let report = rig.report();
            assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
            assert_user_cancel(&report.outcome);
            sending.join().unwrap()
        });
        assert_user_cancel(&outcome);
    }

    #[test]
    fn a_receiver_cancel_during_the_prompt_reaches_the_sender_in_time() {
        let rig = Rig::new("receiver-cancels-prompt").replying(Reply::Hold);
        let input = rig.scratch.write("note.txt", b"hello");
        let outcome = thread::scope(|scope| {
            let sending = scope.spawn(|| rig.send(&input));
            rig.wait_for_prompts(1);
            let asked = Instant::now();
            rig.cancel().request();
            let outcome = sending.join().unwrap();
            assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
            outcome
        });
        assert_user_cancel(&outcome);
        assert_user_cancel(&rig.report().outcome);
    }

    #[test]
    fn a_cancel_before_the_ask_sends_no_ask() {
        let scratch = Scratch::new("cancel-first");
        let input = scratch.write("note.txt", b"hello");
        let cancel = Cancel::new();
        cancel.request();
        let outcome = send_watched(&input, Limits::DEFAULT, &cancel, &mut |_| {}, |conn| {
            answer_discover(conn, true);
            assert_eq!(read(conn), Message::Cancel { reason: CancelReason::User });
        });
        assert_user_cancel(&outcome);
    }

    #[test]
    fn a_sender_inside_an_item_puts_a_break_before_its_cancel() {
        let scratch = Scratch::new("break-on-wire");
        let input = scratch.write("big.bin", &vec![7; 64 * MIB]);
        let cancel = Cancel::new();
        let shared = cancel.clone();
        let outcome = send_watched(&input, Limits::DEFAULT, &cancel, &mut |_| {}, move |conn| {
            accept_ask(conn);
            assert!(matches!(read(conn), Message::FileStart { .. }));
            wire::read_frame(conn).expect("first frame");
            shared.request();
            let mut frames = 1;
            let err = loop {
                match wire::read_frame(conn) {
                    Ok(frame) => {
                        assert_eq!(frame.len(), CHUNK_SIZE, "a Cancel landed in the file");
                        frames += 1;
                    }
                    Err(err) => break err,
                }
            };
            assert!(matches!(err, WireError::EmptyFrame), "{err:?}");
            let all = 64 * MIB / CHUNK_SIZE;
            assert!(frames < all * 2 / 3, "{frames} of {all} frames went out after the request");
            assert_eq!(read(conn), Message::Cancel { reason: CancelReason::User });
        });
        assert_user_cancel(&outcome);
    }

    #[test]
    fn a_sender_between_items_sends_a_plain_cancel() {
        let scratch = Scratch::new("no-break");
        scratch.write("folder/1.bin", &vec![1; CHUNK_SIZE]);
        let input = scratch.write("folder/2.bin", b"second").parent().unwrap().to_path_buf();
        let cancel = Cancel::new();
        let mut on_progress = |progress: Progress<'_>| {
            if progress.bytes_done == CHUNK_SIZE as u64 {
                cancel.request();
            }
        };
        let outcome = send_watched(&input, Limits::DEFAULT, &cancel, &mut on_progress, |conn| {
            accept_ask(conn);
            assert!(matches!(read(conn), Message::FileStart { .. }));
            assert_eq!(wire::read_frame(conn).expect("data").len(), CHUNK_SIZE);
            assert_eq!(read(conn), Message::Cancel { reason: CancelReason::User });
        });
        assert_user_cancel(&outcome);
    }

    #[test]
    fn a_file_that_fails_inside_an_item_cancels_the_receiver() {
        let rig = Rig::new("shrinks-mid-send");
        let input = rig.scratch.write("big.bin", &vec![7; 16 * MIB]);
        let shrink = || File::options().write(true).open(&input).unwrap().set_len(MIB as u64).unwrap();
        let manifest = expand(&[&input]).unwrap();
        let mut conn = rig.dial();
        let peer = discover(&mut conn).unwrap();
        let mut shrunk = false;
        let outcome = send(&mut conn, &peer, outgoing(manifest), &Cancel::new(), &mut |progress| {
            if !shrunk && progress.bytes_done > 0 {
                shrink();
                shrunk = true;
            }
        });
        assert!(
            matches!(outcome, Outcome::Failed(Failure::Send(SendError::SizeChanged { .. }))),
            "{outcome:?}"
        );
        let report = rig.report();
        assert!(matches!(report.outcome, Outcome::Cancelled(CancelReason::Error)), "{:?}", report.outcome);
        assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
    }

    fn short_drain() -> Limits {
        Limits { drain: Duration::from_millis(150), ..Limits::DEFAULT }
    }

    #[test]
    fn a_receiver_cancel_does_not_wait_for_a_stalled_frame() {
        let rig = Rig::with_limits("cancel-stalled", short_drain());
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        // A header, and a body that never comes, so the read is inside a frame.
        conn.write_all(&[0, 0, 0, 5, b'h']).unwrap();
        conn.flush().unwrap();
        thread::sleep(Duration::from_millis(250));

        let asked = Instant::now();
        rig.cancel().request();
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::User });
        assert_user_cancel(&rig.report().outcome);
        assert!(asked.elapsed() < Duration::from_secs(1), "{:?}", asked.elapsed());
        assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
    }

    #[test]
    fn a_sender_cancel_does_not_wait_for_a_silent_receiver() {
        let scratch = Scratch::new("cancel-silent");
        let input = scratch.write("note.txt", b"hello");
        let cancel = Cancel::new();
        let shared = cancel.clone();
        let asked = Arc::new(Mutex::new(None));
        let noted = Arc::clone(&asked);
        let outcome = send_watched(&input, Limits::DEFAULT, &cancel, &mut |_| {}, move |conn| {
            answer_discover(conn, true);
            assert!(matches!(read(conn), Message::Ask { .. }));
            thread::sleep(Duration::from_millis(250));
            *noted.lock().unwrap() = Some(Instant::now());
            shared.request();
            assert_eq!(read(conn), Message::Cancel { reason: CancelReason::User });
        });
        let waited = asked.lock().unwrap().unwrap().elapsed();
        assert!(waited < Duration::from_secs(1), "{waited:?}");
        assert_user_cancel(&outcome);
    }

    /// How long after `from` the receiver closes `conn`.
    fn closed_after(conn: &mut Connection, from: Instant) -> Duration {
        let mut discard = [0; 1024];
        while conn.read(&mut discard).is_ok_and(|count| count > 0) {}
        from.elapsed()
    }

    #[test]
    fn a_sender_that_never_closes_holds_the_receiver_only_for_the_drain_limit() {
        let rig = Rig::with_limits("drain-limit", short_drain());
        let mut conn = accepted(&rig, &small_ask());
        let asked = Instant::now();
        rig.cancel().request();
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::User });
        assert_user_cancel(&rig.report().outcome);
        let closed = closed_after(&mut conn, asked);
        assert!(closed >= Duration::from_millis(150), "{closed:?}");
        assert!(closed < Duration::from_secs(1), "{closed:?}");
    }

    #[test]
    fn a_cancel_from_the_peer_is_answered_without_a_drain() {
        let rig = Rig::new("no-drain");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        wire::write_frame(&mut conn, b"he").unwrap();
        wire::write_data_break(&mut conn).unwrap();
        write(&mut conn, &Message::Cancel { reason: CancelReason::User });
        let told = Instant::now();
        // `conn` stays open, as a sender's caller may keep it for a moment.
        assert_user_cancel(&rig.report().outcome);
        assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
        let closed = closed_after(&mut conn, told);
        assert!(closed < Duration::from_secs(1), "{closed:?}");
    }

    #[test]
    fn a_cancel_after_complete_changes_nothing() {
        let scratch = Scratch::new("too-late");
        let input = scratch.write("note.txt", b"hello");
        let cancel = Cancel::new();
        let shared = cancel.clone();
        let outcome = send_watched(&input, Limits::DEFAULT, &cancel, &mut |_| {}, move |conn| {
            let transfer_id = accept_ask(conn);
            read_item(conn, 5);
            shared.request();
            thread::sleep(Duration::from_millis(250));
            write(conn, &Message::Ack { transfer_id, status: AckStatus::Ok });
        });
        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
    }

    #[test]
    fn the_report_comes_before_the_drain_with_the_temp_folder_gone() {
        let rig = Rig::new("temp-first");
        let mut conn = accepted(&rig, &small_ask());
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        wire::write_frame(&mut conn, b"he").unwrap();
        conn.flush().unwrap();
        // The temp folder is there once the receiver has taken the frame.
        let limit = Instant::now() + TEST_IO;
        while rig.scratch.received().is_empty() {
            assert!(Instant::now() < limit, "no temp folder");
            thread::sleep(Duration::from_millis(1));
        }

        let asked = Instant::now();
        rig.cancel().request();
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::User });
        // `conn` stays open, so the 2 s drain has all of its time to run.
        assert_user_cancel(&rig.report().outcome);
        assert!(asked.elapsed() < Duration::from_secs(1), "{:?}", asked.elapsed());
        assert!(rig.scratch.settled().is_empty(), "{:?}", rig.scratch.received());
    }

    /// Sends a large file to a peer that accepts and stops reading, and returns the outcome
    /// and how long the sender took after the accept. It fills the socket at once.
    fn stall_after_accept(
        name: &str,
        cancel: &Cancel,
        during: impl FnOnce() + Send + 'static,
    ) -> (Outcome, Duration) {
        let scratch = Scratch::new(name);
        let input = scratch.write("big.bin", &vec![7; 64 * MIB]);
        let limits = Limits { data: WRITE_LIMIT, ..Limits::DEFAULT };
        let accepted = Arc::new(Mutex::new(None));
        let mark = Arc::clone(&accepted);
        let (outcome, stopped) = send_timed(&input, limits, cancel, &mut |_| {}, move |conn| {
            accept_ask(conn);
            *mark.lock().unwrap() = Some(Instant::now());
            during();
            thread::sleep(WRITE_LIMIT * 4);
        });
        let accepted = accepted.lock().unwrap().expect("accepted");
        (outcome, stopped.duration_since(accepted))
    }

    const WRITE_LIMIT: Duration = Duration::from_millis(500);

    #[test]
    fn a_cancel_while_a_write_is_blocked_ends_cancelled_at_the_write_limit() {
        let cancel = Cancel::new();
        let shared = cancel.clone();
        let (outcome, took) = stall_after_accept("cancel-blocked-write", &cancel, move || {
            thread::sleep(Duration::from_millis(150));
            shared.request();
        });
        assert_user_cancel(&outcome);
        assert!(took < WRITE_LIMIT * 17 / 10, "one write limit took {took:?}");
    }

    #[test]
    fn a_stalled_peer_fails_the_sender_after_one_write_limit() {
        let (outcome, took) = stall_after_accept("stalled-write", &Cancel::new(), || {});
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(took >= WRITE_LIMIT * 9 / 10, "failed early, after {took:?}");
        assert!(took < WRITE_LIMIT * 17 / 10, "one write limit took {took:?}");
    }

    fn broken_item(conn: &mut Connection) {
        write(conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        wire::write_frame(conn, b"he").unwrap();
        wire::write_data_break(conn).unwrap();
    }

    #[test]
    fn a_break_needs_a_cancel_after_it() {
        let rig = Rig::with_limits("break-no-cancel", short_drain());
        let mut conn = accepted(&rig, &small_ask());
        broken_item(&mut conn);
        write(&mut conn, &Message::Complete { transfer_id: TRANSFER_ID.to_owned() });
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        let told = Instant::now();
        let report = failed_and_clean(&rig);
        assert!(matches!(report.outcome, Outcome::Failed(Failure::Protocol(_))), "{:?}", report.outcome);
        // A `Cancel` for an error needs the same care as one a person asked for.
        let closed = closed_after(&mut conn, told);
        assert!(closed >= Duration::from_millis(100), "no drain: {closed:?}");
    }

    #[test]
    fn garbage_after_a_break_is_a_protocol_error() {
        let rig = Rig::with_limits("break-garbage", short_drain());
        let mut conn = accepted(&rig, &small_ask());
        broken_item(&mut conn);
        wire::write_frame(&mut conn, b"not json").unwrap();
        conn.flush().unwrap();
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        let report = failed_and_clean(&rig);
        assert!(matches!(report.outcome, Outcome::Failed(Failure::Protocol(_))), "{:?}", report.outcome);
    }

    #[test]
    fn a_break_then_silence_fails_at_the_data_limit() {
        let limits = Limits { data: Duration::from_millis(200), ..Limits::DEFAULT };
        let rig = Rig::with_limits("break-silent", limits);
        let mut conn = accepted(&rig, &small_ask());
        broken_item(&mut conn);
        conn.flush().unwrap();
        let report = failed_and_clean(&rig);
        assert!(matches!(report.outcome, Outcome::Failed(Failure::Connection(_))), "{:?}", report.outcome);
    }

    #[test]
    fn a_break_outside_an_item_stays_a_protocol_error() {
        let rig = Rig::with_limits("break-outside", short_drain());
        let mut conn = accepted(&rig, &small_ask());
        wire::write_data_break(&mut conn).unwrap();
        conn.flush().unwrap();
        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        let report = failed_and_clean(&rig);
        assert!(matches!(report.outcome, Outcome::Failed(Failure::Protocol(_))), "{:?}", report.outcome);
    }

    /// The receiver's report, once a sender of two 5-byte items is cut off by `cut`, with a
    /// destination that already holds one of the incoming names.
    fn lose_connection(test: &str, cut: impl FnOnce(&mut Connection)) {
        let rig = Rig::new(test);
        fs::write(rig.scratch.destination.join("a.txt"), b"mine").unwrap();
        fs::create_dir(rig.scratch.destination.join("folder")).unwrap();
        fs::write(rig.scratch.destination.join("folder/keep.txt"), b"kept").unwrap();
        let before = (rig.scratch.received(), tree(&rig.scratch.destination));

        let items = vec![file_item("1", "a.txt", 5), file_item("2", "b.txt", 5)];
        let mut conn = accepted(&rig, &ask(items, 10));
        cut(&mut conn);
        conn.flush().unwrap();
        drop(conn);

        let report = rig.report();
        assert_eq!(report.outcome.state(), State::Failed, "{:?}", report.outcome);
        assert!(matches!(report.outcome, Outcome::Failed(Failure::Connection(_))), "{:?}", report.outcome);
        assert_eq!((rig.scratch.settled(), tree(&rig.scratch.destination)), before);
    }

    fn first_item(conn: &mut Connection) {
        write(conn, &Message::FileStart { item_id: "1".into(), size: 5 });
        wire::write_frame(conn, b"hello").unwrap();
    }

    #[test]
    fn a_connection_lost_inside_a_frame_header_leaves_the_destination_alone() {
        lose_connection("lost-header", |conn| {
            write(conn, &Message::FileStart { item_id: "1".into(), size: 5 });
            conn.write_all(&[0, 0]).unwrap();
        });
    }

    #[test]
    fn a_connection_lost_inside_a_frame_body_leaves_the_destination_alone() {
        lose_connection("lost-body", |conn| {
            write(conn, &Message::FileStart { item_id: "1".into(), size: 5 });
            conn.write_all(&[0, 0, 0, 5, b'h', b'e']).unwrap();
        });
    }

    #[test]
    fn a_connection_lost_after_a_whole_item_leaves_the_destination_alone() {
        lose_connection("lost-between", first_item);
    }

    #[test]
    fn a_connection_lost_just_before_complete_leaves_the_destination_alone() {
        lose_connection("lost-at-end", |conn| {
            first_item(conn);
            write(conn, &Message::FileStart { item_id: "2".into(), size: 5 });
            wire::write_frame(conn, b"world").unwrap();
        });
    }

    #[test]
    fn a_receiver_that_vanishes_during_data_fails_the_sender_at_once() {
        let scratch = Scratch::new("receiver-vanishes");
        let input = scratch.write("big.bin", &vec![7; 64 * MIB]);
        let started = Instant::now();
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            accept_ask(conn);
            assert!(matches!(read(conn), Message::FileStart { .. }));
            wire::read_frame(conn).expect("first frame");
        });
        // A lost connection, not a file this side could not read: the apps word them apart.
        assert!(matches!(outcome, Outcome::Failed(Failure::Connection(_))), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }

    /// Forwards a connection to `target`, and cuts both directions at once when `limit` bytes
    /// have gone from the client to `target`. To both ends, the network went away.
    fn cutting_relay(target: SocketAddr, limit: usize) -> (SocketAddr, JoinHandle<()>) {
        let listener = std::net::TcpListener::bind(loopback()).expect("bind");
        let addr = listener.local_addr().expect("address");
        let relay = thread::spawn(move || {
            let (mut client, _) = listener.accept().expect("accept");
            let mut server = TcpStream::connect(target).expect("connect");
            let (mut from_server, mut to_client) =
                (server.try_clone().expect("clone"), client.try_clone().expect("clone"));
            thread::spawn(move || {
                let _ = io::copy(&mut from_server, &mut to_client);
            });
            let mut buffer = vec![0; 64 * 1024];
            let mut moved = 0;
            while moved < limit {
                match client.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if server.write_all(&buffer[..count]).is_err() {
                            break;
                        }
                        moved += count;
                    }
                }
            }
            let _ = client.shutdown(std::net::Shutdown::Both);
            let _ = server.shutdown(std::net::Shutdown::Both);
        });
        (addr, relay)
    }

    #[test]
    fn a_network_cut_during_data_fails_both_real_ends_and_changes_nothing() {
        let rig = Rig::new("network-cut");
        fs::write(rig.scratch.destination.join("big.bin"), b"mine").unwrap();
        let before = (rig.scratch.received(), tree(&rig.scratch.destination));
        let input = rig.scratch.write("big.bin", &vec![7; 32 * MIB]);

        let (addr, relay) = cutting_relay(rig.server.local_addr(), 8 * MIB);
        let mut conn = connect(addr, &rig.client, PeerPolicy::AnyValid).expect("connect");
        conn.set_io_timeout(Some(TEST_IO)).expect("timeout");
        let peer = discover(&mut conn).expect("discover");
        let manifest = expand(&[&input]).unwrap();
        let outcome = send(&mut conn, &peer, outgoing(manifest), &Cancel::new(), &mut |_| {});
        relay.join().expect("relay");

        assert_eq!(outcome.state(), State::Failed, "{outcome:?}");
        let report = rig.report();
        assert_eq!(report.outcome.state(), State::Failed, "{:?}", report.outcome);
        assert_eq!((rig.scratch.settled(), tree(&rig.scratch.destination)), before);
    }

    #[test]
    fn a_paired_peer_with_auto_accept_skips_the_prompt() {
        let rig = Rig::new("auto-accept").hidden().replying(Reply::Hold);
        rig.pair_client_with(true);
        let input = rig.scratch.write("note.txt", b"hello");
        let outcome = rig.send(&input);

        assert_eq!(outcome.state(), State::Done, "{outcome:?}");
        assert_eq!(rig.report().outcome.state(), State::Done);
        assert_eq!((rig.prompts(), rig.auto_accepts()), (0, 1));
        assert_eq!(fs::read(rig.scratch.destination.join("note.txt")).unwrap(), b"hello");
        let shown = rig.host.last_prompt.lock().unwrap();
        let shown = shown.as_ref().unwrap();
        assert_eq!(shown.trust, Trust::Paired);
        assert_eq!(shown.device_id, rig.client.device_id());
    }

    #[test]
    fn a_paired_peer_without_auto_accept_gets_the_prompt() {
        let rig = Rig::new("no-auto-accept").replying(Reply::Decline);
        rig.pair_client();
        let input = rig.scratch.write("note.txt", b"hello");
        assert_eq!(rig.send(&input).state(), State::Declined);
        assert_eq!((rig.prompts(), rig.auto_accepts()), (1, 0));
    }

    #[test]
    fn an_unpaired_peer_never_skips_the_prompt() {
        let rig = Rig::new("unpaired-prompt").replying(Reply::Decline);
        // Another device's record, under this peer's name, must not lend it the setting.
        let record = Peer {
            device_id: rig.host.device.device_id.clone(),
            name: "Eldrova's Mac".to_owned(),
            os: Os::Macos,
            auto_accept: true,
            allow_control: false,
            custom_name: None,
        };
        rig.host.peers.lock().unwrap().put(record).unwrap();
        let input = rig.scratch.write("note.txt", b"hello");

        assert_eq!(rig.send(&input).state(), State::Declined);
        assert_eq!((rig.prompts(), rig.auto_accepts()), (1, 0));
    }

    #[test]
    fn auto_accept_is_read_at_the_ask() {
        let rig = Rig::new("auto-accept-off").replying(Reply::Decline);
        rig.pair_client_with(true);
        let (mut conn, _) = rig.discovered();
        rig.pair_client();
        write(&mut conn, &small_ask());
        let declined = Some(RejectReason::Declined);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: declined });
        assert_eq!((rig.prompts(), rig.auto_accepts()), (1, 0));
    }

    #[test]
    fn a_peer_removed_after_discover_loses_auto_accept() {
        let rig = Rig::new("auto-accept-removed").hidden();
        rig.pair_client_with(true);
        let (mut conn, _) = rig.discovered();
        rig.host.peers.lock().unwrap().remove(rig.client.device_id()).unwrap();
        write(&mut conn, &small_ask());
        let refused = Some(RejectReason::NotAllowed);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: refused });
        assert_eq!((rig.prompts(), rig.auto_accepts()), (0, 0));
    }

    #[test]
    fn auto_accept_does_not_skip_the_checks() {
        let rig = Rig::new("auto-accept-checks");
        rig.pair_client_with(true);
        let too_long = crate::paths::path_of_bytes("a", crate::paths::MAX_PATH_BYTES + 1);
        for (message, reason) in [
            (ask(vec![file_item("1", "a", u64::MAX / 2)], u64::MAX / 2), RejectReason::InsufficientStorage),
            (ask(vec![file_item("1", "../a", 5)], 5), RejectReason::InvalidAsk),
            (ask(vec![file_item("1", &too_long, 5)], 5), RejectReason::InvalidAsk),
            (ask(vec![file_item("1", "a", 5)], 6), RejectReason::InvalidAsk),
        ] {
            let (mut conn, _) = rig.discovered();
            write(&mut conn, &message);
            assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason: Some(reason) });
            failed_and_clean(&rig);
        }
        assert_eq!((rig.prompts(), rig.auto_accepts()), (0, 0));
    }

    #[test]
    fn an_auto_accepted_transfer_can_be_cancelled() {
        let rig = Rig::new("auto-accept-cancel");
        rig.pair_client_with(true);
        let input = rig.scratch.write("big.bin", &vec![7; 64 * MIB]);
        let (outcome, asked) = send_and_act(&rig, &input, &Cancel::new(), || rig.cancel().request());
        assert!(asked.elapsed() < CANCEL_LIMIT, "{:?}", asked.elapsed());
        assert_user_cancel(&outcome);
        assert_user_cancel(&rig.report().outcome);
        assert_eq!((rig.prompts(), rig.auto_accepts()), (0, 1));
    }

    #[test]
    fn a_frame_before_the_answer_ends_the_prompt_as_a_violation() {
        let rig = Rig::new("early-data").replying(Reply::Hold);
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &small_ask());
        rig.wait_for_prompts(1);
        write(&mut conn, &Message::FileStart { item_id: "1".into(), size: 5 });

        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        failed_and_clean(&rig);
    }

    #[test]
    fn a_cancel_during_the_prompt_closes_it() {
        let rig = Rig::new("cancel-prompt").replying(Reply::Hold);
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &small_ask());
        rig.wait_for_prompts(1);
        let started = Instant::now();
        write(&mut conn, &Message::Cancel { reason: CancelReason::User });

        let report = rig.report();
        assert!(matches!(report.outcome, Outcome::Cancelled(CancelReason::User)), "{:?}", report.outcome);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_peer_that_leaves_during_the_prompt_closes_it() {
        let rig = Rig::new("leaves-prompt").replying(Reply::Hold);
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &small_ask());
        rig.wait_for_prompts(1);
        drop(conn);
        failed_and_clean(&rig);
    }

    #[test]
    fn insufficient_storage_is_refused_without_a_prompt() {
        let rig = Rig::new("no-space");
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &ask(vec![file_item("1", "a", u64::MAX / 2)], u64::MAX / 2));

        let reason = Some(RejectReason::InsufficientStorage);
        assert_eq!(read(&mut conn), Message::AskResponse { accepted: false, reason });
        assert_eq!(rig.prompts(), 0);
        failed_and_clean(&rig);
    }

    #[test]
    fn a_failed_space_check_sends_cancel_and_no_answer() {
        let rig = Rig::new("no-volume");
        fs::remove_dir_all(&rig.scratch.destination).unwrap();
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &small_ask());

        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        let report = rig.report();
        assert!(matches!(report.outcome, Outcome::Failed(Failure::Refusal(_))), "{:?}", report.outcome);
        assert_eq!(rig.prompts(), 0);
    }

    #[test]
    fn a_failed_begin_sends_cancel_instead_of_an_accept() {
        let rig = Rig::new("failed-begin").replying(Reply::Hold);
        let (mut conn, _) = rig.discovered();
        write(&mut conn, &small_ask());
        rig.wait_for_prompts(1);

        fs::remove_dir_all(&rig.scratch.destination).unwrap();
        rig.host.held.lock().unwrap().pop().expect("the answer").accept();

        assert_eq!(read(&mut conn), Message::Cancel { reason: CancelReason::Error });
        let report = rig.report();
        assert!(matches!(report.outcome, Outcome::Failed(Failure::Receive(_))), "{:?}", report.outcome);
    }

    #[test]
    fn the_sender_stops_when_a_cancel_arrives_during_data() {
        let scratch = Scratch::new("cancel-data");
        let input = scratch.write("big.bin", &vec![7; 64 * MIB]);
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            accept_ask(conn);
            assert!(matches!(read(conn), Message::FileStart { .. }));
            wire::read_frame(conn).expect("first frame");
            write(conn, &Message::Cancel { reason: CancelReason::User });
            let mut frames = 1;
            while wire::read_frame(conn).is_ok() {
                frames += 1;
            }
            assert!(frames < 40, "{frames} of 64 frames went out after the Cancel");
        });
        assert!(matches!(outcome, Outcome::Cancelled(CancelReason::User)), "{outcome:?}");
    }

    #[test]
    fn the_sender_stops_on_any_other_control_frame_during_data() {
        let scratch = Scratch::new("frame-during-data");
        let input = scratch.write("big.bin", &vec![7; 64 * MIB]);
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            accept_ask(conn);
            assert!(matches!(read(conn), Message::FileStart { .. }));
            wire::read_frame(conn).expect("first frame");
            write(conn, &Message::AskResponse { accepted: true, reason: None });
            expect_break_and_error(conn);
        });
        assert!(matches!(outcome, Outcome::Failed(Failure::Protocol(_))), "{outcome:?}");
    }

    /// Reads data frames up to a break, which a `Cancel` with reason `error` must follow.
    fn expect_break_and_error(conn: &mut Connection) {
        let err = loop {
            if let Err(err) = wire::read_frame(conn) {
                break err;
            }
        };
        assert!(matches!(err, WireError::EmptyFrame), "{err:?}");
        assert_eq!(read(conn), Message::Cancel { reason: CancelReason::Error });
    }

    #[test]
    fn a_sender_inside_an_item_answers_garbage_with_a_break_and_a_cancel() {
        let scratch = Scratch::new("garbage-during-data");
        let input = scratch.write("big.bin", &vec![7; 64 * MIB]);
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            accept_ask(conn);
            assert!(matches!(read(conn), Message::FileStart { .. }));
            wire::read_frame(conn).expect("first frame");
            wire::write_frame(conn, b"not json").unwrap();
            conn.flush().unwrap();
            expect_break_and_error(conn);
        });
        assert!(matches!(outcome, Outcome::Failed(Failure::Protocol(_))), "{outcome:?}");
    }

    #[test]
    fn a_cancel_on_a_full_socket_does_not_wait_for_the_full_write_limit() {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        // This peer reads nothing, so the writes below fill both socket buffers.
        let (addr, script) = fake_receiver(move |conn| {
            answer_discover(conn, true);
            let _ = done_rx.recv_timeout(TEST_IO);
        });
        let mut conn = connect(addr, &identity(), PeerPolicy::AnyValid).expect("connect");
        discover_within(Limits::DEFAULT, &mut conn).expect("discover");
        conn.set_io_timeout(Some(Duration::from_millis(50))).unwrap();
        let block = vec![0; MIB];
        let limit = Instant::now() + TEST_IO;
        while wire::write_frame(&mut conn, &block).and_then(|()| Ok(conn.flush()?)).is_ok() {
            assert!(Instant::now() < limit, "the socket never filled");
        }

        conn.set_io_timeout(Some(TEST_IO)).unwrap();
        let started = Instant::now();
        assert_user_cancel(&cancel_by_user(&mut conn, false));
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        done_tx.send(()).unwrap();
        script.join().expect("script");
    }

    #[test]
    fn a_file_that_changed_before_the_accept_fails_and_says_so() {
        let scratch = Scratch::new("changed");
        let input = scratch.write("note.txt", b"hello");
        let changing = input.clone();
        let outcome = send_to(&input, Limits::DEFAULT, move |conn| {
            answer_discover(conn, true);
            assert!(matches!(read(conn), Message::Ask { .. }));
            fs::write(&changing, b"hello, longer").unwrap();
            write(conn, &Message::AskResponse { accepted: true, reason: None });
            assert_eq!(read(conn), Message::Cancel { reason: CancelReason::Error });
        });
        assert!(
            matches!(outcome, Outcome::Failed(Failure::Send(SendError::SizeChanged { .. }))),
            "{outcome:?}"
        );
    }

    #[test]
    fn the_sender_needs_an_ack_for_its_own_transfer() {
        let scratch = Scratch::new("acks");
        let input = scratch.write("note.txt", b"hello");

        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            let transfer_id = accept_ask(conn);
            read_item(conn, 5);
            write(conn, &Message::Ack { transfer_id, status: AckStatus::Failed });
        });
        assert!(matches!(outcome, Outcome::Failed(Failure::AckFailed)), "{outcome:?}");

        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            let transfer_id = accept_ask(conn);
            read_item(conn, 5);
            let other = "00000000-0000-4000-8000-000000000000".to_owned();
            assert_ne!(other, transfer_id);
            write(conn, &Message::Ack { transfer_id: other, status: AckStatus::Ok });
        });
        assert!(matches!(outcome, Outcome::Failed(Failure::Protocol(_))), "{outcome:?}");

        let limits = Limits { ack: Duration::from_millis(200), ..Limits::DEFAULT };
        let started = Instant::now();
        let outcome = send_to(&input, limits, |conn| {
            accept_ask(conn);
            read_item(conn, 5);
            assert!(wire::read_frame(conn).is_err(), "the sender gives up on the Ack");
        });
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert!(matches!(outcome, Outcome::Failed(Failure::Connection(_))), "{outcome:?}");
    }

    #[test]
    fn a_refusal_ends_the_sender_failed_with_its_reason() {
        let scratch = Scratch::new("refused");
        let input = scratch.write("note.txt", b"hello");
        let outcome = send_to(&input, Limits::DEFAULT, |conn| {
            answer_discover(conn, true);
            assert!(matches!(read(conn), Message::Ask { .. }));
            let reason = Some(RejectReason::InsufficientStorage);
            write(conn, &Message::AskResponse { accepted: false, reason });
        });
        assert!(
            matches!(outcome, Outcome::Failed(Failure::Refused(RejectReason::InsufficientStorage))),
            "{outcome:?}"
        );
    }

    #[test]
    fn an_ask_over_one_frame_is_refused_before_anything_is_sent() {
        let scratch = Scratch::new("ask-too-large");
        let long = "n".repeat(200);
        for index in 0..6000 {
            fs::write(scratch.source.join(format!("{long}{index}")), b"").unwrap();
        }
        let manifest = expand(&[&scratch.source]).unwrap();

        let (addr, script) = fake_receiver(|conn| {
            answer_discover(conn, true);
            assert!(wire::read_frame(conn).is_err(), "no Ask may leave");
        });
        let mut conn = connect(addr, &identity(), PeerPolicy::AnyValid).unwrap();
        let peer = discover(&mut conn).unwrap();
        let outcome = send(&mut conn, &peer, outgoing(manifest), &Cancel::new(), &mut |_| {});
        drop(conn);
        script.join().unwrap();

        let Outcome::Failed(failure @ Failure::AskTooLarge(_)) = outcome else {
            panic!("expected AskTooLarge, got {outcome:?}");
        };
        assert!(failure.to_string().contains("too many items"), "{failure}");
    }

    #[test]
    fn a_sender_refuses_its_own_bad_ask() {
        let scratch = Scratch::new("own-bad-ask");
        let input = scratch.write("note.txt", b"hello");
        let manifest = expand(&[&input]).unwrap();
        let (addr, script) = fake_receiver(|conn| {
            answer_discover(conn, true);
            assert!(wire::read_frame(conn).is_err(), "no Ask may leave");
        });
        let mut conn = connect(addr, &identity(), PeerPolicy::AnyValid).unwrap();
        let peer = discover(&mut conn).unwrap();
        let bad = Outgoing { sender_name: String::new(), manifest, preview_jpeg: None };
        let outcome = send(&mut conn, &peer, bad, &Cancel::new(), &mut |_| {});
        drop(conn);
        script.join().unwrap();
        assert!(matches!(outcome, Outcome::Failed(Failure::InvalidAsk(_))), "{outcome:?}");
    }

    #[test]
    fn transfer_ids_are_random_version_4_uuids() {
        let first = new_transfer_id().unwrap();
        assert_ne!(first, new_transfer_id().unwrap());
        // Enough rounds that the random bits under the fixed ones cannot pass by luck.
        for _ in 0..64 {
            let id = new_transfer_id().unwrap();
            assert!(is_uuid(&id), "{id}");
            assert_eq!(&id[14..15], "4");
            assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
        }
    }

    #[test]
    fn states_are_spelled_as_the_protocol_spells_them() {
        let spelled = [
            (State::Done, "done"),
            (State::Declined, "declined"),
            (State::TimedOut, "timed_out"),
            (State::Cancelled, "cancelled"),
            (State::Failed, "failed"),
        ];
        for (state, text) in spelled {
            assert_eq!(state.as_str(), text);
        }
    }

    #[test]
    fn a_failure_never_quotes_the_peer() {
        let err = wire::decode_message(br#"{"type":"secret-from-peer"}"#).expect_err("unknown type");
        let failure = Failure::from(err);
        assert!(!failure.to_string().contains("secret-from-peer"), "{failure}");
    }

    mod control {
        use super::*;
        use crate::input::{Button, usage};

        const FAST: Limits = Limits { heartbeat: Duration::from_millis(50), ..Limits::DEFAULT };

        fn key(usage: u16, down: bool) -> InputEvent {
            InputEvent::Key { usage, down }
        }

        impl Rig {
            /// A controlling side that has been through `discover`.
            fn control_peer(&self) -> (Connection, PeerInfo) {
                let mut conn = self.dial();
                let peer = discover(&mut conn).expect("discover");
                (conn, peer)
            }

            fn control_ended(&self) -> (State, Option<CancelReason>) {
                self.host.controls.lock().unwrap().recv_timeout(TEST_IO).expect("control ended")
            }

            fn inputs(&self) -> Vec<InputEvent> {
                self.host.inputs.lock().unwrap().clone()
            }

            /// Hand-driven: `ControlStart` and the answer.
            fn ask_control(&self) -> (Connection, Message) {
                let (mut conn, _) = self.discovered();
                send_message(&mut conn, &Message::ControlStart {}).unwrap();
                let answer = wire::read_message(&mut conn).unwrap();
                (conn, answer)
            }
        }

        #[test]
        fn events_reach_the_host_in_order_and_what_is_held_comes_up_at_the_end() {
            let rig = Rig::new("control-events");
            rig.pair_client_as(false, true);
            let (mut conn, peer) = rig.control_peer();
            assert!(peer.control);
            let (tx, rx) = mpsc::channel();
            let sending = thread::spawn(move || control_within(FAST, &mut conn, &peer, &rx, &Cancel::new(), &mut || {}));
            for event in [
                key(usage::LEFT_GUI, true),
                key(0x06, true),
                key(0x06, true), // a key repeat
                key(0x06, false),
                key(0x07, false), // up while up
                InputEvent::Move { dx: 3, dy: -4 },
                InputEvent::Button { button: Button::Left, down: true },
                InputEvent::Wheel { dx: 0, dy: 120 },
            ] {
                tx.send(event).unwrap();
            }
            // Heartbeats while nothing happens never reach the host.
            thread::sleep(Duration::from_millis(200));
            drop(tx);
            let outcome = sending.join().unwrap();
            assert!(matches!(outcome, Outcome::Cancelled(CancelReason::User)), "{outcome:?}");
            assert_eq!(rig.control_ended(), (State::Cancelled, Some(CancelReason::User)));
            assert_eq!(
                rig.inputs(),
                vec![
                    key(usage::LEFT_GUI, true),
                    key(0x06, true),
                    key(0x06, true),
                    key(0x06, false),
                    InputEvent::Move { dx: 3, dy: -4 },
                    InputEvent::Button { button: Button::Left, down: true },
                    InputEvent::Wheel { dx: 0, dy: 120 },
                    key(usage::LEFT_GUI, false),
                    InputEvent::Button { button: Button::Left, down: false },
                ]
            );
            rig.assert_no_report();
        }

        #[test]
        fn a_peer_without_allow_control_hears_control_false_and_is_refused() {
            let rig = Rig::new("control-not-allowed");
            rig.pair_client();
            let (mut conn, peer) = rig.control_peer();
            assert!(!peer.control);
            let (_tx, rx) = mpsc::channel();
            let outcome = control_within(FAST, &mut conn, &peer, &rx, &Cancel::new(), &mut || {});
            assert!(matches!(outcome, Outcome::Failed(Failure::Refused(RejectReason::NotAllowed))), "{outcome:?}");

            let (_conn, answer) = rig.ask_control();
            assert_eq!(answer, Message::ControlResponse { accepted: false, reason: Some(RejectReason::NotAllowed) });
            assert!(rig.inputs().is_empty());
        }

        #[test]
        fn an_unpaired_peer_is_refused_even_in_visible_mode() {
            let rig = Rig::new("control-unpaired");
            let (_conn, answer) = rig.ask_control();
            assert_eq!(answer, Message::ControlResponse { accepted: false, reason: Some(RejectReason::NotAllowed) });
        }

        #[test]
        fn a_host_that_cannot_be_controlled_refuses() {
            let rig = Rig::new("control-host-off");
            rig.pair_client_as(false, true);
            rig.host.controllable.store(false, Ordering::SeqCst);
            let (_conn, peer) = rig.control_peer();
            assert!(!peer.control);
            let (_conn, answer) = rig.ask_control();
            assert_eq!(answer, Message::ControlResponse { accepted: false, reason: Some(RejectReason::NotAllowed) });
        }

        #[test]
        fn allow_control_is_read_again_at_control_start() {
            let rig = Rig::new("control-revoked");
            rig.pair_client_as(false, true);
            let (mut conn, accepting) = rig.discovered();
            assert!(accepting);
            rig.pair_client_as(false, false);
            send_message(&mut conn, &Message::ControlStart {}).unwrap();
            let answer = wire::read_message(&mut conn).unwrap();
            assert_eq!(answer, Message::ControlResponse { accepted: false, reason: Some(RejectReason::NotAllowed) });
        }

        #[test]
        fn a_silent_link_times_out_and_lets_go_of_what_is_held() {
            let limits = Limits { control_idle: Duration::from_millis(300), ..Limits::DEFAULT };
            let rig = Rig::with_limits("control-silent", limits);
            rig.pair_client_as(false, true);
            let (mut conn, answer) = rig.ask_control();
            assert_eq!(answer, Message::ControlResponse { accepted: true, reason: None });
            wire::write_frame(&mut conn, &input::encode_frame(&[key(0x04, true)])).unwrap();
            conn.flush().unwrap();
            assert_eq!(rig.control_ended(), (State::TimedOut, None));
            assert_eq!(rig.inputs(), vec![key(0x04, true), key(0x04, false)]);
            assert_eq!(wire::read_message(&mut conn).unwrap(), Message::Cancel { reason: CancelReason::Timeout });
        }

        #[test]
        fn a_malformed_frame_ends_the_session_and_lets_go() {
            let rig = Rig::new("control-malformed");
            rig.pair_client_as(false, true);
            let (mut conn, _) = rig.ask_control();
            wire::write_frame(&mut conn, &input::encode_frame(&[key(0x04, true)])).unwrap();
            wire::write_frame(&mut conn, &[1, 2, 3]).unwrap();
            conn.flush().unwrap();
            assert_eq!(rig.control_ended(), (State::Failed, None));
            assert_eq!(rig.inputs(), vec![key(0x04, true), key(0x04, false)]);
            assert_eq!(wire::read_message(&mut conn).unwrap(), Message::Cancel { reason: CancelReason::Error });
        }

        #[test]
        fn the_controlled_side_can_end_it_and_the_controlling_side_hears_why() {
            let rig = Rig::new("control-ended-here");
            rig.pair_client_as(false, true);
            let (mut conn, peer) = rig.control_peer();
            let (tx, rx) = mpsc::channel();
            let sending = thread::spawn(move || control_within(FAST, &mut conn, &peer, &rx, &Cancel::new(), &mut || {}));
            tx.send(key(0x04, true)).unwrap();
            let limit = Instant::now() + TEST_IO;
            while rig.inputs().is_empty() && Instant::now() < limit {
                thread::sleep(Duration::from_millis(5));
            }
            rig.host.control_cancel.lock().unwrap().as_ref().expect("started").request();
            assert_eq!(rig.control_ended(), (State::Cancelled, Some(CancelReason::User)));
            assert_eq!(rig.inputs(), vec![key(0x04, true), key(0x04, false)]);
            let outcome = sending.join().unwrap();
            assert!(matches!(outcome, Outcome::Cancelled(CancelReason::User)), "{outcome:?}");
            drop(tx);
        }

        #[test]
        fn the_controlling_side_ends_on_its_own_cancel() {
            let rig = Rig::new("control-cancel");
            rig.pair_client_as(false, true);
            let (mut conn, peer) = rig.control_peer();
            let (_tx, rx) = mpsc::channel::<InputEvent>();
            let cancel = Cancel::new();
            let stop = cancel.clone();
            let sending = thread::spawn(move || control_within(FAST, &mut conn, &peer, &rx, &cancel, &mut || {}));
            thread::sleep(Duration::from_millis(100));
            stop.request();
            let outcome = sending.join().unwrap();
            assert!(matches!(outcome, Outcome::Cancelled(CancelReason::User)), "{outcome:?}");
            assert_eq!(rig.control_ended(), (State::Cancelled, Some(CancelReason::User)));
        }
    }
}
