//! Mutual TLS 1.3 transport over blocking std sockets (docs/protocol.md section 2).
//!
//! Both sides present their self-signed identity certificate. Peers are trusted by
//! fingerprint, never by a CA chain. A client that knows a peer pins its device id.
//! Any other peer is accepted once its handshake signature verifies, and the session
//! (US-011) decides what an unpaired peer may do.
//!
//! Session tickets and early data are off, so every connection runs a full handshake
//! and both verifiers see it. A resumed handshake would skip them.

use std::fmt;
use std::io::{self, IoSlice, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::ops::DerefMut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::NoServerSessionStorage;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, CommonState, ConnectionCommon,
    DigitallySignedStruct, DistinguishedName, Error as TlsError, IoState, ProtocolVersion, ServerConfig,
    ServerConnection, SideData, SignatureScheme, StreamOwned,
};

use crate::identity::{Identity, device_id_of_certificate};

/// Limit for the TCP connect and the TLS handshake (docs/protocol.md section 8).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Limit for a peer's whole ClientHello, from `Listener::accept`, inside `HANDSHAKE_TIMEOUT`.
/// A client sends it at once, so a silent or dripping socket gives its place back early.
pub const CLIENT_HELLO_TIMEOUT: Duration = Duration::from_secs(2);

/// The name sent in the ClientHello. Certificates are checked by fingerprint, so the name is never matched.
const SERVER_NAME: &str = "mac2win.local";

/// How long a read waits for the socket between looks at its `Cancel`.
const CANCEL_POLL: Duration = Duration::from_millis(100);

/// Most TLS data one write encrypts before it goes to the socket. A 64 KiB data frame and its
/// header fit in one write, so they leave in one socket call. Every write sends all of it before
/// it returns, so this is never held for long.
const TLS_BUFFER_LIMIT: usize = 128 * 1024;

/// A request to stop one transfer. Clones share the request, so a UI thread can hold one
/// while the session runs on another.
#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }

    /// Asks the transfer to stop. A transfer that is past `Complete` is not stopped.
    pub fn request(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_requested(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Which peer certificates a client accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerPolicy {
    /// Accept any peer whose handshake signature verifies. Used for unpaired peers.
    AnyValid,
    /// Accept only the peer whose device id, the SHA-256 of its certificate, equals this value.
    Pinned(String),
}

/// Errors from connecting, listening or the handshake.
#[derive(Debug)]
pub enum TransportError {
    /// A socket operation failed.
    Io(io::Error),
    /// TLS rejected the handshake, for example a pinned fingerprint did not match.
    Tls(TlsError),
    /// The handshake finished without a peer certificate.
    NoPeerCertificate,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Io(err) => write!(f, "socket error: {err}"),
            TransportError::Tls(err) => write!(f, "TLS error: {err}"),
            TransportError::NoPeerCertificate => write!(f, "peer presented no certificate"),
        }
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TransportError::Io(err) => Some(err),
            TransportError::Tls(err) => Some(err),
            TransportError::NoPeerCertificate => None,
        }
    }
}

impl From<io::Error> for TransportError {
    fn from(err: io::Error) -> Self {
        TransportError::Io(err)
    }
}

impl From<TlsError> for TransportError {
    fn from(err: TlsError) -> Self {
        TransportError::Tls(err)
    }
}

/// Checks peer certificates for both roles, and verifies handshake signatures with the provider.
#[derive(Debug)]
struct PeerVerifier {
    provider: Arc<CryptoProvider>,
    policy: PeerPolicy,
}

impl PeerVerifier {
    fn check_certificate(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
    ) -> Result<(), TlsError> {
        // Self-signed peers send no chain, so an intermediate is an unexpected trust path.
        if !intermediates.is_empty() {
            return Err(TlsError::InvalidCertificate(CertificateError::UnknownIssuer));
        }
        if let PeerPolicy::Pinned(expected) = &self.policy
            && device_id_of_certificate(end_entity.as_ref()) != *expected
        {
            return Err(TlsError::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(())
    }

    fn verify_tls13(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
}

impl ServerCertVerifier for PeerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        self.check_certificate(end_entity, intermediates)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        // TLS 1.2 is not enabled, so this is never reached. Refuse rather than accept.
        Err(TlsError::General("TLS 1.2 is disabled".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.verify_tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        // Every identity key is Ed25519 (see identity::Identity::from_parts).
        vec![SignatureScheme::ED25519]
    }
}

impl ClientCertVerifier for PeerVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        self.check_certificate(end_entity, intermediates)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::General("TLS 1.2 is disabled".to_owned()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.verify_tls13(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

fn provider() -> Arc<CryptoProvider> {
    // The ring provider is passed explicitly. The process-wide default is never installed.
    Arc::new(rustls::crypto::ring::default_provider())
}

fn certificate_chain(identity: &Identity) -> Vec<CertificateDer<'static>> {
    vec![CertificateDer::from(identity.cert_der().to_vec())]
}

fn private_key(identity: &Identity) -> PrivateKeyDer<'static> {
    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.private_key_der().to_vec()))
}

fn client_config(identity: &Identity, policy: PeerPolicy) -> Result<ClientConfig, TransportError> {
    let provider = provider();
    let verifier = Arc::new(PeerVerifier {
        provider: Arc::clone(&provider),
        policy,
    });
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(certificate_chain(identity), private_key(identity))?;
    config.resumption = Resumption::disabled();
    Ok(config)
}

fn server_config(identity: &Identity) -> Result<ServerConfig, TransportError> {
    let provider = provider();
    let verifier = Arc::new(PeerVerifier {
        provider: Arc::clone(&provider),
        policy: PeerPolicy::AnyValid,
    });
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certificate_chain(identity), private_key(identity))?;
    config.send_tls13_tickets = 0;
    config.session_storage = Arc::new(NoServerSessionStorage {});
    Ok(config)
}

