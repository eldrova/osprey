//! Dev-only throughput check (US-035): raw TCP against a full session, file to file.
//!
//! Each round sends one file three ways, and the sending side times each run from the TCP
//! connect to the receiver's answer:
//!
//! - Raw TCP, file to file: the file in 64 KiB reads, written to the receiver's disk in 64 KiB
//!   writes and synced with `sync_all`, then a one-byte answer. The ratio uses this run, because
//!   it does the disk work a session does, minus TLS and the protocol.
//! - Session: `transport::connect`, `session::discover` and `session::send` to a
//!   `session::Server` whose host accepts the prompt at once. TLS 1.3, the Ask, the path guard,
//!   the temp folder, the sync of a large file and the move into place all count, up to `Ack`.
//! - Raw TCP, memory to memory: the same byte count from a buffer, dropped on arrival. Context
//!   only: what the link carries with no disk.
//!
//! After each file run the receiver hashes its copy with SHA-256 and deletes it, outside the
//! timer, and the sender compares that hash with the source's.
//!
//! Commands:
//!
//! - `osprey-bench loopback [--size-mib N] [--rounds N] [--seconds N]`: both sides in this process,
//!   on 127.0.0.1. The source and every copy live in a new folder under the temp folder, which
//!   goes when the run ends.
//! - `osprey-bench serve --bind <ip:port> --dir <folder> [--size-mib N] [--seconds N]`: the
//!   receiving side for a real link. Raw TCP listens on `port`, the session on `port + 1`, on the
//!   machine's own address (never 0.0.0.0). It accepts every Ask of one file up to `--size-mib`
//!   and every raw run up to that size, from anyone who can reach it, if the folder has room. It
//!   deletes each copy after hashing it, and whatever else arrived, and exits when a sender says
//!   so or the time runs out (default 600 s).
//! - `osprey-bench send --to <ip:port> [--size-mib N] [--rounds N] [--seconds N]`: the sending side
//!   for a real link, against `serve`. The source goes in a new folder under the temp folder.
//!
//! Defaults: `--size-mib 1024` (at most 2048), `--rounds 5`.
//!
//! `loopback` and `send` print a Markdown report. Exit 0: session at least 80% of raw TCP file to
//! file. 1: under that. 2: the run failed or ran out of time.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use osprey_core::identity::Identity;
use osprey_core::pairing::{PairingError, PendingCode};
use osprey_core::send::{self, CHUNK_SIZE};
use osprey_core::session::{self, Answer, Cancel, Device, Host, Outcome, Outgoing, Prompt, Report};
use osprey_core::store::{MemorySecretStore, Peer, PeerStore, StoreError};
use osprey_core::transport::{self, Listener, PeerPolicy};
use osprey_core::receive::FREE_SPACE_MARGIN;
use osprey_core::wire::{Item, Media, Os};
use ring::digest::{Context, SHA256};

const MIB: u64 = 1024 * 1024;
/// The largest file a run sends, and so the most `serve` takes in one run.
const MAX_SIZE: u64 = 2048 * MIB;
/// The share of raw TCP file to file a session must reach (US-035).
const TARGET_PERCENT: f64 = 80.0;
const FILE_NAME: &str = "osprey-bench.bin";
const RAW_NAME: &str = "osprey-bench-raw.bin";
/// One socket call on the raw side.
const IO_LIMIT: Duration = Duration::from_secs(30);
/// How long the receiver may take to hash and delete a copy.
const VERDICT_LIMIT: Duration = Duration::from_secs(120);
const CONNECT_LIMIT: Duration = Duration::from_secs(10);

const FILE_RUN: u8 = b'F';
const MEMORY_RUN: u8 = b'M';
const VERDICT: u8 = b'W';
const QUIT: u8 = b'Q';

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Loopback { size: u64, rounds: usize, seconds: u64 },
    Serve { bind: SocketAddr, dir: PathBuf, seconds: u64, cap: u64 },
    Send { to: SocketAddr, size: u64, rounds: usize, seconds: u64 },
}

const USAGE: &str = "usage: osprey-bench loopback [--size-mib N] [--rounds N] [--seconds N]\n       \
osprey-bench serve --bind <ip:port> --dir <folder> [--size-mib N] [--seconds N]\n       \
osprey-bench send --to <ip:port> [--size-mib N] [--rounds N] [--seconds N]";

