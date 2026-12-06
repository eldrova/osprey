//! Pairing with a 6-digit code: SPAKE2 inside TLS, bound to a TLS exporter value.
//!
//! docs/protocol.md section 5.10 is the normative description. One device shows a code
//! (the responder, which holds a `PendingCode`). The user types it on the other device
//! (the initiator). Each side then proves it holds the same code on the same TLS session
//! and pins the certificate the session verified.
//!
//! The code state lives outside the connection, because attempts span connections. An
//! attempt is counted when `PairStart` arrives, so a peer that hangs up before it sends
//! a MAC still spends one.

use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};
use ring::{hkdf, hmac};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Password, Spake2};

use crate::base64;
use crate::store::{Peer, PeerStore, StoreError};
use crate::transport::{Connection, TransportError};
use crate::wire::{self, CancelReason, Message, Os, WireError};

/// How long a code stays valid (FR-5).
pub const CODE_LIFETIME: Duration = Duration::from_secs(120);
/// How many attempts one code allows (FR-5).
pub const MAX_ATTEMPTS: u32 = 3;
/// Limit for each read and write of the exchange (docs/protocol.md section 8).
pub const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Digits in a code.
pub const CODE_LEN: usize = 6;

const CODE_SPACE: u32 = 1_000_000;
/// The largest multiple of `CODE_SPACE` that fits in a `u32`. Values at or above it are redrawn.
const SAMPLE_LIMIT: u32 = u32::MAX / CODE_SPACE * CODE_SPACE;

const EXPORTER_LABEL: &[u8] = b"EXPERIMENTAL-mac2windows-pairing-v1";
const TRANSCRIPT_DOMAIN: &[u8] = b"mac2windows-pairing-v1";
const INITIATOR_KEY_INFO: &[u8] = b"mac2windows pairing initiator confirm";
const RESPONDER_KEY_INFO: &[u8] = b"mac2windows pairing responder confirm";

/// Longest device name in bytes (docs/protocol.md section 5.3).
const MAX_NAME_LEN: usize = 255;

/// Errors from a pairing exchange. Every one of them leaves the peer store unchanged.
#[derive(Debug)]
pub enum PairingError {
    /// The typed code is not six ASCII digits. Nothing was sent.
    InvalidCode,
    /// The system random source failed.
    Random,
    /// The code is older than `CODE_LIFETIME`.
    CodeExpired,
    /// The code was used, or its attempts ran out.
    CodeInvalidated,
    /// The peer refused the attempt before any key exchange, for example a dead code.
    Refused,
    /// Key confirmation failed: a wrong code, or the two sides are on different TLS sessions.
    ConfirmationFailed,
    /// The peer cancelled the exchange.
    Cancelled(CancelReason),
    /// The peer broke section 5.10.
    Protocol(&'static str),
    /// A frame could not be read or written.
    Wire(WireError),
    /// The TLS exporter failed.
    Transport(TransportError),
    /// The peer could not be pinned.
    Store(StoreError),
}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PairingError::InvalidCode => write!(f, "the code is not six digits"),
            PairingError::Random => write!(f, "the system random source failed"),
            PairingError::CodeExpired => write!(f, "the code has expired"),
            PairingError::CodeInvalidated => write!(f, "the code is no longer valid"),
            PairingError::Refused => write!(f, "the peer refused the pairing attempt"),
            PairingError::ConfirmationFailed => write!(f, "key confirmation failed"),
            PairingError::Cancelled(reason) => write!(f, "the peer cancelled pairing: {reason:?}"),
            PairingError::Protocol(msg) => write!(f, "pairing protocol error: {msg}"),
            PairingError::Wire(err) => write!(f, "{err}"),
            PairingError::Transport(err) => write!(f, "{err}"),
            PairingError::Store(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for PairingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PairingError::Wire(err) => Some(err),
            PairingError::Transport(err) => Some(err),
            PairingError::Store(err) => Some(err),
            _ => None,
        }
    }
}

impl From<WireError> for PairingError {
    fn from(err: WireError) -> Self {
        PairingError::Wire(err)
    }
}

impl From<TransportError> for PairingError {
    fn from(err: TransportError) -> Self {
        PairingError::Transport(err)
    }
}

impl From<StoreError> for PairingError {
    fn from(err: StoreError) -> Self {
        PairingError::Store(err)
    }
}

/// Turns one 32-bit sample into a code, or `None` when the sample must be redrawn.
///
/// Dropping samples at or above `SAMPLE_LIMIT` leaves a whole number of copies of
/// each residue, so every code is equally likely.
fn code_from_sample(sample: u32) -> Option<String> {
    (sample < SAMPLE_LIMIT).then(|| format!("{:06}", sample % CODE_SPACE))
}

fn generate_code(mut next_sample: impl FnMut() -> Result<u32, PairingError>) -> Result<String, PairingError> {
    loop {
        if let Some(code) = code_from_sample(next_sample()?) {
            return Ok(code);
        }
    }
}

fn random_sample(random: &SystemRandom) -> Result<u32, PairingError> {
    let mut bytes = [0u8; 4];
    random.fill(&mut bytes).map_err(|_| PairingError::Random)?;
    Ok(u32::from_be_bytes(bytes))
}

#[derive(Debug, Default)]
struct Attempts {
    started: u32,
    spent: bool,
    /// Failures reported to the app, never more than `started`. See `report_failure`.
    reported: u32,
}

/// A code on show on the responder. It is shared between connection threads.
pub struct PendingCode {
    code: String,
    issued_at: Instant,
    attempts: Mutex<Attempts>,
}

impl fmt::Debug for PendingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingCode").field("issued_at", &self.issued_at).finish_non_exhaustive()
    }
}

impl PendingCode {
    /// Generates a uniformly random code, valid from now.
    pub fn issue() -> Result<Self, PairingError> {
        let random = SystemRandom::new();
        let code = generate_code(|| random_sample(&random))?;
        Ok(Self::new(code, Instant::now()))
    }

    fn new(code: String, issued_at: Instant) -> Self {
        Self { code, issued_at, attempts: Mutex::new(Attempts::default()) }
    }

    /// The digits to show the user.
    pub fn code(&self) -> &str {
        &self.code
    }

    fn check_live(&self, attempts: &Attempts, now: Instant) -> Result<(), PairingError> {
        if attempts.spent {
            return Err(PairingError::CodeInvalidated);
        }
        if now.saturating_duration_since(self.issued_at) >= CODE_LIFETIME {
            return Err(PairingError::CodeExpired);
        }
        Ok(())
    }

    /// Counts one attempt. It stays counted whatever happens next, so at most
    /// `MAX_ATTEMPTS` key exchanges ever run with this code.
    pub(crate) fn begin_attempt(&self, now: Instant) -> Result<(), PairingError> {
        let mut attempts = self.lock();
        self.check_live(&attempts, now)?;
        if attempts.started >= MAX_ATTEMPTS {
            return Err(PairingError::CodeInvalidated);
        }
        attempts.started += 1;
        Ok(())
    }