/// Limits the next socket operation to the time left before `deadline`.
fn arm_timeouts(sock: &TcpStream, deadline: Instant) -> Result<(), TransportError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::Error::from(io::ErrorKind::TimedOut).into());
    }
    sock.set_read_timeout(Some(left))?;
    sock.set_write_timeout(Some(left))?;
    Ok(())
}

/// Drives the handshake until `deadline`, then removes the limit for the caller.
///
/// This does not use `complete_io`, which loops until the handshake ends, so a peer
/// that keeps sending single bytes would never reach a per-read timeout.
///
/// Until this side first has something to write, the earlier `first_flight` holds instead. On
/// a server that is the whole ClientHello, so a byte at a time cannot stretch it.
fn handshake<C, S>(
    conn: &mut C,
    sock: &mut TcpStream,
    deadline: Instant,
    mut first_flight: Instant,
) -> Result<(), TransportError>
where
    C: DerefMut<Target = ConnectionCommon<S>>,
    S: SideData,
{
    while conn.is_handshaking() {
        arm_timeouts(sock, deadline.min(first_flight))?;
        if conn.wants_write() {
            first_flight = deadline;
            conn.write_tls(sock)?;
            continue;
        }
        if conn.read_tls(sock)? == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        if let Err(err) = conn.process_new_packets() {
            // Best effort: this sends the TLS alert that tells the peer why.
            let _ = conn.write_tls(sock);
            return Err(err.into());
        }
    }
    // The last handshake flight, such as the client's Finished, can still be queued.
    while conn.wants_write() {
        arm_timeouts(sock, deadline)?;
        conn.write_tls(sock)?;
    }
    sock.set_read_timeout(None)?;
    sock.set_write_timeout(None)?;
    Ok(())
}

/// The device id of the peer whose certificate the handshake verified.
fn fingerprint_of(common: &CommonState) -> Result<String, TransportError> {
    let certs = common
        .peer_certificates()
        .ok_or(TransportError::NoPeerCertificate)?;
    let end_entity = certs.first().ok_or(TransportError::NoPeerCertificate)?;
    Ok(device_id_of_certificate(end_entity.as_ref()))
}

enum Tls {
    Client(StreamOwned<ClientConnection, TcpStream>),
    Server(StreamOwned<ServerConnection, TcpStream>),
}

impl Tls {
    fn common(&self) -> &CommonState {
        match self {
            Tls::Client(stream) => &stream.conn,
            Tls::Server(stream) => &stream.conn,
        }
    }

    fn socket(&self) -> &TcpStream {
        match self {
            Tls::Client(stream) => &stream.sock,
            Tls::Server(stream) => &stream.sock,
        }
    }

    /// Plaintext already decrypted. `WouldBlock` means more TLS records are needed.
    fn read_plaintext(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Tls::Client(stream) => stream.conn.reader().read(buf),
            Tls::Server(stream) => stream.conn.reader().read(buf),
        }
    }

    /// Encrypts plaintext into the TLS buffer, without touching the socket.
    fn buffer_plaintext(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Tls::Client(stream) => stream.conn.writer().write(buf),
            Tls::Server(stream) => stream.conn.writer().write(buf),
        }
    }

    /// One read from the socket into the TLS buffer. `Ok(0)` is the end of the stream.
    fn read_records(&mut self) -> io::Result<usize> {
        match self {
            Tls::Client(stream) => stream.conn.read_tls(&mut stream.sock),
            Tls::Server(stream) => stream.conn.read_tls(&mut stream.sock),
        }
    }

    /// Decrypts what `read_records` took in. A TLS failure queues an alert, sent best effort.
    fn process_records(&mut self) -> io::Result<IoState> {
        let processed = match self {
            Tls::Client(stream) => stream.conn.process_new_packets(),
            Tls::Server(stream) => stream.conn.process_new_packets(),
        };
        processed.map_err(|err| {
            let _ = self.write_pending();
            io::Error::new(io::ErrorKind::InvalidData, err)
        })
    }

    fn wants_write(&self) -> bool {
        self.common().wants_write()
    }

    /// One write from the TLS buffer to the socket. It can be partial.
    fn write_records(&mut self) -> io::Result<usize> {
        match self {
            Tls::Client(stream) => stream.conn.write_tls(&mut stream.sock),
            Tls::Server(stream) => stream.conn.write_tls(&mut stream.sock),
        }
    }

    /// Sends what TLS itself queued, such as an alert or a key update reply.
    fn write_pending(&mut self) -> io::Result<()> {
        match self {
            Tls::Client(stream) => {
                while stream.conn.wants_write() {
                    stream.conn.write_tls(&mut stream.sock)?;
                }
            }
            Tls::Server(stream) => {
                while stream.conn.wants_write() {
                    stream.conn.write_tls(&mut stream.sock)?;
                }
            }
        }
        Ok(())
    }
}

/// An established TLS 1.3 connection. It reads and writes application bytes.
pub struct Connection {
    stream: Tls,
    peer_fingerprint: String,
    read_deadline: Option<Instant>,
    write_limit: Option<Duration>,
    cancel: Option<Cancel>,
    /// What the socket holds, so a timeout that did not change costs no system call. Only the
    /// `set_socket_*` methods below change the socket's timeouts after the handshake.
    socket_read_timeout: Option<Duration>,
    socket_write_timeout: Option<Duration>,
}

impl Connection {
    /// The handshake leaves the socket with no timeouts.
    fn new(mut stream: Tls, peer_fingerprint: String) -> Connection {
        match &mut stream {
            Tls::Client(stream) => stream.conn.set_buffer_limit(Some(TLS_BUFFER_LIMIT)),
            Tls::Server(stream) => stream.conn.set_buffer_limit(Some(TLS_BUFFER_LIMIT)),
        }
        Connection {
            stream,
            peer_fingerprint,
            read_deadline: None,
            write_limit: None,
            cancel: None,
            socket_read_timeout: None,
            socket_write_timeout: None,
        }
    }