fn parse(args: &[String]) -> Result<Command, String> {
    let (name, rest) = match args.split_first() {
        Some((name, rest)) => (name.as_str(), rest),
        None => ("loopback", &[][..]),
    };
    let mut size = 1024 * MIB;
    let mut rounds = 5;
    let mut seconds = None;
    let mut bind = None;
    let mut dir = None;
    let mut to = None;
    let mut options = rest.iter();
    while let Some(option) = options.next() {
        let value = options.next().ok_or_else(|| format!("{option} needs a value"))?;
        let number = || value.parse::<u64>().map_err(|_| format!("{option} needs a number"));
        let address = || value.parse::<SocketAddr>().map_err(|_| format!("{option} needs ip:port"));
        match option.as_str() {
            "--size-mib" => size = number()?.checked_mul(MIB).ok_or("--size-mib is too large")?,
            "--rounds" => rounds = number()? as usize,
            "--seconds" => seconds = Some(number()?),
            "--bind" => bind = Some(address()?),
            "--to" => to = Some(address()?),
            "--dir" => dir = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown option {option}")),
        }
    }
    if size == 0 || rounds == 0 {
        return Err("--size-mib and --rounds must be at least 1".to_owned());
    }
    if size > MAX_SIZE {
        return Err(format!("--size-mib is at most {}", MAX_SIZE / MIB));
    }
    let only = |allowed: &[&str]| -> Result<(), String> {
        let given = [("--bind", bind.is_some()), ("--to", to.is_some()), ("--dir", dir.is_some())];
        match given.iter().find(|(flag, set)| *set && !allowed.contains(flag)) {
            Some((flag, _)) => Err(format!("{name} takes no {flag}")),
            None => Ok(()),
        }
    };
    match name {
        "loopback" => {
            only(&[])?;
            Ok(Command::Loopback { size, rounds, seconds: seconds.unwrap_or(600) })
        }
        "serve" => {
            only(&["--bind", "--dir"])?;
            let bind = bind.ok_or("serve needs --bind")?;
            if bind.port() == 0 || bind.port() == u16::MAX {
                return Err("serve needs a fixed port below 65535".to_owned());
            }
            // It accepts what anyone sends, so it listens on one network only.
            if bind.ip().is_unspecified() {
                return Err("serve needs this machine's own address, not 0.0.0.0".to_owned());
            }
            let dir = dir.ok_or("serve needs --dir")?;
            Ok(Command::Serve { bind, dir, seconds: seconds.unwrap_or(600), cap: size })
        }
        "send" => {
            only(&["--to"])?;
            let to = to.ok_or("send needs --to")?;
            if to.port() == u16::MAX {
                return Err("--to needs a port below 65535".to_owned());
            }
            Ok(Command::Send { to, size, rounds, seconds: seconds.unwrap_or(900) })
        }
        _ => Err(format!("unknown command {name}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse(&args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("osprey-bench: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = match command {
        Command::Loopback { size, rounds, seconds } => {
            Scratch::new().and_then(|scratch| {
                watchdog(Duration::from_secs(seconds), Some(scratch.path.clone()));
                loopback(&scratch, size, rounds)
            })
        }
        Command::Send { to, size, rounds, seconds } => Scratch::new().and_then(|scratch| {
            watchdog(Duration::from_secs(seconds), Some(scratch.path.clone()));
            let target = Target { raw: to, session: SocketAddr::new(to.ip(), to.port() + 1) };
            let source = scratch.path.join(FILE_NAME);
            write_pattern(&source, size).map_err(|err| format!("writing the source: {err}"))?;
            let results = run_rounds(&target, &source, size, rounds);
            let _ = quit(&target);
            results
        }),
        Command::Serve { bind, dir, seconds, cap } => {
            watchdog(Duration::from_secs(seconds), None);
            return match serve(bind, &dir, cap) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    eprintln!("osprey-bench: {message}");
                    ExitCode::from(2)
                }
            };
        }
    };
    match result {
        Ok(results) => {
            print!("{}", results.report());
            if results.met() { ExitCode::SUCCESS } else { ExitCode::from(1) }
        }
        Err(message) => {
            eprintln!("osprey-bench: {message}");
            ExitCode::from(2)
        }
    }
}

/// Ends the process once `limit` has passed, removing `cleanup` first.
fn watchdog(limit: Duration, cleanup: Option<PathBuf>) {
    thread::spawn(move || {
        thread::sleep(limit);
        eprintln!("osprey-bench: stopped after {} s", limit.as_secs());
        if let Some(folder) = cleanup {
            let _ = fs::remove_dir_all(folder);
        }
        std::process::exit(2);
    });
}

/// A new folder under the temp folder, removed on drop.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new() -> Result<Scratch, String> {
        Scratch::tagged("")
    }

    /// A scratch folder whose name ends in `tag`, so tests in one process each get their own.
    fn tagged(tag: &str) -> Result<Scratch, String> {
        let path = std::env::temp_dir().join(format!("osprey-bench-{}{tag}", std::process::id()));
        // A folder of that name belongs to someone else, so it is never reused or removed.
        fs::create_dir(&path).map_err(|err| format!("creating {}: {err}", path.display()))?;
        Ok(Scratch { path })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn loopback(scratch: &Scratch, size: u64, rounds: usize) -> Result<Results, String> {
    let received = scratch.path.join("received");
    fs::create_dir(&received).map_err(|err| err.to_string())?;
    let source = scratch.path.join(FILE_NAME);
    write_pattern(&source, size).map_err(|err| format!("writing the source: {err}"))?;
    let any = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let server = Receiving::start(any, any, received, size).map_err(|err| format!("listening: {err}"))?;
    let target = server.target;
    let results = run_rounds(&target, &source, size, rounds);
    let _ = quit(&target);
    server.join();
    results
}

fn serve(bind: SocketAddr, dir: &Path, cap: u64) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    let session = SocketAddr::new(bind.ip(), bind.port() + 1);
    let server = Receiving::start(bind, session, dir.to_path_buf(), cap)
        .map_err(|err| format!("listening: {err}"))?;
    println!(
        "osprey-bench: raw TCP on {}, session on {}, copies go to {}, at most {} MiB each. \
         It accepts every such Ask from anyone who can reach it until it stops.",
        server.target.raw,
        server.target.session,
        dir.display(),
        cap / MIB
    );
    server.join();
    Ok(())
}