    /// Spends the code after a verified attempt. It is single-use (FR-5), and only one
    /// of several attempts in flight can get here first.
    fn spend(&self, now: Instant) -> Result<(), PairingError> {
        let mut attempts = self.lock();
        self.check_live(&attempts, now)?;
        attempts.spent = true;
        Ok(())
    }

    /// True if a failure may still be reported for an attempt this code counted. The app counts
    /// failures to know when the code is used up, and any peer can cause failures that spend no
    /// attempt, so an engine that must drop events keeps one per counted attempt, at most
    /// `MAX_ATTEMPTS` in all.
    pub(crate) fn report_failure(&self) -> bool {
        let mut attempts = self.lock();
        let left = attempts.reported < attempts.started;
        attempts.reported += u32::from(left);
        left
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Attempts> {
        // The counters stay consistent even if another thread panicked while holding them.
        self.attempts.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// This device, as it appears in the exchange.
#[derive(Debug, Clone, Copy)]
pub struct LocalDevice<'a> {
    pub device_id: &'a str,
    pub name: &'a str,
    pub os: Os,
}

/// The name and OS a peer claims. On the initiator they come from `DiscoverResponse`.
#[derive(Debug, Clone, Copy)]
pub struct PeerClaim<'a> {
    pub name: &'a str,
    pub os: Os,
}

/// The fields of a received `PairStart`.
#[derive(Debug, Clone, Copy)]
pub struct PairStart<'a> {
    pub pake_msg: &'a str,
    pub name: &'a str,
    pub os: Os,
}

fn os_label(os: Os) -> &'static [u8] {
    match os {
        Os::Macos => b"macos",
        Os::Windows => b"windows",
    }
}

fn check_name(name: &str) -> Result<(), PairingError> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(PairingError::Protocol("device name length"));
    }
    Ok(())
}

fn password(code: &str) -> Password {
    Password::new(code.as_bytes())
}

/// Everything both sides must agree on, apart from the keys.
struct Transcript<'a> {
    pake_a: &'a [u8],
    pake_b: &'a [u8],
    initiator: PeerClaim<'a>,
    responder: PeerClaim<'a>,
}

impl Transcript<'_> {
    fn hash(&self) -> [u8; 32] {
        let fields: [&[u8]; 7] = [
            TRANSCRIPT_DOMAIN,
            self.pake_a,
            self.pake_b,
            self.initiator.name.as_bytes(),
            os_label(self.initiator.os),
            self.responder.name.as_bytes(),
            os_label(self.responder.os),
        ];
        let mut hasher = Sha256::new();
        for field in fields {
            // Length prefixes keep adjacent fields from running into each other.
            hasher.update((field.len() as u32).to_be_bytes());
            hasher.update(field);
        }
        hasher.finalize().into()
    }
}

/// One MAC key per direction, so a reflected MAC fails.
struct ConfirmKeys {
    initiator: hmac::Key,
    responder: hmac::Key,
}

impl ConfirmKeys {
    /// The exporter value salts the key schedule. A relay between two TLS sessions can
    /// pass SPAKE2 messages along, but the two ends then derive different keys here.
    fn derive(spake_key: &[u8], exporter: &[u8; 32]) -> Self {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, exporter).extract(spake_key);
        Self {
            initiator: expand(&prk, INITIATOR_KEY_INFO),
            responder: expand(&prk, RESPONDER_KEY_INFO),
        }
    }
}

fn expand(prk: &hkdf::Prk, info: &'static [u8]) -> hmac::Key {
    let info = [info];
    // 32 bytes is far below the HKDF output limit, so this cannot fail.
    let okm = prk.expand(&info, hmac::HMAC_SHA256).expect("HKDF output length");
    hmac::Key::from(okm)
}

/// Sends a best-effort `Cancel` and returns `err`, so the peer fails without waiting.
fn abort<T>(conn: &mut Connection, err: PairingError) -> Result<T, PairingError> {
    let _ = wire::write_message(conn, &Message::Cancel { reason: CancelReason::Error });
    Err(err)
}

fn decode_pake(text: &str) -> Result<Vec<u8>, PairingError> {
    base64::decode(text).ok_or(PairingError::Protocol("pake_msg is not base64"))
}

/// Sends `PairStart`, then proves the code first, as section 5.10 orders it.
fn initiator_exchange(
    conn: &mut Connection,
    local: LocalDevice<'_>,
    peer: PeerClaim<'_>,
    code: &str,
    io_timeout: Duration,
) -> Result<(), PairingError> {
    let exporter = conn.export_keying_material(EXPORTER_LABEL)?;
    let id_a = spake2::Identity::new(local.device_id.as_bytes());
    let id_b = spake2::Identity::new(conn.peer_fingerprint().as_bytes());
    let (spake, pake_a) = Spake2::<Ed25519Group>::start_a(&password(code), &id_a, &id_b);

    let start = Message::PairStart {
        pake_msg: base64::encode(&pake_a),
        name: local.name.to_owned(),
        os: local.os,
    };
    wire::write_message(conn, &start)?;

    let pake_msg = match read_within(io_timeout, conn)? {
        Message::PairMessage { pake_msg } => pake_msg,
        Message::Cancel { .. } => return Err(PairingError::Refused),
        _ => return abort(conn, PairingError::Protocol("expected PairMessage")),
    };
    let pake_b = match decode_pake(&pake_msg) {
        Ok(pake_b) => pake_b,
        Err(err) => return abort(conn, err),
    };
    let Ok(spake_key) = spake.finish(&pake_b) else {
        return abort(conn, PairingError::Protocol("invalid SPAKE2 message"));
    };

    let keys = ConfirmKeys::derive(&spake_key, &exporter);
    let transcript = Transcript {
        pake_a: &pake_a,
        pake_b: &pake_b,
        initiator: PeerClaim { name: local.name, os: local.os },
        responder: peer,
    }
    .hash();

    let mac = hmac::sign(&keys.initiator, &transcript);
    wire::write_message(conn, &Message::PairConfirm { mac: base64::encode(mac.as_ref()) })?;

    let mac = match read_within(io_timeout, conn)? {
        Message::PairConfirm { mac } => mac,
        // The responder refuses here when our MAC does not verify.
        Message::Cancel { .. } => return Err(PairingError::ConfirmationFailed),
        _ => return abort(conn, PairingError::Protocol("expected PairConfirm")),
    };
    let verified = base64::decode(&mac)
        .is_some_and(|mac| hmac::verify(&keys.responder, &transcript, &mac).is_ok());
    if !verified {
        return abort(conn, PairingError::ConfirmationFailed);
    }
    Ok(())
}

/// Reads one frame under a total limit, so a peer sending single bytes cannot outlast it.
fn read_within(limit: Duration, conn: &mut Connection) -> Result<Message, WireError> {
    conn.set_read_deadline(Some(Instant::now() + limit));
    wire::read_control(conn)
}

/// Hands the connection back without the last frame's deadline.
fn end_read_limit(conn: &mut Connection, limit: Duration) -> Result<(), PairingError> {
    conn.set_read_deadline(None);
    conn.set_io_timeout(Some(limit)).map_err(WireError::Io)?;
    Ok(())
}