    fn set_socket_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        let held = timeout.map(socket_timeout);
        if self.socket_read_timeout != held {
            self.stream.socket().set_read_timeout(timeout)?;
            self.socket_read_timeout = held;
        }
        Ok(())
    }

    fn set_socket_write_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        let held = timeout.map(socket_timeout);
        if self.socket_write_timeout != held {
            self.stream.socket().set_write_timeout(timeout)?;
            self.socket_write_timeout = held;
        }
        Ok(())
    }

    /// Sends small writes at once instead of waiting to fill a segment (`TCP_NODELAY`), for
    /// a session whose frames are a few bytes and should arrive now, as control's are.
    pub fn set_nodelay(&self, on: bool) -> io::Result<()> {
        self.stream.socket().set_nodelay(on)
    }

    /// The peer's device id: the lowercase hex SHA-256 of its certificate, 64 characters.
    pub fn peer_fingerprint(&self) -> &str {
        &self.peer_fingerprint
    }

    /// The negotiated TLS version. It is always TLS 1.3.
    pub fn protocol_version(&self) -> Option<ProtocolVersion> {
        self.stream.common().protocol_version()
    }

    /// A 32-byte value both ends of this TLS session derive and nobody else can (RFC 8446 section 7.5).
    ///
    /// Pairing mixes it into its keys, so a relay between two TLS sessions cannot pass key confirmation.
    pub fn export_keying_material(&self, label: &[u8]) -> Result<[u8; 32], TransportError> {
        let output = [0u8; 32];
        let exported = match &self.stream {
            Tls::Client(stream) => stream.conn.export_keying_material(output, label, None),
            Tls::Server(stream) => stream.conn.export_keying_material(output, label, None),
        };
        Ok(exported?)
    }

    /// Sets the read and write timeout of the socket. `None` blocks without a limit.
    ///
    /// For reads this limits each socket call, so a peer that sends single bytes never
    /// reaches it. `set_read_deadline` is the limit for a whole read. For writes it is the
    /// limit for each `write` and `flush`, however many socket calls they take.
    pub fn set_io_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.write_limit = timeout;
        self.set_socket_read_timeout(timeout)?;
        self.set_socket_write_timeout(timeout)
    }

    /// Makes every read fail with `TimedOut` from `deadline` on, however many bytes arrive
    /// before it. While a deadline is set, it replaces the read timeout of `set_io_timeout`,
    /// and an expired one stays in force until it is replaced. After `None`, call
    /// `set_io_timeout`, because the socket keeps the time the last read had left.
    pub fn set_read_deadline(&mut self, deadline: Option<Instant>) {
        self.read_deadline = deadline;
    }

    /// Makes reads fail with `ConnectionAborted` once `cancel` is requested, within
    /// `CANCEL_POLL`. A read that is only waiting loses nothing: it wakes inside this
    /// connection and goes on waiting, so a partial frame stays intact until the request.
    /// Writes are not interrupted. After `None`, set a read deadline or call `set_io_timeout`,
    /// because the socket keeps the short time this used.
    pub fn watch_cancel(&mut self, cancel: Option<Cancel>) {
        self.cancel = cancel;
    }

    /// True once the `Cancel` under watch was requested.
    pub fn cancel_requested(&self) -> bool {
        self.cancel.as_ref().is_some_and(Cancel::is_requested)
    }

    /// True when a read would return at once, because plaintext or the end of the stream
    /// is here. Never waits. A true result can still be part of a frame, so read with a
    /// deadline set.
    ///
    /// It takes in at most one socket read, and the caller reads the plaintext before it
    /// polls again.
    pub fn poll_incoming(&mut self) -> io::Result<bool> {
        self.stream.socket().set_nonblocking(true)?;
        let read = self.stream.read_records();
        self.stream.socket().set_nonblocking(false)?;
        let ended = match read {
            Ok(count) => count == 0,
            Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => false,
            Err(err) => return Err(err),
        };
        let state = self.stream.process_records()?;
        Ok(ended || state.peer_has_closed() || state.plaintext_bytes_to_read() > 0)
    }

    /// Sends what TLS holds, under one limit for the whole call. A partial write does not
    /// restart it, so a peer that stopped reading costs one limit. A timeout is `TimedOut`
    /// on every platform, and it is the end of this connection.
    fn send_records(&mut self) -> io::Result<()> {
        let deadline = self.write_limit.map(|limit| Instant::now() + limit);
        // The first socket call gets the whole limit, which the socket usually holds already.
        let mut timeout = self.write_limit;
        while self.stream.wants_write() {
            if timeout.is_some() {
                self.set_socket_write_timeout(timeout)?;
            }
            match self.stream.write_records() {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) if is_timeout(&err) => return Err(io::ErrorKind::TimedOut.into()),
                Err(err) => return Err(err),
            }
            if let Some(deadline) = deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() && self.stream.wants_write() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                timeout = Some(left);
            }
        }
        Ok(())
    }

    /// Waits for the socket once, under the deadline, and decrypts what arrives. Returns with
    /// nothing new when the wait runs out, and the caller's loop decides what that means.
    fn receive_records(&mut self) -> io::Result<()> {
        let mut wait = self.cancel.as_ref().map(|_| CANCEL_POLL);
        if let Some(deadline) = self.read_deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            wait = Some(wait.map_or(left, |poll| poll.min(left)));
        }
        if wait.is_some() {
            self.set_socket_read_timeout(wait)?;
        }
        match self.stream.read_records() {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => return Ok(()),
            Err(err) if wait.is_some() && is_timeout(&err) => return Ok(()),
            Err(err) => return Err(err),
        }
        self.stream.process_records().map(|_| ())
    }
}