/// Where a sender reaches the receiving side.
#[derive(Debug, Clone, Copy)]
struct Target {
    raw: SocketAddr,
    session: SocketAddr,
}

/// The SHA-256 of the last copy, or why there is none. Each verdict is taken once.
#[derive(Default)]
struct Verdicts {
    slot: Mutex<Option<Result<[u8; 32], String>>>,
    ready: Condvar,
}

impl Verdicts {
    fn put(&self, verdict: Result<[u8; 32], String>) {
        *self.slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(verdict);
        self.ready.notify_all();
    }

    fn take(&self, limit: Duration) -> Result<[u8; 32], String> {
        let slot = self.slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (mut slot, _) = self
            .ready
            .wait_timeout_while(slot, limit, |slot| slot.is_none())
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.take().unwrap_or_else(|| Err("no copy arrived".to_owned()))
    }
}

/// The receiving side: a raw TCP listener on one thread, and a session `Server`.
struct Receiving {
    target: Target,
    raw: JoinHandle<()>,
    session: session::Server,
}

impl Receiving {
    fn start(raw: SocketAddr, session: SocketAddr, dir: PathBuf, cap: u64) -> io::Result<Receiving> {
        let verdicts = Arc::new(Verdicts::default());
        let identity = new_identity()?;
        let host = Arc::new(BenchHost {
            device: Device {
                device_id: identity.device_id().to_owned(),
                name: "osprey-bench".to_owned(),
                model: "Bench".to_owned(),
                os: if cfg!(windows) { Os::Windows } else { Os::Macos },
                media: Media { heif: false, image: false },
            },
            peers: Mutex::new(NoPeers),
            destination: dir.clone(),
            verdicts: Arc::clone(&verdicts),
            cap,
        });
        let listener = Listener::bind(session, &identity).map_err(io::Error::other)?;
        let session = session::Server::start(listener, host).map_err(io::Error::other)?;
        let socket = TcpListener::bind(raw)?;
        let target = Target { raw: socket.local_addr()?, session: session.local_addr() };
        let raw = thread::Builder::new()
            .name("bench-raw".to_owned())
            .spawn(move || serve_raw(&socket, &dir, &verdicts, cap))?;
        Ok(Receiving { target, raw, session })
    }

    /// Waits for a sender's quit, then stops the session server.
    fn join(self) {
        let _ = self.raw.join();
        self.session.stop();
    }
}

fn serve_raw(socket: &TcpListener, dir: &Path, verdicts: &Verdicts, cap: u64) {
    for stream in socket.incoming() {
        let Ok(stream) = stream else { continue };
        match serve_raw_one(stream, dir, verdicts, cap) {
            Ok(true) => return,
            Ok(false) => {}
            Err(err) => eprintln!("osprey-bench: raw TCP: {err}"),
        }
    }
}