/// Runs pairing on the device where the code was typed, then pins the peer.
///
/// Call it after `Discover` and `DiscoverResponse`, on a connection made with
/// `PeerPolicy::AnyValid`. `peer` is what `DiscoverResponse` said. The device id that
/// gets pinned comes from the verified TLS certificate.
pub fn initiate(
    conn: &mut Connection,
    local: LocalDevice<'_>,
    peer: PeerClaim<'_>,
    code: &str,
    peers: &mut dyn PeerStore,
) -> Result<Peer, PairingError> {
    initiate_within(IO_TIMEOUT, conn, local, peer, code, peers)
}

fn initiate_within(
    io_timeout: Duration,
    conn: &mut Connection,
    local: LocalDevice<'_>,
    peer: PeerClaim<'_>,
    code: &str,
    peers: &mut dyn PeerStore,
) -> Result<Peer, PairingError> {
    if code.len() != CODE_LEN || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(PairingError::InvalidCode);
    }
    check_name(peer.name)?;
    conn.set_io_timeout(Some(io_timeout)).map_err(WireError::Io)?;
    initiator_exchange(conn, local, peer, code, io_timeout)?;
    end_read_limit(conn, io_timeout)?;

    let pinned = Peer {
        device_id: conn.peer_fingerprint().to_owned(),
        name: peer.name.to_owned(),
        os: peer.os,
        auto_accept: false,
        allow_control: false,
        custom_name: None,
    };
    peers.put(pinned.clone())?;
    Ok(pinned)
}

/// Checks the initiator's proof, spends the code and pins the peer.
fn responder_exchange(
    conn: &mut Connection,
    local: LocalDevice<'_>,
    start: PairStart<'_>,
    code: &PendingCode,
    peers: &mut dyn PeerStore,
    io_timeout: Duration,
) -> Result<Peer, PairingError> {
    let exporter = conn.export_keying_material(EXPORTER_LABEL)?;
    check_name(start.name)?;
    let pake_a = decode_pake(start.pake_msg)?;

    let id_a = spake2::Identity::new(conn.peer_fingerprint().as_bytes());
    let id_b = spake2::Identity::new(local.device_id.as_bytes());
    let (spake, pake_b) = Spake2::<Ed25519Group>::start_b(&password(code.code()), &id_a, &id_b);
    let spake_key = spake
        .finish(&pake_a)
        .map_err(|_| PairingError::Protocol("invalid SPAKE2 message"))?;

    wire::write_message(conn, &Message::PairMessage { pake_msg: base64::encode(&pake_b) })?;

    let mac = match read_within(io_timeout, conn)? {
        Message::PairConfirm { mac } => mac,
        Message::Cancel { reason } => return Err(PairingError::Cancelled(reason)),
        _ => return Err(PairingError::Protocol("expected PairConfirm")),
    };

    let keys = ConfirmKeys::derive(&spake_key, &exporter);
    let transcript = Transcript {
        pake_a: &pake_a,
        pake_b: &pake_b,
        initiator: PeerClaim { name: start.name, os: start.os },
        responder: PeerClaim { name: local.name, os: local.os },
    }
    .hash();
    let verified = base64::decode(&mac)
        .is_some_and(|mac| hmac::verify(&keys.initiator, &transcript, &mac).is_ok());
    if !verified {
        return Err(PairingError::ConfirmationFailed);
    }

    code.spend(Instant::now())?;

    // Pin before the last message, so a store failure leaves neither side paired.
    let pinned = Peer {
        device_id: conn.peer_fingerprint().to_owned(),
        name: start.name.to_owned(),
        os: start.os,
        auto_accept: false,
        allow_control: false,
        custom_name: None,
    };
    peers.put(pinned.clone())?;

    let mac = hmac::sign(&keys.responder, &transcript);
    wire::write_message(conn, &Message::PairConfirm { mac: base64::encode(mac.as_ref()) })?;
    Ok(pinned)
}

/// Runs pairing on the device that shows the code, then pins the peer.
///
/// Call it when `PairStart` arrives on a connection that has been through `Discover`
/// and `DiscoverResponse`. Any failure counts against the code and tells the peer with
/// `Cancel`, unless the connection itself failed.
///
/// A lost final `PairConfirm` leaves only this side pinned, for a peer that proved the
/// code. The initiator reports failure and the user pairs again.
pub fn respond(
    conn: &mut Connection,
    local: LocalDevice<'_>,
    start: PairStart<'_>,
    code: &PendingCode,
    peers: &mut dyn PeerStore,
) -> Result<Peer, PairingError> {
    respond_within(IO_TIMEOUT, conn, local, start, code, peers)
}