/// The timeout a socket holds once std has set `timeout` on it, which is what the cache
/// must compare with: a value that differs only below the socket's unit changes nothing.
fn socket_timeout(timeout: Duration) -> Duration {
    if cfg!(windows) { whole_millis_up(timeout) } else { whole_micros_down(timeout) }
}

/// Windows keeps whole milliseconds in a `u32`. Std rounds up, so any non-zero time is at
/// least 1 ms, and makes anything past `u32::MAX` ms that same value.
fn whole_millis_up(timeout: Duration) -> Duration {
    let millis = timeout.as_nanos().div_ceil(1_000_000).min(u128::from(u32::MAX));
    // The `min` keeps it within a `u32`.
    Duration::from_millis(millis as u64)
}

/// macOS keeps a `timeval` as it is given. Std cuts the time to whole microseconds and makes
/// a non-zero time under 1 µs into 1 µs.
fn whole_micros_down(timeout: Duration) -> Duration {
    let micros = Duration::new(timeout.as_secs(), timeout.subsec_micros() * 1_000);
    if micros.is_zero() && !timeout.is_zero() { Duration::from_micros(1) } else { micros }
}

/// Unix reports a socket timeout as `WouldBlock`, Windows as `TimedOut`.
fn is_timeout(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

impl Read for Connection {
    /// Reads plaintext. This does not go through rustls `complete_io`, which loops inside a
    /// TLS record for as long as bytes arrive, so a read deadline could not interrupt it.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.cancel_requested() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            match self.stream.read_plaintext(buf) {
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                done => return done,
            }
            self.send_records()?;
            self.receive_records()?;
        }
    }
}

impl Write for Connection {
    /// Writes through to the socket. This does not go through the rustls `Stream`, which
    /// drops a transport error once it has taken the bytes, so one stalled peer would cost
    /// a full socket timeout for each later write as well. After an error the bytes may
    /// already be with TLS, so do not write them again.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.send_records()?;
        let count = self.stream.buffer_plaintext(buf)?;
        self.send_records()?;
        Ok(count)
    }

    /// Takes every slice it can before one send, so a frame's header and body leave together.
    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        self.send_records()?;
        let mut count = 0;
        for buf in bufs {
            let taken = self.stream.buffer_plaintext(buf)?;
            count += taken;
            if taken < buf.len() {
                break;
            }
        }
        self.send_records()?;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send_records()
    }
}

/// Connects to a peer and completes the handshake.
///
/// `policy` is `Pinned` for a known peer. It is `AnyValid` for an unpaired one, and then
/// the caller must check `peer_fingerprint` before it trusts the peer.
pub fn connect(
    addr: SocketAddr,
    identity: &Identity,
    policy: PeerPolicy,
) -> Result<Connection, TransportError> {
    connect_within(addr, identity, policy, HANDSHAKE_TIMEOUT)
}

/// `connect`, with the TCP connect alone held to `tcp_limit`, for a caller that has another
/// address to try. The handshake limit stays one total from the start, whatever `tcp_limit` is.
pub fn connect_within(
    addr: SocketAddr,
    identity: &Identity,
    policy: PeerPolicy,
    tcp_limit: Duration,
) -> Result<Connection, TransportError> {
    connect_with_config(addr, client_config(identity, policy)?, tcp_limit)
}

fn connect_with_config(
    addr: SocketAddr,
    config: ClientConfig,
    tcp_limit: Duration,
) -> Result<Connection, TransportError> {
    // HANDSHAKE_TIMEOUT covers the TCP connect and the handshake together, and `tcp_limit`
    // may end the connect sooner. `connect_timeout` refuses a zero limit.
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let tcp_limit = tcp_limit.clamp(Duration::from_millis(1), HANDSHAKE_TIMEOUT);
    let mut sock = TcpStream::connect_timeout(&addr, tcp_limit)?;
    // SERVER_NAME is a valid DNS name, so this cannot fail.
    let name = ServerName::try_from(SERVER_NAME).expect("SERVER_NAME is a valid DNS name");
    let mut conn = ClientConnection::new(Arc::new(config), name)?;
    handshake(&mut conn, &mut sock, deadline, deadline)?;
    let peer_fingerprint = fingerprint_of(&conn)?;
    Ok(Connection::new(Tls::Client(StreamOwned::new(conn, sock)), peer_fingerprint))
}

/// Accepts TLS connections from any peer whose certificate verifies.
pub struct Listener {
    socket: TcpListener,
    config: Arc<ServerConfig>,
}

impl Listener {
    /// Binds the TCP listener and prepares the server configuration.
    pub fn bind(addr: SocketAddr, identity: &Identity) -> Result<Self, TransportError> {
        Ok(Self {
            socket: TcpListener::bind(addr)?,
            config: Arc::new(server_config(identity)?),
        })
    }

    /// The address actually bound, which matters when the port was 0.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Waits for one peer's TCP connection, without touching TLS.
    ///
    /// Run `Incoming::handshake` on another thread. A silent peer can hold a handshake
    /// for the full limit, and it must not delay the next peer.
    pub fn accept(&self) -> Result<Incoming, TransportError> {
        let (sock, peer) = self.socket.accept()?;
        Ok(Incoming {
            sock,
            peer,
            config: Arc::clone(&self.config),
            accepted_at: Instant::now(),
        })
    }
}

/// A TCP connection whose TLS handshake has not run yet.
pub struct Incoming {
    sock: TcpStream,
    peer: SocketAddr,
    config: Arc<ServerConfig>,
    accepted_at: Instant,
}