/// One raw TCP exchange. True when the sender asked the receiving side to stop.
fn serve_raw_one(mut stream: TcpStream, dir: &Path, verdicts: &Verdicts, cap: u64)
    -> io::Result<bool> {
    stream.set_read_timeout(Some(IO_LIMIT))?;
    stream.set_write_timeout(Some(IO_LIMIT))?;
    let mut command = [0u8; 1];
    stream.read_exact(&mut command)?;
    match command[0] {
        FILE_RUN => {
            let size = read_u64(&mut stream)?;
            let free = osprey_core::receive::free_space(dir)?;
            if let Err(message) = raw_size_ok(size, cap, free) {
                verdicts.put(Err(message.clone()));
                return Err(io::Error::other(message));
            }
            let path = dir.join(RAW_NAME);
            match receive_to_file(&mut stream, &path, size) {
                Ok(()) => {
                    stream.write_all(&[1])?;
                    verdicts.put(hash_and_remove(&path));
                }
                Err(err) => {
                    let _ = fs::remove_file(&path);
                    verdicts.put(Err(format!("raw TCP copy failed: {err}")));
                    return Err(err);
                }
            }
        }
        MEMORY_RUN => {
            let size = read_u64(&mut stream)?;
            raw_size_ok(size, cap, u64::MAX).map_err(io::Error::other)?;
            let mut buffer = vec![0u8; CHUNK_SIZE];
            let mut left = size;
            while left > 0 {
                let wanted = left.min(CHUNK_SIZE as u64) as usize;
                stream.read_exact(&mut buffer[..wanted])?;
                left -= wanted as u64;
            }
            stream.write_all(&[1])?;
        }
        VERDICT => match verdicts.take(VERDICT_LIMIT) {
            Ok(hash) => {
                stream.write_all(&[1])?;
                stream.write_all(&hash)?;
            }
            Err(message) => {
                let bytes = message.as_bytes();
                stream.write_all(&[0])?;
                stream.write_all(&(bytes.len() as u64).to_be_bytes())?;
                stream.write_all(bytes)?;
            }
        },
        QUIT => return Ok(true),
        other => return Err(io::Error::other(format!("unknown command {other}"))),
    }
    Ok(false)
}

/// A raw run of `size` bytes fits: at most `cap`, the size `serve` started with, and room for
/// it with the session receiver's margin.
fn raw_size_ok(size: u64, cap: u64, free: u64) -> Result<(), String> {
    if size > cap {
        return Err(format!("a run of {size} bytes is over the {cap}-byte cap"));
    }
    if size.checked_add(FREE_SPACE_MARGIN).is_none_or(|needed| free < needed) {
        return Err(format!("no room for {size} bytes: {free} free"));
    }
    Ok(())
}

/// An Ask the bench takes: one file at the top level, at most `cap`. Anything else is
/// declined, so no folder, text or link ever arrives.
fn ask_ok(items: &[Item], total: u64, cap: u64) -> bool {
    matches!(items, [item] if item.kind == "file"
        && item.path.as_deref().is_some_and(|path| !path.is_empty() && !path.contains('/')))
        && total <= cap
}

/// The entry directly under `dir` that holds `file`: what the receiver moved into place. None
/// for a path outside `dir`, and never `dir` itself. Names are compared after the prefix and
/// root, because on Windows the receiver reports `\\?\C:\...` for a folder given as `C:\...`.
fn top_level(dir: &Path, file: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let names = |path: &Path| -> Vec<std::ffi::OsString> {
        path.components()
            .filter_map(|part| match part {
                Component::Normal(name) => Some(name.to_owned()),
                _ => None,
            })
            .collect()
    };
    if file.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir)) {
        return None;
    }
    let (dir_names, file_names) = (names(dir), names(file));
    if !file_names.starts_with(&dir_names) {
        return None;
    }
    file_names.get(dir_names.len()).map(|name| dir.join(name))
}

/// Removes every top-level entry under `dir` that `files` arrived in, whole, so a folder a
/// peer sent goes too. A link is removed, never followed.
fn remove_received(dir: &Path, files: &[PathBuf]) {
    let mut entries: Vec<PathBuf> = files.iter().filter_map(|file| top_level(dir, file)).collect();
    entries.sort();
    entries.dedup();
    for entry in entries {
        let _ = match fs::symlink_metadata(&entry) {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&entry),
            Ok(_) => fs::remove_file(&entry),
            Err(_) => Ok(()),
        };
    }
}

/// Writes in 64 KiB pieces, as the session's receiver writes one frame at a time, and syncs.
fn receive_to_file(stream: &mut TcpStream, path: &Path, size: u64) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut left = size;
    while left > 0 {
        let wanted = left.min(CHUNK_SIZE as u64) as usize;
        stream.read_exact(&mut buffer[..wanted])?;
        file.write_all(&buffer[..wanted])?;
        left -= wanted as u64;
    }
    file.sync_all()
}