fn respond_within(
    io_timeout: Duration,
    conn: &mut Connection,
    local: LocalDevice<'_>,
    start: PairStart<'_>,
    code: &PendingCode,
    peers: &mut dyn PeerStore,
) -> Result<Peer, PairingError> {
    if let Err(err) = code.begin_attempt(Instant::now()) {
        return abort(conn, err);
    }
    conn.set_io_timeout(Some(io_timeout)).map_err(WireError::Io)?;
    match responder_exchange(conn, local, start, code, peers, io_timeout) {
        Err(err @ PairingError::Wire(WireError::Io(_))) => Err(err),
        Err(err @ PairingError::Cancelled(_)) => Err(err),
        Err(err) => abort(conn, err),
        Ok(pinned) => {
            end_read_limit(conn, io_timeout)?;
            Ok(pinned)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;
    use crate::store::MemorySecretStore;
    use crate::transport::{Listener, PeerPolicy, connect};
    use crate::wire::{Media, Trust, read_frame, read_message, write_frame, write_message};
    use std::collections::BTreeMap;
    use std::net::SocketAddr;
    use std::thread;

    /// Keeps a broken test from blocking the suite.
    const TEST_TIMEOUT: Duration = Duration::from_secs(10);
    const CODE: &str = "042917";
    const WRONG: &str = "042918";

    #[derive(Default)]
    struct MemoryPeers(BTreeMap<String, Peer>);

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

    struct Device {
        secrets: MemorySecretStore,
        identity: Identity,
        name: &'static str,
        os: Os,
        /// A device id that differs from the certificate this device presents.
        claimed_id: Option<String>,
    }

    impl Device {
        fn new(name: &'static str, os: Os) -> Self {
            let mut secrets = MemorySecretStore::default();
            let identity = Identity::load_or_create(&mut secrets).expect("identity");
            Self { secrets, identity, name, os, claimed_id: None }
        }

        fn mac() -> Self {
            Self::new("Eldrova's Mac", Os::Macos)
        }

        fn pc() -> Self {
            Self::new("Eldrova's PC", Os::Windows)
        }

        fn local(&self) -> LocalDevice<'_> {
            let device_id = self.claimed_id.as_deref().unwrap_or(self.identity.device_id());
            LocalDevice { device_id, name: self.name, os: self.os }
        }

        /// A second copy of this identity, as an attacker who stole the key would hold it.
        fn stolen_identity(&self) -> Identity {
            Identity::load_or_create(&mut self.secrets.clone()).expect("copy of identity")
        }
    }

    fn loopback(identity: &Identity) -> (Listener, SocketAddr) {
        let listener = Listener::bind("127.0.0.1:0".parse().expect("address"), identity).expect("bind");
        let addr = listener.local_addr().expect("local address");
        (listener, addr)
    }

    fn accept(listener: &Listener) -> Connection {
        let mut conn = listener.accept().expect("accept").handshake().expect("handshake");
        conn.set_io_timeout(Some(TEST_TIMEOUT)).expect("timeout");
        conn
    }

    fn dial(addr: SocketAddr, identity: &Identity) -> Connection {
        let mut conn = connect(addr, identity, PeerPolicy::AnyValid).expect("connect");
        conn.set_io_timeout(Some(TEST_TIMEOUT)).expect("timeout");
        conn
    }

    /// The sender half of `Discover` and `DiscoverResponse`. Returns the claimed name and OS.
    fn discover(conn: &mut Connection) -> (String, Os) {
        write_message(conn, &Message::Discover { version: 1 }).expect("write Discover");
        match read_message(conn).expect("read DiscoverResponse") {
            Message::DiscoverResponse { name, os, .. } => (name, os),
            other => panic!("expected DiscoverResponse, got {other:?}"),
        }
    }

    fn answer_discover(conn: &mut Connection, device: &Device) -> Result<(), PairingError> {
        read_message(conn)?;
        let response = Message::DiscoverResponse {
            version: 1,
            name: device.name.to_owned(),
            model: "test".to_owned(),
            os: device.os,
            trust: Trust::Unpaired,
            media: Media { heif: false, image: false },
            accepting: false,
            control: false,
        };
        write_message(conn, &response)?;
        Ok(())
    }

    fn respond_on(
        conn: &mut Connection,
        device: &Device,
        code: &PendingCode,
        peers: &mut MemoryPeers,
        io_timeout: Duration,
    ) -> Result<Peer, PairingError> {
        answer_discover(conn, device)?;
        match read_message(conn)? {
            Message::PairStart { pake_msg, name, os } => {
                let start = PairStart { pake_msg: &pake_msg, name: &name, os };
                respond_within(io_timeout, conn, device.local(), start, code, peers)
            }
            other => panic!("expected PairStart, got {other:?}"),
        }
    }

    fn initiate_on(
        conn: &mut Connection,
        device: &Device,
        typed: &str,
        peers: &mut MemoryPeers,
    ) -> Result<Peer, PairingError> {
        let (name, os) = discover(conn);
        initiate(conn, device.local(), PeerClaim { name: &name, os }, typed, peers)
    }

    struct Outcome {
        initiator: Result<Peer, PairingError>,
        responder: Result<Peer, PairingError>,
        initiator_peers: MemoryPeers,
        responder_peers: MemoryPeers,
    }

    impl Outcome {
        fn assert_nothing_pinned(&self) {
            assert!(self.initiator_peers.0.is_empty(), "the initiator pinned a peer");
            assert!(self.responder_peers.0.is_empty(), "the responder pinned a peer");
        }
    }

    /// One full exchange over a real TLS connection on loopback.
    fn pair(initiator: &Device, responder: &Device, typed: &str, code: &PendingCode) -> Outcome {
        let (listener, addr) = loopback(&responder.identity);
        let mut initiator_peers = MemoryPeers::default();
        let mut responder_peers = MemoryPeers::default();
        let (initiator_result, responder_result) = thread::scope(|scope| {
            let responder_peers = &mut responder_peers;
            let server = scope.spawn(move || {
                let mut conn = accept(&listener);
                respond_on(&mut conn, responder, code, responder_peers, IO_TIMEOUT)
            });
            let mut conn = dial(addr, &initiator.identity);
            let result = initiate_on(&mut conn, initiator, typed, &mut initiator_peers);
            drop(conn);
            (result, server.join().expect("responder thread"))
        });
        Outcome { initiator: initiator_result, responder: responder_result, initiator_peers, responder_peers }
    }

    fn code(digits: &str) -> PendingCode {
        PendingCode::new(digits.to_owned(), Instant::now())
    }

    fn attempts_started(code: &PendingCode) -> u32 {
        code.lock().started
    }

    /// Runs a real responder against `script`, which plays the peer that dialled in.
    fn against_responder(
        code: &PendingCode,
        io_timeout: Duration,
        script: impl FnOnce(&mut Connection, &Device) + Send,
    ) -> (Result<Peer, PairingError>, MemoryPeers) {
        let responder = Device::pc();
        let attacker = Device::mac();
        let (listener, addr) = loopback(&responder.identity);
        let mut peers = MemoryPeers::default();
        let result = thread::scope(|scope| {
            let peers = &mut peers;
            let responder = &responder;
            let server = scope.spawn(move || {
                let mut conn = accept(&listener);
                respond_on(&mut conn, responder, code, peers, io_timeout)
            });
            let mut conn = dial(addr, &attacker.identity);
            discover(&mut conn);
            script(&mut conn, &attacker);
            drop(conn);
            server.join().expect("responder thread")
        });
        (result, peers)
    }

    /// Runs a real initiator against `script`, which plays the peer that was dialled.
    fn against_initiator(
        typed: &str,
        io_timeout: Duration,
        script: impl FnOnce(&mut Connection, &Device) + Send,
    ) -> (Result<Peer, PairingError>, MemoryPeers) {
        let initiator = Device::mac();
        let attacker = Device::pc();
        let (listener, addr) = loopback(&attacker.identity);
        let mut peers = MemoryPeers::default();
        let result = thread::scope(|scope| {
            let attacker = &attacker;
            let server = scope.spawn(move || {
                let mut conn = accept(&listener);
                answer_discover(&mut conn, attacker).expect("answer Discover");
                script(&mut conn, attacker);
            });
            let mut conn = dial(addr, &initiator.identity);
            let (name, os) = discover(&mut conn);
            let peer = PeerClaim { name: &name, os };
            let result = initiate_within(io_timeout, &mut conn, initiator.local(), peer, typed, &mut peers);
            drop(conn);
            server.join().expect("script thread");
            result
        });
        (result, peers)
    }

    fn start_message(device: &Device, responder_id: &str, digits: &str) -> (Message, Spake2<Ed25519Group>) {
        let (spake, pake_a) = Spake2::<Ed25519Group>::start_a(
            &password(digits),
            &spake2::Identity::new(device.local().device_id.as_bytes()),
            &spake2::Identity::new(responder_id.as_bytes()),
        );
        let message = Message::PairStart {
            pake_msg: base64::encode(&pake_a),
            name: device.name.to_owned(),
            os: device.os,
        };
        (message, spake)
    }

    fn expect_cancel(conn: &mut Connection) {
        match read_message(conn).expect("read the refusal") {
            Message::Cancel { reason } => assert_eq!(reason, CancelReason::Error),
            other => panic!("expected Cancel, got {other:?}"),
        }
    }

    #[test]
    fn samples_map_to_codes_without_bias() {
        assert_eq!(SAMPLE_LIMIT, 4_294_000_000);
        assert_eq!(SAMPLE_LIMIT % CODE_SPACE, 0);
        assert!(u64::from(SAMPLE_LIMIT) + u64::from(CODE_SPACE) > u64::from(u32::MAX) + 1);

        assert_eq!(code_from_sample(0).as_deref(), Some("000000"));
        assert_eq!(code_from_sample(42).as_deref(), Some("000042"));
        assert_eq!(code_from_sample(999_999).as_deref(), Some("999999"));
        assert_eq!(code_from_sample(1_000_000).as_deref(), Some("000000"));
        assert_eq!(code_from_sample(SAMPLE_LIMIT - 1).as_deref(), Some("999999"));
        assert_eq!(code_from_sample(SAMPLE_LIMIT), None);
        assert_eq!(code_from_sample(u32::MAX), None);
    }

    #[test]
    fn generation_redraws_rejected_samples_and_reports_a_broken_source() {
        let mut samples = [u32::MAX, SAMPLE_LIMIT, 123_456].into_iter();
        let code = generate_code(|| Ok(samples.next().expect("a sample"))).expect("code");
        assert_eq!(code, "123456");
        assert_eq!(samples.next(), None, "exactly the two rejected samples were redrawn");

        assert!(matches!(generate_code(|| Err(PairingError::Random)), Err(PairingError::Random)));
    }

    #[test]
    fn issued_codes_are_six_digits_and_evenly_spread() {
        // 6 standard deviations per cell, so a correct source does not fail this in practice.
        const DRAWS: usize = 20_000;
        let mut counts = [[0usize; 10]; CODE_LEN];
        for _ in 0..DRAWS {
            let pending = PendingCode::issue().expect("issue");
            let code = pending.code();
            assert_eq!(code.len(), CODE_LEN);
            for (position, byte) in code.bytes().enumerate() {
                assert!(byte.is_ascii_digit(), "{code}");
                counts[position][usize::from(byte - b'0')] += 1;
            }
        }
        for digits in counts {
            for count in digits {
                assert!((1745..=2255).contains(&count), "digit count {count} of {DRAWS}");
            }
        }
    }

    #[test]
    fn debug_output_omits_the_code() {
        let pending = code(CODE);
        assert!(!format!("{pending:?}").contains(CODE));
    }

    #[test]
    fn code_expires_at_120_seconds() {
        assert_eq!(CODE_LIFETIME, Duration::from_secs(120));
        let issued = Instant::now();
        let just_before = issued + CODE_LIFETIME - Duration::from_millis(1);

        let pending = PendingCode::new(CODE.to_owned(), issued);
        assert!(pending.begin_attempt(just_before).is_ok());
        assert!(matches!(pending.begin_attempt(issued + CODE_LIFETIME), Err(PairingError::CodeExpired)));

        // The code can run out during an exchange, so spending checks the clock again.
        assert!(matches!(pending.spend(issued + CODE_LIFETIME), Err(PairingError::CodeExpired)));
        assert!(pending.spend(just_before).is_ok());
    }

    #[test]
    fn at_most_three_attempts_start_even_when_they_race() {
        assert_eq!(MAX_ATTEMPTS, 3);
        let pending = code(CODE);
        let now = Instant::now();
        let started: usize = thread::scope(|scope| {
            let threads: Vec<_> = (0..16)
                .map(|_| scope.spawn(|| usize::from(pending.begin_attempt(now).is_ok())))
                .collect();
            threads.into_iter().map(|thread| thread.join().expect("attempt thread")).sum()
        });
        assert_eq!(started, 3);
        assert!(matches!(pending.begin_attempt(now), Err(PairingError::CodeInvalidated)));
    }

    #[test]
    fn a_code_can_be_spent_once() {
        let pending = code(CODE);
        let now = Instant::now();
        pending.begin_attempt(now).expect("first attempt");
        pending.begin_attempt(now).expect("second attempt");
        pending.spend(now).expect("spend");
        assert!(matches!(pending.spend(now), Err(PairingError::CodeInvalidated)));
        assert!(matches!(pending.begin_attempt(now), Err(PairingError::CodeInvalidated)));
    }

    #[test]
    fn matching_codes_pin_each_peer_on_both_sides() {
        let mac = Device::mac();
        let pc = Device::pc();
        let pending = PendingCode::issue().expect("issue");

        let outcome = pair(&mac, &pc, pending.code(), &pending);

        let mac_saw = Peer {
            device_id: pc.identity.device_id().to_owned(),
            name: pc.name.to_owned(),
            os: Os::Windows,
            auto_accept: false,
            allow_control: false,
            custom_name: None,
        };
        let pc_saw = Peer {
            device_id: mac.identity.device_id().to_owned(),
            name: mac.name.to_owned(),
            os: Os::Macos,
            auto_accept: false,
            allow_control: false,
            custom_name: None,
        };
        assert_eq!(outcome.initiator.expect("initiator"), mac_saw);
        assert_eq!(outcome.responder.expect("responder"), pc_saw);
        assert_eq!(outcome.initiator_peers.list().expect("list"), vec![mac_saw]);
        assert_eq!(outcome.responder_peers.list().expect("list"), vec![pc_saw]);
    }

    #[test]
    fn wrong_code_fails_on_both_sides_and_pins_nothing() {
        let pending = code(CODE);
        let outcome = pair(&Device::mac(), &Device::pc(), WRONG, &pending);

        assert!(matches!(outcome.initiator, Err(PairingError::ConfirmationFailed)));
        assert!(matches!(outcome.responder, Err(PairingError::ConfirmationFailed)));
        outcome.assert_nothing_pinned();
    }

    #[test]
    fn malformed_typed_codes_send_nothing() {
        let pending = code(CODE);
        for typed in ["", "04291", "0429177", "04291a", "04 917", "٠٤٢٩١٧"] {
            let outcome = pair(&Device::mac(), &Device::pc(), typed, &pending);
            assert!(matches!(outcome.initiator, Err(PairingError::InvalidCode)), "{typed:?}");
            assert!(outcome.responder.is_err());
            outcome.assert_nothing_pinned();
        }
        assert_eq!(attempts_started(&pending), 0);
    }

    #[test]
    fn third_attempt_still_works_after_two_wrong_ones() {
        let pending = code(CODE);
        for _ in 0..2 {
            let outcome = pair(&Device::mac(), &Device::pc(), WRONG, &pending);
            outcome.assert_nothing_pinned();
        }
        let outcome = pair(&Device::mac(), &Device::pc(), CODE, &pending);
        assert!(outcome.initiator.is_ok());
        assert!(outcome.responder.is_ok());
    }

    #[test]
    fn three_failed_attempts_invalidate_the_code() {
        let pending = code(CODE);
        for _ in 0..3 {
            let outcome = pair(&Device::mac(), &Device::pc(), WRONG, &pending);
            assert!(matches!(outcome.responder, Err(PairingError::ConfirmationFailed)));
        }

        let outcome = pair(&Device::mac(), &Device::pc(), CODE, &pending);

        assert!(matches!(outcome.initiator, Err(PairingError::Refused)));
        assert!(matches!(outcome.responder, Err(PairingError::CodeInvalidated)));
        outcome.assert_nothing_pinned();
    }

    #[test]
    fn attempts_abandoned_before_the_mac_still_count() {
        let pending = code(CODE);
        for _ in 0..3 {
            let (result, peers) = against_responder(&pending, TEST_TIMEOUT, |conn, attacker| {
                let (start, _) = start_message(attacker, "unknown", WRONG);
                write_message(conn, &start).expect("write PairStart");
                // The attacker hangs up here, before it risks a MAC.
                read_message(conn).expect("read PairMessage");
            });
            assert!(result.is_err());
            assert!(peers.0.is_empty());
        }
        assert_eq!(attempts_started(&pending), 3);

        let outcome = pair(&Device::mac(), &Device::pc(), CODE, &pending);
        assert!(matches!(outcome.responder, Err(PairingError::CodeInvalidated)));
        outcome.assert_nothing_pinned();
    }

    #[test]
    fn expired_code_is_refused_on_both_sides() {
        let issued = Instant::now().checked_sub(CODE_LIFETIME).expect("clock has run for 120 s");
        let pending = PendingCode::new(CODE.to_owned(), issued);

        let outcome = pair(&Device::mac(), &Device::pc(), CODE, &pending);

        assert!(matches!(outcome.initiator, Err(PairingError::Refused)));
        assert!(matches!(outcome.responder, Err(PairingError::CodeExpired)));
        outcome.assert_nothing_pinned();
    }

    #[test]
    fn a_used_code_cannot_pair_again() {
        let pending = code(CODE);
        assert!(pair(&Device::mac(), &Device::pc(), CODE, &pending).responder.is_ok());

        let outcome = pair(&Device::mac(), &Device::pc(), CODE, &pending);

        assert!(matches!(outcome.initiator, Err(PairingError::Refused)));
        assert!(matches!(outcome.responder, Err(PairingError::CodeInvalidated)));
        outcome.assert_nothing_pinned();
    }

    /// Passes frames between the two legs unchanged until one leg ends.
    fn relay(mut from: Connection, mut to: Connection) {
        while let Ok(frame) = read_frame(&mut from) {
            if write_frame(&mut to, &frame).is_err() {
                break;
            }
            std::mem::swap(&mut from, &mut to);
        }
    }

    /// Runs the exchange through a relay on two TLS sessions. The relay never learns the code.
    fn pair_through_relay(
        initiator: &Device,
        responder: &Device,
        front: Identity,
        back: Identity,
        pending: &PendingCode,
    ) -> Outcome {
        let (real_listener, real_addr) = loopback(&responder.identity);
        let (relay_listener, relay_addr) = loopback(&front);
        let mut initiator_peers = MemoryPeers::default();
        let mut responder_peers = MemoryPeers::default();
        let (initiator_result, responder_result) = thread::scope(|scope| {
            let responder_peers = &mut responder_peers;
            let server = scope.spawn(move || {
                let mut conn = accept(&real_listener);
                respond_on(&mut conn, responder, pending, responder_peers, IO_TIMEOUT)
            });
            let relay_thread = scope.spawn(move || {
                let front_leg = accept(&relay_listener);
                let back_leg = dial(real_addr, &back);
                relay(front_leg, back_leg);
            });
            let mut conn = dial(relay_addr, &initiator.identity);
            let result = initiate_on(&mut conn, initiator, CODE, &mut initiator_peers);
            drop(conn);
            relay_thread.join().expect("relay thread");
            (result, server.join().expect("responder thread"))
        });
        Outcome { initiator: initiator_result, responder: responder_result, initiator_peers, responder_peers }
    }

    #[test]
    fn relay_with_its_own_certificate_fails_key_confirmation() {
        let mac = Device::mac();
        let pc = Device::pc();
        let mitm = Device::new("Relay", Os::Windows);
        let pending = code(CODE);
        let started = Instant::now();

        let outcome = pair_through_relay(&mac, &pc, mitm.stolen_identity(), mitm.stolen_identity(), &pending);

        assert!(matches!(outcome.initiator, Err(PairingError::ConfirmationFailed)));
        assert!(matches!(outcome.responder, Err(PairingError::ConfirmationFailed)));
        outcome.assert_nothing_pinned();
        assert!(started.elapsed() < Duration::from_secs(5), "a side waited for a timeout");
    }

    #[test]
    fn exporter_alone_stops_a_relay_that_presents_both_real_certificates() {
        // The relay holds both private keys here, so each side sees the certificate it
        // expects and SPAKE2 gets the same identities on both legs. The code is right and
        // the frames are unchanged. Only the two TLS sessions differ.
        let mac = Device::mac();
        let pc = Device::pc();
        let front = pc.stolen_identity();
        let back = mac.stolen_identity();
        assert_eq!(front.device_id(), pc.identity.device_id());
        assert_eq!(back.device_id(), mac.identity.device_id());
        let pending = code(CODE);

        let outcome = pair_through_relay(&mac, &pc, front, back, &pending);

        assert!(matches!(outcome.initiator, Err(PairingError::ConfirmationFailed)));
        assert!(matches!(outcome.responder, Err(PairingError::ConfirmationFailed)));
        outcome.assert_nothing_pinned();
    }

    #[test]
    fn spake2_identities_are_the_certificate_fingerprints() {
        // The TLS exporter does not cover the client certificate, so the device ids go
        // into SPAKE2. Here one side's id disagrees with the certificate the other side saw.
        let mut pc = Device::pc();
        pc.claimed_id = Some("f".repeat(64));

        let outcome = pair(&Device::mac(), &pc, CODE, &code(CODE));

        assert!(matches!(outcome.initiator, Err(PairingError::ConfirmationFailed)));
        assert!(matches!(outcome.responder, Err(PairingError::ConfirmationFailed)));
        outcome.assert_nothing_pinned();
    }

    fn sample_transcript() -> Transcript<'static> {
        Transcript {
            pake_a: b"pake-a",
            pake_b: b"pake-b",
            initiator: PeerClaim { name: "Mac", os: Os::Macos },
            responder: PeerClaim { name: "PC", os: Os::Windows },
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn key_schedule_matches_an_independent_computation() {
        // Computed with Python's hashlib and hmac from the steps in docs/protocol.md section 5.10.
        let spake_key: Vec<u8> = (0..32).collect();
        let exporter: [u8; 32] = std::array::from_fn(|index| index as u8 + 32);
        let transcript = sample_transcript().hash();
        assert_eq!(hex(&transcript), "c2139c30d3c95ba04fac333b86a5eb69cc2a3c9b021422801d2eae9fbed14deb");

        let keys = ConfirmKeys::derive(&spake_key, &exporter);
        assert_eq!(
            hex(hmac::sign(&keys.initiator, &transcript).as_ref()),
            "70947d695cd215de9887d8644f29e66aba192733e5e08260f5522e32f166cbd6"
        );
        assert_eq!(
            hex(hmac::sign(&keys.responder, &transcript).as_ref()),
            "f4f93ca7dd6857d64ac1fe7fd36f70aa6be78b949f1f5a8ea6cce8a3e6c19f05"
        );
    }

    #[test]
    fn confirmation_depends_on_the_exporter_and_the_direction() {
        let spake_key = [7u8; 32];
        let transcript = [9u8; 32];
        let keys = ConfirmKeys::derive(&spake_key, &[1u8; 32]);
        let mac = hmac::sign(&keys.initiator, &transcript);

        let same = ConfirmKeys::derive(&spake_key, &[1u8; 32]);
        assert!(hmac::verify(&same.initiator, &transcript, mac.as_ref()).is_ok());

        let other_session = ConfirmKeys::derive(&spake_key, &[2u8; 32]);
        assert!(hmac::verify(&other_session.initiator, &transcript, mac.as_ref()).is_err());

        assert!(hmac::verify(&same.responder, &transcript, mac.as_ref()).is_err(), "a reflected MAC must fail");
    }

    #[test]
    fn transcript_covers_every_field_without_ambiguity() {
        let base = sample_transcript().hash();

        let mut changed = sample_transcript();
        changed.pake_a = b"pake-x";
        assert_ne!(changed.hash(), base);

        let mut changed = sample_transcript();
        changed.pake_b = b"pake-x";
        assert_ne!(changed.hash(), base);

        let mut changed = sample_transcript();
        changed.initiator.name = "Mallory";
        assert_ne!(changed.hash(), base);

        let mut changed = sample_transcript();
        changed.initiator.os = Os::Windows;
        assert_ne!(changed.hash(), base);

        let mut changed = sample_transcript();
        changed.responder.name = "Mallory";
        assert_ne!(changed.hash(), base);

        let mut changed = sample_transcript();
        changed.responder.os = Os::Macos;
        assert_ne!(changed.hash(), base);

        let mut left = sample_transcript();
        left.pake_a = b"ab";
        left.pake_b = b"c";
        let mut right = sample_transcript();
        right.pake_a = b"a";
        right.pake_b = b"bc";
        assert_ne!(left.hash(), right.hash());
    }

    /// Promises a frame, then sends single bytes for longer than the limit under test.
    fn drip(conn: &mut Connection) {
        use std::io::Write;
        conn.write_all(&1000u32.to_be_bytes()).expect("write header");
        conn.flush().expect("flush");
        for _ in 0..12 {
            thread::sleep(Duration::from_millis(50));
            if conn.write_all(b" ").and_then(|()| conn.flush()).is_err() {
                return;
            }
        }
    }

    fn assert_timed_out(result: &Result<Peer, PairingError>) {
        assert!(
            matches!(result, Err(PairingError::Wire(WireError::Io(err))) if err.kind() == std::io::ErrorKind::TimedOut),
            "{result:?}"
        );
    }

    #[test]
    fn a_finished_pairing_leaves_no_read_deadline() {
        let limit = Duration::from_millis(100);
        let (initiator, responder) = (Device::mac(), Device::pc());
        let (listener, addr) = loopback(&responder.identity);
        let code = code(CODE);
        thread::scope(|scope| {
            let (code, responder) = (&code, &responder);
            scope.spawn(move || {
                let mut conn = accept(&listener);
                let mut peers = MemoryPeers::default();
                respond_on(&mut conn, responder, code, &mut peers, limit).expect("respond");
                thread::sleep(limit * 2);
                write_message(&mut conn, &Message::Cancel { reason: CancelReason::User }).expect("write");
                conn.set_io_timeout(Some(TEST_TIMEOUT)).expect("timeout");
                assert!(read_message(&mut conn).is_err(), "the peer closes");
            });
            let mut conn = dial(addr, &initiator.identity);
            let (name, os) = discover(&mut conn);
            let peer = PeerClaim { name: &name, os };
            let mut peers = MemoryPeers::default();
            initiate_within(limit, &mut conn, initiator.local(), peer, CODE, &mut peers).expect("initiate");
            conn.set_io_timeout(Some(TEST_TIMEOUT)).expect("timeout");
            assert!(matches!(read_message(&mut conn), Ok(Message::Cancel { .. })));
        });
    }

    #[test]
    fn a_dripping_initiator_cannot_outlast_the_responder_limit() {
        let code = PendingCode::new(CODE.to_owned(), Instant::now());
        let (result, peers) = against_responder(&code, Duration::from_millis(200), |conn, attacker| {
            let (start, _) = start_message(attacker, conn.peer_fingerprint(), CODE);
            write_message(conn, &start).expect("write PairStart");
            read_message(conn).expect("read PairMessage");
            drip(conn);
        });
        assert_timed_out(&result);
        assert!(peers.0.is_empty());
    }

    #[test]
    fn a_dripping_responder_cannot_outlast_the_initiator_limit() {
        let (result, peers) = against_initiator(CODE, Duration::from_millis(200), |conn, _| {
            read_message(conn).expect("read PairStart");
            drip(conn);
        });
        assert_timed_out(&result);
        assert!(peers.0.is_empty());
    }

    #[test]
    fn bad_final_mac_fails_the_initiator() {
        for mac in [base64::encode(&[0u8; 32]), "not base64".to_owned()] {
            let (result, peers) = against_initiator(CODE, TEST_TIMEOUT, |conn, attacker| {
                let Message::PairStart { name: _, os: _, pake_msg } = read_message(conn).expect("read PairStart") else {
                    panic!("expected PairStart");
                };
                let initiator_id = conn.peer_fingerprint().to_owned();
                let (spake, pake_b) = Spake2::<Ed25519Group>::start_b(
                    &password(CODE),
                    &spake2::Identity::new(initiator_id.as_bytes()),
                    &spake2::Identity::new(attacker.local().device_id.as_bytes()),
                );
                spake.finish(&base64::decode(&pake_msg).expect("base64")).expect("finish");
                write_message(conn, &Message::PairMessage { pake_msg: base64::encode(&pake_b) }).expect("write PairMessage");
                read_message(conn).expect("read PairConfirm");
                write_message(conn, &Message::PairConfirm { mac: mac.clone() }).expect("write PairConfirm");
                expect_cancel(conn);
            });
            assert!(matches!(result, Err(PairingError::ConfirmationFailed)));
            assert!(peers.0.is_empty());
        }
    }

    #[test]
    fn initiator_refuses_bad_replies_to_pair_start() {
        let cases = [
            Message::PairMessage { pake_msg: "not base64".to_owned() },
            Message::PairMessage { pake_msg: base64::encode(&[0x42; 5]) },
            Message::Discover { version: 1 },
        ];
        for reply in cases {
            let (result, peers) = against_initiator(CODE, TEST_TIMEOUT, |conn, _| {
                read_message(conn).expect("read PairStart");
                write_message(conn, &reply).expect("write reply");
                expect_cancel(conn);
            });
            assert!(matches!(result, Err(PairingError::Protocol(_))), "{reply:?}");
            assert!(peers.0.is_empty());
        }
    }

    #[test]
    fn initiator_reports_a_refusal() {
        let (result, peers) = against_initiator(CODE, TEST_TIMEOUT, |conn, _| {
            read_message(conn).expect("read PairStart");
            write_message(conn, &Message::Cancel { reason: CancelReason::Error }).expect("write Cancel");
        });
        assert!(matches!(result, Err(PairingError::Refused)));
        assert!(peers.0.is_empty());
    }

    #[test]
    fn initiator_refuses_an_invalid_claimed_name() {
        let device = Device::mac();
        let long_name = "x".repeat(MAX_NAME_LEN + 1);
        let (listener, addr) = loopback(&Device::pc().identity);
        let server = thread::spawn(move || accept(&listener));
        let mut conn = dial(addr, &device.identity);
        for name in ["", long_name.as_str()] {
            let peer = PeerClaim { name, os: Os::Windows };
            let mut peers = MemoryPeers::default();
            let result = initiate(&mut conn, device.local(), peer, CODE, &mut peers);
            assert!(matches!(result, Err(PairingError::Protocol(_))));
            assert!(peers.0.is_empty());
        }
        drop(server.join().expect("server thread"));
    }

    #[test]
    fn responder_refuses_a_malformed_pair_start() {
        let long_name = "x".repeat(MAX_NAME_LEN + 1);
        let valid = base64::encode(&[0x41; 33]);
        let cases = [
            ("not base64".to_owned(), "Mac".to_owned()),
            (base64::encode(&[0x41; 5]), "Mac".to_owned()),
            (base64::encode(&[0x42; 33]), "Mac".to_owned()),
            (valid.clone(), String::new()),
            (valid, long_name),
        ];
        for (pake_msg, name) in cases {
            let pending = code(CODE);
            let (result, peers) = against_responder(&pending, TEST_TIMEOUT, |conn, _| {
                write_message(conn, &Message::PairStart { pake_msg, name, os: Os::Macos }).expect("write PairStart");
                expect_cancel(conn);
            });
            assert!(matches!(result, Err(PairingError::Protocol(_))));
            assert!(peers.0.is_empty());
            assert_eq!(attempts_started(&pending), 1, "a malformed PairStart spends an attempt");
        }
    }

    #[test]
    fn responder_refuses_bad_replies_to_pair_message() {
        let cases = [
            Message::Discover { version: 1 },
            Message::PairConfirm { mac: "not base64".to_owned() },
            Message::PairConfirm { mac: base64::encode(&[0u8; 32]) },
            Message::PairConfirm { mac: base64::encode(&[0u8; 5]) },
        ];
        for reply in cases {
            let pending = code(CODE);
            let (result, peers) = against_responder(&pending, TEST_TIMEOUT, |conn, attacker| {
                let responder_id = conn.peer_fingerprint().to_owned();
                let (start, _) = start_message(attacker, &responder_id, CODE);
                write_message(conn, &start).expect("write PairStart");
                read_message(conn).expect("read PairMessage");
                write_message(conn, &reply).expect("write reply");
                expect_cancel(conn);
            });
            assert!(
                matches!(result, Err(PairingError::Protocol(_) | PairingError::ConfirmationFailed)),
                "{reply:?}"
            );
            assert!(peers.0.is_empty());
        }
    }

    #[test]
    fn responder_reports_a_cancel_from_the_peer() {
        let pending = code(CODE);
        let (result, peers) = against_responder(&pending, TEST_TIMEOUT, |conn, attacker| {
            let (start, _) = start_message(attacker, "unknown", CODE);
            write_message(conn, &start).expect("write PairStart");
            read_message(conn).expect("read PairMessage");
            write_message(conn, &Message::Cancel { reason: CancelReason::User }).expect("write Cancel");
        });
        assert!(matches!(result, Err(PairingError::Cancelled(CancelReason::User))));
        assert!(peers.0.is_empty());
    }

    fn is_timeout(result: &Result<Peer, PairingError>) -> bool {
        matches!(
            result,
            Err(PairingError::Wire(WireError::Io(err)))
                if matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
        )
    }

    #[test]
    fn io_limit_is_30_seconds_and_a_silent_peer_fails_the_exchange() {
        assert_eq!(IO_TIMEOUT, Duration::from_secs(30));
        let limit = Duration::from_millis(200);

        let pending = code(CODE);
        let (result, peers) = against_responder(&pending, limit, |conn, attacker| {
            let (start, _) = start_message(attacker, "unknown", CODE);
            write_message(conn, &start).expect("write PairStart");
            read_message(conn).expect("read PairMessage");
            thread::sleep(limit * 2);
        });
        assert!(is_timeout(&result), "{result:?}");
        assert!(peers.0.is_empty());

        let (result, peers) = against_initiator(CODE, limit, |conn, _| {
            read_message(conn).expect("read PairStart");
            thread::sleep(limit * 2);
        });
        assert!(is_timeout(&result), "{result:?}");
        assert!(peers.0.is_empty());
    }

    /// A store that refuses every write.
    struct BrokenPeers;

    impl PeerStore for BrokenPeers {
        fn list(&self) -> Result<Vec<Peer>, StoreError> {
            Ok(Vec::new())
        }

        fn get(&self, _device_id: &str) -> Result<Option<Peer>, StoreError> {
            Ok(None)
        }

        fn put(&mut self, _peer: Peer) -> Result<(), StoreError> {
            Err(StoreError::Platform("disk full".to_owned()))
        }

        fn remove(&mut self, _device_id: &str) -> Result<(), StoreError> {
            Ok(())
        }
    }

    #[test]
    fn a_responder_store_failure_leaves_neither_side_paired() {
        let mac = Device::mac();
        let pc = Device::pc();
        let pending = code(CODE);
        let (listener, addr) = loopback(&pc.identity);
        let mut initiator_peers = MemoryPeers::default();
        let (initiator, responder) = thread::scope(|scope| {
            let pc = &pc;
            let pending = &pending;
            let server = scope.spawn(move || {
                let mut conn = accept(&listener);
                answer_discover(&mut conn, pc).expect("answer Discover");
                let Message::PairStart { pake_msg, name, os } = read_message(&mut conn).expect("read PairStart") else {
                    panic!("expected PairStart");
                };
                let start = PairStart { pake_msg: &pake_msg, name: &name, os };
                respond(&mut conn, pc.local(), start, pending, &mut BrokenPeers)
            });
            let mut conn = dial(addr, &mac.identity);
            let initiator = initiate_on(&mut conn, &mac, CODE, &mut initiator_peers);
            (initiator, server.join().expect("responder thread"))
        });
        assert!(matches!(responder, Err(PairingError::Store(_))));
        assert!(matches!(initiator, Err(PairingError::ConfirmationFailed)));
        assert!(initiator_peers.0.is_empty());
    }

    #[test]
    fn a_pairing_failure_never_quotes_the_peer() {
        let bodies: [&[u8]; 2] =
            [br#"{"type":"secret-from-peer"}"#, br#"{"type":"PairConfirm","mac":["secret-from-peer"]}"#];
        for body in bodies {
            let err = crate::wire::decode_message(body).expect_err("a broken frame");
            let failure = PairingError::from(err);
            assert!(!failure.to_string().contains("secret-from-peer"), "{failure}");
        }
    }
}