impl Incoming {
    /// Where the connection came from. Nothing about it is proven.
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer
    }

    /// Completes the handshake within the limit, counted from `Listener::accept`, with the
    /// ClientHello due within `CLIENT_HELLO_TIMEOUT` of it.
    ///
    /// Pairing and the session decide what the returned `peer_fingerprint` allows.
    pub fn handshake(self) -> Result<Connection, TransportError> {
        let (deadline, first_flight) =
            (self.accepted_at + HANDSHAKE_TIMEOUT, self.accepted_at + CLIENT_HELLO_TIMEOUT);
        self.handshake_within(deadline, first_flight)
    }

    #[cfg(test)]
    fn handshake_by(self, deadline: Instant) -> Result<Connection, TransportError> {
        self.handshake_within(deadline, deadline)
    }

    fn handshake_within(mut self, deadline: Instant, first_flight: Instant) -> Result<Connection, TransportError> {
        let mut conn = ServerConnection::new(self.config)?;
        handshake(&mut conn, &mut self.sock, deadline, first_flight)?;
        let peer_fingerprint = fingerprint_of(&conn)?;
        Ok(Connection::new(Tls::Server(StreamOwned::new(conn, self.sock)), peer_fingerprint))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemorySecretStore;
    use crate::wire::{WireError, read_frame, write_frame};
    use rustls::client::ResolvesClientCert;
    use rustls::sign::CertifiedKey;
    use std::thread;

    /// Keeps a broken test from blocking the suite.
    const TEST_IO_TIMEOUT: Duration = Duration::from_secs(10);

    /// Presents one fixed client identity, whatever the server asks for.
    #[derive(Debug)]
    struct FixedClientCert(Arc<CertifiedKey>);

    impl ResolvesClientCert for FixedClientCert {
        fn resolve(
            &self,
            _root_hint_subjects: &[&[u8]],
            _sigschemes: &[SignatureScheme],
        ) -> Option<Arc<CertifiedKey>> {
            Some(Arc::clone(&self.0))
        }

        fn has_certs(&self) -> bool {
            true
        }
    }

    fn identity() -> Identity {
        Identity::load_or_create(&mut MemorySecretStore::default()).expect("identity")
    }

    fn loopback() -> SocketAddr {
        "127.0.0.1:0".parse().expect("loopback address")
    }

    fn accept_one(listener: &Listener) -> Result<Connection, TransportError> {
        listener.accept()?.handshake()
    }

    #[test]
    fn handshake_limit_is_a_total_deadline() {
        let server_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");

        let attacker = thread::spawn(move || {
            let mut sock = TcpStream::connect(addr).expect("attacker connect");
            // A handshake record header that promises 16383 bytes, then a slow drip.
            sock.write_all(&[0x16, 0x03, 0x01, 0x3f, 0xff]).expect("header");
            for _ in 0..30 {
                if sock.write_all(&[0]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });

        let incoming = listener.accept().expect("accept");
        let limit = Duration::from_millis(600);
        let started = Instant::now();
        let result = incoming.handshake_by(started + limit);
        let elapsed = started.elapsed();

        assert!(result.is_err(), "a trickling peer must not complete the handshake");
        assert!(
            elapsed < limit + Duration::from_millis(400),
            "the drip outlived the deadline: {elapsed:?}"
        );
        attacker.join().expect("attacker thread");
    }

    #[test]
    fn a_client_hello_that_drips_is_cut_at_its_own_limit() {
        let server_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");

        let attacker = thread::spawn(move || {
            let mut sock = TcpStream::connect(addr).expect("attacker connect");
            sock.write_all(&[0x16, 0x03, 0x01, 0x3f, 0xff]).expect("header");
            for _ in 0..30 {
                if sock.write_all(&[0]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });

        let incoming = listener.accept().expect("accept");
        let limit = Duration::from_millis(600);
        let started = Instant::now();
        let result = incoming.handshake_within(started + HANDSHAKE_TIMEOUT, started + limit);
        let elapsed = started.elapsed();

        assert!(result.is_err(), "a dripping ClientHello must not complete the handshake");
        assert!(elapsed < limit + Duration::from_millis(400), "the drip outlived its limit: {elapsed:?}");
        assert_eq!(CLIENT_HELLO_TIMEOUT, Duration::from_secs(2));
        attacker.join().expect("attacker thread");
    }

    #[test]
    fn a_short_connect_limit_leaves_the_handshake_its_own() {
        let server_id = identity();
        let client_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");
        let tcp_limit = Duration::from_millis(200);

        // The kernel completes the TCP connect from the backlog, then the server waits well
        // past `tcp_limit` before it takes part in the handshake.
        let server = thread::spawn(move || {
            let incoming = listener.accept().expect("accept");
            thread::sleep(tcp_limit * 4);
            incoming.handshake()
        });

        let client = connect_within(addr, &client_id, PeerPolicy::AnyValid, tcp_limit);
        assert!(client.is_ok(), "the connect limit must not cut the handshake short");
        assert!(server.join().expect("server thread").is_ok());
    }

    #[test]
    fn a_silent_peer_does_not_delay_the_next_one() {
        let server_id = identity();
        let client_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");

        let silent = TcpStream::connect(addr).expect("silent connect");
        let held = listener.accept().expect("accept silent peer");

        let server = thread::spawn(move || accept_one(&listener).map(|conn| conn.peer_fingerprint().to_owned()));
        let started = Instant::now();
        let conn = connect(addr, &client_id, PeerPolicy::AnyValid).expect("connect");

        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the second peer waited for the first"
        );
        assert_eq!(conn.peer_fingerprint(), server_id.device_id());
        let server_saw = server.join().expect("server thread").expect("handshake");
        assert_eq!(server_saw, client_id.device_id());
        drop((silent, held));
    }

    #[test]
    fn loopback_exchanges_a_frame_over_tls13() {
        let server_id = identity();
        let client_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");

        let server = thread::spawn(move || {
            let mut conn = accept_one(&listener).expect("accept");
            conn.set_io_timeout(Some(TEST_IO_TIMEOUT)).expect("timeout");
            let frame = read_frame(&mut conn).expect("read frame");
            write_frame(&mut conn, &frame).expect("echo frame");
            (conn.peer_fingerprint().to_owned(), conn.protocol_version())
        });

        let pinned = PeerPolicy::Pinned(server_id.device_id().to_owned());
        let mut conn = connect(addr, &client_id, pinned).expect("connect");
        conn.set_io_timeout(Some(TEST_IO_TIMEOUT)).expect("timeout");
        write_frame(&mut conn, b"hello over tls").expect("write frame");
        assert_eq!(read_frame(&mut conn).expect("read echo"), b"hello over tls");

        assert_eq!(conn.peer_fingerprint(), server_id.device_id());
        assert_eq!(conn.protocol_version(), Some(ProtocolVersion::TLSv1_3));

        let (server_saw, server_version) = server.join().expect("server thread");
        assert_eq!(server_saw, client_id.device_id());
        assert_eq!(server_version, Some(ProtocolVersion::TLSv1_3));
    }

    /// A connected pair on loopback: the client end and the server end.
    fn pair() -> (Connection, Connection) {
        let server_id = identity();
        let client_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");
        let server = thread::spawn(move || accept_one(&listener).expect("accept"));
        let client = connect(addr, &client_id, PeerPolicy::AnyValid).expect("connect");
        (client, server.join().expect("server thread"))
    }

    /// Polls until `conn` has something, within a bound.
    fn poll_until_ready(conn: &mut Connection) -> bool {
        let limit = Instant::now() + Duration::from_secs(5);
        while Instant::now() < limit {
            if conn.poll_incoming().expect("poll") {
                return true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        false
    }

    /// The cache must match the socket exactly, or a timeout that changed would be skipped.
    fn assert_timeouts_cached(conn: &Connection) {
        let socket = conn.stream.socket();
        assert_eq!(socket.read_timeout().unwrap(), conn.socket_read_timeout);
        assert_eq!(socket.write_timeout().unwrap(), conn.socket_write_timeout);
    }

    #[test]
    fn the_cache_holds_what_the_socket_holds_at_every_edge() {
        let (mut client, _server) = pair();
        let nanos = Duration::from_nanos;
        for timeout in [
            nanos(1),
            nanos(999),
            nanos(1_001),
            nanos(999_999),
            nanos(1_000_000),
            nanos(1_000_001),
            nanos(29_000_000),
            nanos(29_000_001),
            nanos(29_400_000),
            nanos(29_999_999),
            CANCEL_POLL,
            Duration::from_secs(3),
            Duration::from_secs(30),
        ] {
            client.set_io_timeout(Some(timeout)).unwrap();
            assert_timeouts_cached(&client);
            assert_eq!(client.socket_read_timeout, Some(socket_timeout(timeout)), "{timeout:?}");
        }

        // A request that differs only below the socket's unit leaves both as they were.
        client.set_io_timeout(Some(nanos(29_000_001))).unwrap();
        let held = client.socket_read_timeout;
        client.set_io_timeout(Some(nanos(29_000_002))).unwrap();
        assert_eq!(client.socket_read_timeout, held);
        assert_timeouts_cached(&client);

        // Std refuses zero, and the cache must not hide that.
        let err = client.set_io_timeout(Some(Duration::ZERO)).expect_err("zero");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_timeouts_cached(&client);
    }

    #[test]
    fn windows_rounds_up_to_whole_milliseconds_within_a_u32() {
        let nanos = Duration::from_nanos;
        let millis = Duration::from_millis;
        assert_eq!(whole_millis_up(Duration::ZERO), Duration::ZERO);
        assert_eq!(whole_millis_up(nanos(1)), millis(1));
        assert_eq!(whole_millis_up(nanos(999_999)), millis(1));
        assert_eq!(whole_millis_up(millis(1)), millis(1));
        assert_eq!(whole_millis_up(nanos(1_000_001)), millis(2));
        assert_eq!(whole_millis_up(nanos(29_400_000)), millis(30));
        assert_eq!(whole_millis_up(millis(29)), millis(29));
        assert_eq!(whole_millis_up(Duration::from_secs(3)), millis(3_000));
        let most = millis(u64::from(u32::MAX));
        assert_eq!(whole_millis_up(most), most);
        assert_eq!(whole_millis_up(most + nanos(1)), most);
        assert_eq!(whole_millis_up(Duration::MAX), most);
    }

    #[test]
    fn macos_cuts_to_whole_microseconds_and_keeps_at_least_one() {
        let nanos = Duration::from_nanos;
        let micros = Duration::from_micros;
        assert_eq!(whole_micros_down(Duration::ZERO), Duration::ZERO);
        assert_eq!(whole_micros_down(nanos(1)), micros(1));
        assert_eq!(whole_micros_down(nanos(999)), micros(1));
        assert_eq!(whole_micros_down(nanos(1_999)), micros(1));
        assert_eq!(whole_micros_down(nanos(29_400_999)), micros(29_400));
        assert_eq!(whole_micros_down(Duration::from_secs(3) + nanos(1)), Duration::from_secs(3));
    }

    #[test]
    fn the_cached_timeouts_follow_the_socket() {
        let (mut client, mut server) = pair();
        assert_timeouts_cached(&client);
        assert_timeouts_cached(&server);

        client.set_io_timeout(Some(Duration::from_secs(3))).unwrap();
        assert_timeouts_cached(&client);
        write_frame(&mut client, b"one").unwrap();
        client.flush().unwrap();
        assert_timeouts_cached(&client);

        server.watch_cancel(Some(Cancel::new()));
        server.set_read_deadline(Some(Instant::now() + Duration::from_secs(5)));
        assert_eq!(read_frame(&mut server).unwrap(), b"one");
        assert_timeouts_cached(&server);
        assert_eq!(server.socket_read_timeout, Some(CANCEL_POLL));

        // A deadline closer than the poll shortens the wait, and the socket gets the new value.
        server.set_read_deadline(Some(Instant::now() + Duration::from_millis(30)));
        assert!(read_frame(&mut server).is_err());
        assert_timeouts_cached(&server);
        assert!(server.socket_read_timeout < Some(CANCEL_POLL), "{:?}", server.socket_read_timeout);

        server.watch_cancel(None);
        server.set_read_deadline(None);
        server.set_io_timeout(None).unwrap();
        assert_timeouts_cached(&server);
        assert_eq!(server.socket_read_timeout, None);
    }

    #[test]
    fn a_large_frame_goes_out_in_one_write() {
        let (mut client, mut server) = pair();
        let body = vec![7u8; 64 * 1024];
        let header = (body.len() as u32).to_be_bytes();
        let parts = [IoSlice::new(&header), IoSlice::new(&body)];
        assert_eq!(client.write_vectored(&parts).unwrap(), header.len() + body.len());
        assert!(!client.stream.wants_write(), "the write left TLS data behind");
        server.set_read_deadline(Some(Instant::now() + Duration::from_secs(5)));
        assert_eq!(read_frame(&mut server).unwrap(), body);
    }

    #[test]
    fn a_read_deadline_is_total_while_bytes_keep_arriving() {
        let (mut client, mut server) = pair();
        let dripper = thread::spawn(move || {
            for _ in 0..30 {
                if client.write_all(&[0]).and_then(|()| client.flush()).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        });

        let limit = Duration::from_millis(300);
        let started = Instant::now();
        server.set_read_deadline(Some(started + limit));
        let mut buffer = [0u8; 1024];
        let result = server.read_exact(&mut buffer);
        let elapsed = started.elapsed();

        assert_eq!(result.expect_err("the drip must not finish").kind(), io::ErrorKind::TimedOut);
        assert!(elapsed < limit + Duration::from_millis(400), "the drip outlived the deadline: {elapsed:?}");
        dripper.join().expect("dripper thread");
    }

    #[test]
    fn a_read_deadline_also_stops_a_silent_peer() {
        let (_client, mut server) = pair();
        server.set_read_deadline(Some(Instant::now() + Duration::from_millis(100)));
        let result = server.read(&mut [0u8; 16]);
        assert_eq!(result.expect_err("nothing was sent").kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn poll_reports_nothing_then_a_frame_and_leaves_the_socket_blocking() {
        let (mut client, mut server) = pair();
        assert!(!server.poll_incoming().expect("poll"), "nothing was sent yet");

        write_frame(&mut client, b"control").expect("write");
        assert!(poll_until_ready(&mut server));
        assert_eq!(read_frame(&mut server).expect("read"), b"control");
        assert!(!server.poll_incoming().expect("poll"), "the frame was consumed");

        // A blocking read must wait for the next frame, not fail with `WouldBlock`.
        server.set_io_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            write_frame(&mut client, b"later").expect("write");
            client
        });
        assert_eq!(read_frame(&mut server).expect("blocking read"), b"later");
        drop(writer.join().expect("writer thread"));
    }

    #[test]
    fn poll_finds_plaintext_that_an_earlier_read_buffered() {
        let (mut client, mut server) = pair();
        // One socket read can take in both frames, which leaves nothing on the socket for
        // a check that looks only there.
        write_frame(&mut client, b"first").expect("write");
        write_frame(&mut client, b"second").expect("write");
        thread::sleep(Duration::from_millis(50));

        assert_eq!(read_frame(&mut server).expect("read"), b"first");
        assert!(server.poll_incoming().expect("poll"), "the second frame is already here");
        assert_eq!(read_frame(&mut server).expect("read"), b"second");
    }

    #[test]
    fn poll_reports_a_closed_peer_and_the_read_fails() {
        let (client, mut server) = pair();
        drop(client);
        assert!(poll_until_ready(&mut server));
        server.set_io_timeout(Some(TEST_IO_TIMEOUT)).expect("timeout");
        let err = read_frame(&mut server).expect_err("the peer is gone");
        assert!(matches!(err, WireError::Io(err) if err.kind() == io::ErrorKind::UnexpectedEof));
    }

    /// Runs one handshake and returns the exporter value each end derived for `label`.
    fn exporters(server_id: Identity, client_id: &Identity, label: &'static [u8]) -> ([u8; 32], [u8; 32]) {
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");
        let server = thread::spawn(move || {
            let conn = accept_one(&listener).expect("accept");
            conn.export_keying_material(label).expect("server exporter")
        });
        let conn = connect(addr, client_id, PeerPolicy::AnyValid).expect("connect");
        let client_value = conn.export_keying_material(label).expect("client exporter");
        (client_value, server.join().expect("server thread"))
    }

    #[test]
    fn exporter_matches_within_a_session_and_differs_between_sessions() {
        let client_id = identity();
        let (client_one, server_one) = exporters(identity(), &client_id, b"EXPORTER-test-a");
        let (client_two, server_two) = exporters(identity(), &client_id, b"EXPORTER-test-a");
        let (client_label, server_label) = exporters(identity(), &client_id, b"EXPORTER-test-b");

        assert_eq!(client_one, server_one, "both ends of a session derive the same value");
        assert_eq!(client_two, server_two);
        assert_eq!(client_label, server_label);
        assert_ne!(client_one, client_two, "two sessions derive different values");
        assert_ne!(client_one, [0u8; 32]);
    }

    #[test]
    fn pinned_connection_fails_when_fingerprint_differs() {
        let server_id = identity();
        let wrong_id = identity();
        let client_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");

        let server = thread::spawn(move || accept_one(&listener).is_err());

        // The client pins a device id that the server does not present.
        let pinned = PeerPolicy::Pinned(wrong_id.device_id().to_owned());
        let result = connect(addr, &client_id, pinned);
        assert!(
            matches!(
                result,
                Err(TransportError::Tls(TlsError::InvalidCertificate(
                    CertificateError::ApplicationVerificationFailure
                )))
            ),
            "a pin mismatch must fail with the pin error"
        );
        assert!(server.join().expect("server thread"), "the server must not complete the handshake");
    }

    #[test]
    fn server_rejects_a_client_without_certificate() {
        let server_id = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");

        let server = thread::spawn(move || matches!(accept_one(&listener), Err(TransportError::Tls(_))));

        let provider = provider();
        let verifier = Arc::new(PeerVerifier {
            provider: Arc::clone(&provider),
            policy: PeerPolicy::AnyValid,
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 only")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();

        // The client may finish its side first. What matters is that the server refuses it with a TLS error.
        let _client = connect_with_config(addr, config, HANDSHAKE_TIMEOUT);
        assert!(server.join().expect("server thread"), "a client without a certificate must be refused by TLS");
    }

    #[test]
    fn server_rejects_a_client_that_cannot_sign_for_its_certificate() {
        let server_id = identity();
        let cert_owner = identity();
        let key_owner = identity();
        let listener = Listener::bind(loopback(), &server_id).expect("bind");
        let addr = listener.local_addr().expect("local address");

        let server = thread::spawn(move || accept_one(&listener).err());

        // rustls refuses a mismatched pair in with_client_auth_cert, so the pair is
        // handed over through a resolver. The client then signs with the wrong key.
        let provider = provider();
        let signing_key = provider
            .key_provider
            .load_private_key(private_key(&key_owner))
            .expect("signing key");
        let mismatched = CertifiedKey::new(certificate_chain(&cert_owner), signing_key);
        let verifier = Arc::new(PeerVerifier {
            provider: Arc::clone(&provider),
            policy: PeerPolicy::AnyValid,
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 only")
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_cert_resolver(Arc::new(FixedClientCert(Arc::new(mismatched))));

        let _client = connect_with_config(addr, config, HANDSHAKE_TIMEOUT);
        let server_error = server.join().expect("server thread");
        assert!(
            matches!(
                server_error,
                Some(TransportError::Tls(TlsError::InvalidCertificate(
                    CertificateError::BadSignature
                )))
            ),
            "the server must reject the bad CertificateVerify signature, got another error"
        );
    }

    #[test]
    fn a_cancel_ends_a_waiting_read_and_leaves_the_connection_writable() {
        let (mut client, mut server) = pair();
        let cancel = Cancel::new();
        server.watch_cancel(Some(cancel.clone()));
        server.set_read_deadline(Some(Instant::now() + Duration::from_secs(20)));

        let started = Instant::now();
        let requested = thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            cancel.request();
        });
        let err = read_frame(&mut server).unwrap_err();
        requested.join().unwrap();

        assert!(matches!(&err, WireError::Io(err) if err.kind() == io::ErrorKind::ConnectionAborted), "{err:?}");
        assert!(server.cancel_requested());
        assert!(started.elapsed() >= Duration::from_millis(250), "{:?}", started.elapsed());
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());

        write_frame(&mut server, b"bye").unwrap();
        server.flush().unwrap();
        client.set_read_deadline(Some(Instant::now() + Duration::from_secs(20)));
        assert_eq!(read_frame(&mut client).unwrap(), b"bye");
    }

    #[test]
    fn a_watched_read_keeps_a_frame_that_pauses_longer_than_the_poll() {
        let (mut client, mut server) = pair();
        server.watch_cancel(Some(Cancel::new()));
        server.set_read_deadline(Some(Instant::now() + Duration::from_secs(20)));

        let writing = thread::spawn(move || {
            for byte in [0, 0, 0, 2, b'o', b'k'] {
                client.write_all(&[byte]).unwrap();
                client.flush().unwrap();
                thread::sleep(CANCEL_POLL + Duration::from_millis(20));
            }
            client
        });
        assert_eq!(read_frame(&mut server).unwrap(), b"ok");
        drop(writing.join().unwrap());
    }

    #[test]
    fn a_watched_read_still_ends_at_its_deadline_and_a_read_without_a_deadline_stays_open() {
        let (mut client, mut server) = pair();
        server.watch_cancel(Some(Cancel::new()));
        server.set_read_deadline(Some(Instant::now() + Duration::from_millis(250)));
        let started = Instant::now();
        let err = read_frame(&mut server).unwrap_err();
        assert!(matches!(&err, WireError::Io(err) if err.kind() == io::ErrorKind::TimedOut), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());

        server.set_read_deadline(None);
        let reading = thread::spawn(move || read_frame(&mut server).map(|frame| frame.len()).unwrap());
        thread::sleep(CANCEL_POLL * 3);
        write_frame(&mut client, b"late").unwrap();
        client.flush().unwrap();
        assert_eq!(reading.join().unwrap(), 4);
    }

    #[test]
    fn a_read_with_no_cancel_under_watch_ignores_a_request() {
        let (mut client, mut server) = pair();
        let cancel = Cancel::new();
        server.watch_cancel(Some(cancel.clone()));
        server.watch_cancel(None);
        cancel.request();
        assert!(!server.cancel_requested());
        write_frame(&mut client, b"still here").unwrap();
        client.flush().unwrap();
        server.set_read_deadline(Some(Instant::now() + Duration::from_secs(20)));
        assert_eq!(read_frame(&mut server).unwrap(), b"still here");
    }
}