fn read_u64(stream: &mut TcpStream) -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    stream.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}

/// A visible receiver that accepts every Ask at once and keeps no paired devices.
struct BenchHost {
    device: Device,
    peers: Mutex<NoPeers>,
    destination: PathBuf,
    verdicts: Arc<Verdicts>,
    /// The most one Ask may carry.
    cap: u64,
}

impl Host for BenchHost {
    fn device(&self) -> Device {
        self.device.clone()
    }

    fn visible(&self) -> bool {
        true
    }

    fn busy(&self) -> bool {
        false
    }

    fn peers(&self) -> &Mutex<dyn PeerStore + Send> {
        &self.peers
    }

    fn pending_code(&self) -> Option<Arc<PendingCode>> {
        None
    }

    fn destination(&self) -> PathBuf {
        self.destination.clone()
    }

    fn prompt(&self, prompt: Prompt, answer: Answer) {
        // The session checks the free space itself, at the Ask.
        if ask_ok(&prompt.items, prompt.total_size, self.cap) {
            answer.accept();
        } else {
            answer.decline();
        }
    }

    fn auto_accepted(&self, _prompt: Prompt) {}

    fn ended(&self, report: Report) {
        // Hosts must not block, so the hash runs on a thread of its own.
        let verdicts = Arc::clone(&self.verdicts);
        let destination = self.destination.clone();
        thread::spawn(move || {
            let verdict = match report.outcome {
                // `ask_ok` takes one top-level file only, so one path is the copy.
                Outcome::Done { delivered } => match delivered.files.as_slice() {
                    [file] => hash_and_remove(file),
                    files => {
                        remove_received(&destination, files);
                        Err(format!("{} files arrived, not one", files.len()))
                    }
                },
                outcome => Err(format!("the session ended {}", outcome.state().as_str())),
            };
            verdicts.put(verdict);
        });
    }

    fn pairing_ended(&self, _result: Result<Peer, PairingError>) {}
}

struct NoPeers;

impl PeerStore for NoPeers {
    fn list(&self) -> Result<Vec<Peer>, StoreError> {
        Ok(Vec::new())
    }

    fn get(&self, _device_id: &str) -> Result<Option<Peer>, StoreError> {
        Ok(None)
    }

    fn put(&mut self, _peer: Peer) -> Result<(), StoreError> {
        Ok(())
    }

    fn remove(&mut self, _device_id: &str) -> Result<(), StoreError> {
        Ok(())
    }
}

fn new_identity() -> io::Result<Identity> {
    Identity::load_or_create(&mut MemorySecretStore::default()).map_err(io::Error::other)
}

fn hash_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    // ring's SHA-256 is assembly, so the release profile's size optimisation does not slow it.
    let mut hasher = Context::new(&SHA256);
    let mut buffer = vec![0u8; MIB as usize];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mut hash = [0u8; 32];
    hash.copy_from_slice(hasher.finish().as_ref());
    Ok(hash)
}

fn hash_and_remove(path: &Path) -> Result<[u8; 32], String> {
    let hash = hash_file(path).map_err(|err| format!("hashing the copy: {err}"));
    let removed = fs::remove_file(path).map_err(|err| format!("removing the copy: {err}"));
    removed.and(hash)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Fills `path` with `size` bytes of a xorshift sequence, so no layer can compress or skip it.
fn write_pattern(path: &Path, size: u64) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut buffer = vec![0u8; MIB as usize];
    let mut left = size;
    while left > 0 {
        fill_pattern(&mut state, &mut buffer);
        let wanted = left.min(MIB) as usize;
        file.write_all(&buffer[..wanted])?;
        left -= wanted as u64;
    }
    file.sync_all()
}

fn fill_pattern(state: &mut u64, buffer: &mut [u8]) {
    for word in buffer.chunks_mut(8) {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        let bytes = state.to_le_bytes();
        word.copy_from_slice(&bytes[..word.len()]);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    RawFile,
    Session,
    RawMemory,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::RawFile, Kind::Session, Kind::RawMemory];

    fn label(self) -> &'static str {
        match self {
            Kind::RawFile => "Raw TCP, file to file, synced (the baseline)",
            Kind::Session => "Session, file to file, synced (TLS 1.3, connect to `Ack`)",
            Kind::RawMemory => "Raw TCP, memory to memory (context only)",
        }
    }
}

struct Results {
    size: u64,
    rounds: usize,
    /// Seconds per run, in round order, for each kind.
    seconds: Vec<(Kind, Vec<f64>)>,
    source_hash: [u8; 32],
}

fn run_rounds(target: &Target, source: &Path, size: u64, rounds: usize) -> Result<Results, String> {
    let source_hash = hash_file(source).map_err(|err| format!("hashing the source: {err}"))?;
    let identity = new_identity().map_err(|err| err.to_string())?;
    let mut seconds: Vec<(Kind, Vec<f64>)> = Kind::ALL.iter().map(|kind| (*kind, Vec::new())).collect();
    for round in 1..=rounds {
        for (kind, times) in &mut seconds {
            let took = match kind {
                Kind::RawFile => raw_file(target, source, size).map_err(|err| err.to_string()),
                Kind::Session => session_file(target, &identity, source),
                Kind::RawMemory => raw_memory(target, size).map_err(|err| err.to_string()),
            }
            .map_err(|err| format!("round {round}, {}: {err}", kind.label()))?;
            if *kind != Kind::RawMemory {
                let copy = verdict(target)
                    .map_err(|err| format!("round {round}, {}: {err}", kind.label()))?;
                if copy != source_hash {
                    return Err(format!(
                        "round {round}, {}: the copy's SHA-256 is {}, the source's {}",
                        kind.label(),
                        hex(&copy),
                        hex(&source_hash)
                    ));
                }
            }
            times.push(took.as_secs_f64());
        }
    }
    Ok(Results { size, rounds, seconds, source_hash })
}

fn connect_raw(target: &Target) -> io::Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&target.raw, CONNECT_LIMIT)?;
    stream.set_read_timeout(Some(IO_LIMIT))?;
    stream.set_write_timeout(Some(IO_LIMIT))?;
    Ok(stream)
}

fn await_answer(stream: &mut TcpStream) -> io::Result<()> {
    let mut answer = [0u8; 1];
    stream.read_exact(&mut answer)?;
    if answer[0] != 1 {
        return Err(io::Error::other("the receiver answered with a failure"));
    }
    Ok(())
}

fn raw_file(target: &Target, source: &Path, size: u64) -> io::Result<Duration> {
    let mut file = File::open(source)?;
    let mut buffer = vec![0u8; CHUNK_SIZE];
    let started = Instant::now();
    let mut stream = connect_raw(target)?;
    stream.write_all(&[FILE_RUN])?;
    stream.write_all(&size.to_be_bytes())?;
    let mut left = size;
    while left > 0 {
        let wanted = left.min(CHUNK_SIZE as u64) as usize;
        file.read_exact(&mut buffer[..wanted])?;
        stream.write_all(&buffer[..wanted])?;
        left -= wanted as u64;
    }
    await_answer(&mut stream)?;
    Ok(started.elapsed())
}

fn raw_memory(target: &Target, size: u64) -> io::Result<Duration> {
    let mut buffer = vec![0u8; CHUNK_SIZE];
    fill_pattern(&mut 1, &mut buffer);
    let started = Instant::now();
    let mut stream = connect_raw(target)?;
    stream.write_all(&[MEMORY_RUN])?;
    stream.write_all(&size.to_be_bytes())?;
    let mut left = size;
    while left > 0 {
        let wanted = left.min(CHUNK_SIZE as u64) as usize;
        stream.write_all(&buffer[..wanted])?;
        left -= wanted as u64;
    }
    await_answer(&mut stream)?;
    Ok(started.elapsed())
}

fn session_file(target: &Target, identity: &Identity, source: &Path) -> Result<Duration, String> {
    let manifest = send::expand(&[source]).map_err(|err| err.to_string())?;
    let outgoing = Outgoing { sender_name: "osprey-bench".to_owned(), manifest, preview_jpeg: None };
    let started = Instant::now();
    let mut conn = transport::connect(target.session, identity, PeerPolicy::AnyValid)
        .map_err(|err| format!("connect: {err}"))?;
    let peer = session::discover(&mut conn)
        .map_err(|outcome| format!("discover ended {}", outcome.state().as_str()))?;
    match session::send(&mut conn, &peer, outgoing, &Cancel::new(), &mut |_| {}) {
        Outcome::Done { .. } => Ok(started.elapsed()),
        outcome => Err(format!("the session ended {}: {outcome:?}", outcome.state().as_str())),
    }
}

/// The SHA-256 of the copy the last file run left, once the receiving side has hashed it.
fn verdict(target: &Target) -> io::Result<[u8; 32]> {
    let mut stream = connect_raw(target)?;
    stream.set_read_timeout(Some(VERDICT_LIMIT + IO_LIMIT))?;
    stream.write_all(&[VERDICT])?;
    let mut status = [0u8; 1];
    stream.read_exact(&mut status)?;
    if status[0] == 1 {
        let mut hash = [0u8; 32];
        stream.read_exact(&mut hash)?;
        return Ok(hash);
    }
    let length = read_u64(&mut stream)?.min(4096);
    let mut message = vec![0u8; length as usize];
    stream.read_exact(&mut message)?;
    Err(io::Error::other(String::from_utf8_lossy(&message).into_owned()))
}

fn quit(target: &Target) -> io::Result<()> {
    connect_raw(target)?.write_all(&[QUIT])
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    if sorted.len() % 2 == 1 { sorted[middle] } else { (sorted[middle - 1] + sorted[middle]) / 2.0 }
}

/// Digits in groups of three, as `docs/measurements.md` writes them.
fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

impl Results {
    fn rates(&self, kind: Kind) -> Vec<f64> {
        let (_, seconds) = self.seconds.iter().find(|(each, _)| *each == kind).expect("every kind ran");
        seconds.iter().map(|seconds| self.size as f64 / MIB as f64 / seconds).collect()
    }

    fn percent(&self) -> f64 {
        median(&self.rates(Kind::Session)) / median(&self.rates(Kind::RawFile)) * 100.0
    }

    fn met(&self) -> bool {
        self.percent() >= TARGET_PERCENT
    }

    fn report(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{} bytes, 64 KiB reads and writes, {} rounds, each round in the order of the rows. \
             The sending side times each run from the TCP connect to the receiver's answer.\n",
            grouped(self.size),
            self.rounds
        );
        let rounds: String = (1..=self.rounds).map(|round| format!(" Round {round} |")).collect();
        let _ = writeln!(out, "| Transfer |{rounds} Median |");
        let _ = writeln!(out, "|---|{}---|", "---|".repeat(self.rounds));
        for kind in Kind::ALL {
            let rates = self.rates(kind);
            let cells: String = rates.iter().map(|rate| format!(" {} MiB/s |", grouped(rate.round() as u64))).collect();
            let _ = writeln!(out, "| {} |{cells} {} MiB/s |", kind.label(), grouped(median(&rates).round() as u64));
        }
        let _ = writeln!(
            out,
            "\nSession against raw TCP file to file, medians: {:.1}%, target at least {TARGET_PERCENT:.0}%: {}.",
            self.percent(),
            if self.met() { "met" } else { "missed" }
        );
        let _ = writeln!(
            out,
            "Every copy matched the source's SHA-256, {}.",
            hex(&self.source_hash)
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn commands_parse_with_their_defaults() {
        assert_eq!(parse(&[]), Ok(Command::Loopback { size: 1024 * MIB, rounds: 5, seconds: 600 }));
        assert_eq!(
            parse(&args("loopback --size-mib 8 --rounds 1 --seconds 30")),
            Ok(Command::Loopback { size: 8 * MIB, rounds: 1, seconds: 30 })
        );
        assert_eq!(
            parse(&args("serve --bind 192.168.1.5:47000 --dir /x")),
            Ok(Command::Serve {
                bind: "192.168.1.5:47000".parse().unwrap(),
                dir: "/x".into(),
                seconds: 600,
                cap: 1024 * MIB,
            })
        );
        assert_eq!(
            parse(&args("send --to 192.168.1.5:47000")),
            Ok(Command::Send { to: "192.168.1.5:47000".parse().unwrap(), size: 1024 * MIB, rounds: 5, seconds: 900 })
        );
    }

    #[test]
    fn bad_commands_are_refused() {
        for line in [
            "serve --dir /x",
            "serve --bind 192.168.1.5:0 --dir /x",
            "serve --bind 0.0.0.0:47000",
            "send",
            "send --to 10.0.0.1:65535",
            "loopback --to 10.0.0.1:47000",
            "loopback --rounds 0",
            "loopback --size-mib",
            "loopback --size-mib x",
            "upload",
        ] {
            assert!(parse(&args(line)).is_err(), "{line}");
        }
    }

    #[test]
    fn the_pattern_is_repeatable_and_not_flat() {
        let (mut first, mut second) = (vec![0u8; 1003], vec![0u8; 1003]);
        fill_pattern(&mut 7, &mut first);
        fill_pattern(&mut 7, &mut second);
        assert_eq!(first, second);
        assert!(first.iter().filter(|byte| **byte == 0).count() < 20);
    }

    #[test]
    fn medians_and_groups() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        assert_eq!(grouped(7), "7");
        assert_eq!(grouped(1234), "1,234");
        assert_eq!(grouped(1_073_741_824), "1,073,741,824");
    }

    /// Runs the whole bench on a few MiB, so every path, the hashes included, is checked.
    #[test]
    fn a_small_loopback_run_checks_every_copy() {
        let scratch = Scratch::new().unwrap();
        let size = 3 * MIB + 123;
        let results = loopback(&scratch, size, 2).expect("loopback");
        for kind in Kind::ALL {
            assert_eq!(results.rates(kind).len(), 2);
        }
        let report = results.report();
        assert!(report.contains("| Transfer | Round 1 | Round 2 | Median |"), "{report}");
        assert!(report.contains("3,145,851 bytes"), "{report}");
        let received = scratch.path.join("received");
        assert_eq!(fs::read_dir(&received).unwrap().count(), 0, "a copy was left behind");
    }

    #[test]
    fn serve_takes_a_size_cap_and_the_machines_own_address() {
        assert_eq!(
            parse(&args("serve --bind 192.168.1.5:47000 --dir /x --size-mib 8")),
            Ok(Command::Serve {
                bind: "192.168.1.5:47000".parse().unwrap(),
                dir: "/x".into(),
                seconds: 600,
                cap: 8 * MIB,
            })
        );
        for line in [
            "serve --bind 0.0.0.0:47000 --dir /x",
            "serve --bind [::]:47000 --dir /x",
            "serve --bind 192.168.1.5:47000 --dir /x --size-mib 2049",
            "send --to 192.168.1.5:47000 --size-mib 2049",
        ] {
            assert!(parse(&args(line)).is_err(), "{line}");
        }
    }

    #[test]
    fn serve_takes_no_more_than_its_cap_and_its_free_space() {
        let cap = 8 * MIB;
        let room = cap + osprey_core::receive::FREE_SPACE_MARGIN;
        assert!(raw_size_ok(cap, cap, room).is_ok());
        assert!(raw_size_ok(cap + 1, cap, u64::MAX).is_err(), "over the cap");
        assert!(raw_size_ok(cap, cap, room - 1).is_err(), "no room");
        assert!(raw_size_ok(u64::MAX, u64::MAX, u64::MAX).is_err(), "no overflow");
        let file = |kind: &str| Item {
            id: "1".into(),
            kind: kind.into(),
            path: Some("a".into()),
            size: Some(1),
            content: None,
            preview: None,
            mtime: None,
        };
        assert!(ask_ok(&[file("file")], cap, cap));
        assert!(!ask_ok(&[file("file")], cap + 1, cap), "over the cap");
        assert!(!ask_ok(&[file("dir")], 0, cap), "a folder");
        assert!(!ask_ok(&[file("file"), file("file")], 2, cap), "two items");
        assert!(!ask_ok(&[], 0, cap));
        let nested = Item { path: Some("Trip/a.jpg".into()), ..file("file") };
        assert!(!ask_ok(&[nested], 1, cap), "a file inside a folder");
    }

    #[test]
    fn what_arrived_goes_whole_and_the_folder_stays() {
        let scratch = Scratch::tagged("-cleanup").unwrap();
        let dir = scratch.path.join("in");
        fs::create_dir_all(dir.join("Trip/day 1")).unwrap();
        fs::write(dir.join("Trip/day 1/a.jpg"), b"a").unwrap();
        fs::write(dir.join("one.bin"), b"b").unwrap();
        let outside = scratch.path.join("keep.txt");
        fs::write(&outside, b"c").unwrap();
        let files = [dir.join("Trip/day 1/a.jpg"), dir.join("one.bin"), outside.clone(), dir.clone()];
        assert_eq!(top_level(&dir, &files[0]), Some(dir.join("Trip")));
        assert_eq!(top_level(&dir, &files[2]), None, "outside the folder");
        assert_eq!(top_level(&dir, &dir), None, "never the folder itself");
        assert_eq!(top_level(&dir, &dir.join("../keep.txt")), None, "no way out");
        remove_received(&dir, &files);
        assert!(dir.is_dir(), "the folder stays");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "everything that arrived went");
        assert!(outside.exists(), "nothing outside it is touched");
    }

    #[test]
    fn a_wrong_copy_is_reported() {
        let verdicts = Verdicts::default();
        verdicts.put(Err("the session ended failed".to_owned()));
        assert_eq!(verdicts.take(Duration::from_millis(1)), Err("the session ended failed".to_owned()));
        assert_eq!(verdicts.take(Duration::from_millis(1)), Err("no copy arrived".to_owned()));
    }
}
