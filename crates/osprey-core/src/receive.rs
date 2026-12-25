//! The file receiver (docs/protocol.md sections 6 and 7, FR-10, FR-11).
//!
//! This module owns the disk and the received text, not the socket. US-011 reads frames and
//! calls it:
//!
//! 1. `Plan::new` when an Ask arrives. It writes nothing, and its `Refusal` gives the
//!    `AskResponse` reason.
//! 2. `Plan::begin` after the accept. It creates the hidden temp folder.
//! 3. `Receiver::file_start` and `Receiver::chunk` for each frame. `wants_data` says which
//!    kind of frame comes next, because the bytes do not.
//! 4. `Receiver::complete` when `Complete` arrives. Only an `Ok` may become `Ack` `ok`.
//!
//! Any error aborts the transfer and removes the temp folder at once. Dropping a
//! `Receiver` does the same, so a lost connection needs no extra call.
//!
//! The temp folder sits in the destination root, so a move is a rename on one volume. The
//! tree is built there and only top-level entries move. An incoming `Photos` next to an
//! existing `Photos` becomes `Photos (2)`, so a transfer never walks into, or merges with,
//! a folder it did not create.
//!
//! The root itself is trusted, because the user chose it and it may be a symlink. std has
//! no `openat`, so these checks stop a link that is already there, not one a local program
//! swaps in between a check and the call after it.
//!
//! Every file and folder is marked as received (FR-21) right after it is created in the temp
//! folder, so nothing reaches the destination unmarked and no later step can forget one. A
//! volume that refuses the mark fails the transfer, because a file that could run with no
//! system check is worse than one that did not arrive.
//!
//! Free space is reserved per receive root from `Plan::new` until the receive ends in any way,
//! because up to 16 sessions plan Asks at once and each would otherwise see the whole free
//! space as its own. See `Reservation`.
//!
//! `text` and `url` items never touch the disk. A text is held in memory and checked once
//! it is whole, as frames can cut a character in two, and a transfer of only these needs
//! neither a destination nor a temp folder.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver as Inbox, SyncSender};
use std::sync::{Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use ring::rand::{SecureRandom, SystemRandom};

use crate::paths::{EntryKind, PathError, PathGuard, numbered};
use crate::send::{self, Progress};
use crate::volume;
use crate::png::{self, PngError};
use crate::wire::{self, Item, RejectReason};

/// Free space kept beyond the transfer itself, 64 MiB (docs/protocol.md section 5.5).
pub const FREE_SPACE_MARGIN: u64 = 64 * 1024 * 1024;

/// Bytes the current user can write on the volume that holds `path`, as `Plan::new` reads them
/// for an Ask. For tools that write outside a session, such as `osprey-bench`.
pub fn free_space(path: &Path) -> io::Result<u64> {
    volume::free_bytes(path)
}

const TEMP_PREFIX: &str = ".osprey-receive-";

/// A received file of at least this size is synced to the disk. Files this large fill the
/// socket buffers quickly, so few of their syncs can sit in front of a `Cancel`.
const SYNC_MIN_SIZE: u64 = 1024 * 1024;

/// A file of at least this size is written on a thread of its own, so the session thread
/// decrypts the next frame while the disk takes this one. Smaller files write in place, so
/// many small files start no threads.
const WRITER_MIN_SIZE: u64 = SYNC_MIN_SIZE;

/// Frames waiting for a file's writer thread. A full queue holds the session thread back, so
/// a slow disk slows the sender instead of filling memory.
const WRITER_QUEUE: usize = 4;

/// Threads that close the marks of received files, started with the first mark that comes
/// back open, which only Windows does. There the close of a written `Zone.Identifier` waits
/// for the system's check of the file, about 0.6 ms of the 0.75 ms a small file took in the
/// session's only read loop, so a `Cancel` waited behind every small file already in flight.
/// Four closers kept up with that loop on the PC; one fell behind by half.
const MARK_CLOSERS: usize = 4;

/// Marks waiting for each closer. A full queue holds the session thread back.
const MARK_QUEUE: usize = 256;

/// A closer only drops what it is given.
const MARK_CLOSER_STACK: usize = 64 * 1024;

/// Why an Ask cannot go ahead. Displaying one never echoes a sender's text.
#[derive(Debug)]
pub enum Refusal {
    /// An item breaks a rule the receiver depends on.
    InvalidItem(&'static str),
    /// An item's path failed the path guard.
    InvalidPath(PathError),
    /// Free space is below the total size plus `FREE_SPACE_MARGIN`.
    InsufficientStorage { free: u64, total: u64 },
    /// Free space could not be measured, for example because the folder is missing.
    Volume(io::Error),
    /// The image would hold more than `MAX_IMAGES_HELD` across the receives running now.
    ImagesHeld,
}

impl Refusal {
    /// The `AskResponse` reason. A `Volume` failure has none, because the sender's Ask was
    /// not at fault, so the session sends `Cancel` with reason `error` instead.
    pub fn reason(&self) -> Option<RejectReason> {
        match self {
            Refusal::InvalidItem(_) | Refusal::InvalidPath(_) => Some(RejectReason::InvalidAsk),
            Refusal::InsufficientStorage { .. } => Some(RejectReason::InsufficientStorage),
            Refusal::Volume(_) => None,
            Refusal::ImagesHeld => Some(RejectReason::Busy),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::InvalidItem(rule) => write!(f, "invalid item: {rule}"),
            Refusal::InvalidPath(err) => write!(f, "invalid item: {err}"),
            Refusal::InsufficientStorage { free, total } => {
                write!(f, "{free} bytes free for a transfer of {total} bytes")
            }
            Refusal::Volume(err) => write!(f, "could not measure free space: {err}"),
            Refusal::ImagesHeld => write!(f, "too many images are being received at once"),
        }
    }
}

impl std::error::Error for Refusal {}

/// Why a transfer aborted. Every one of these leaves the temp folder removed.
#[derive(Debug)]
pub enum ReceiveError {
    /// `FileStart` named an id absent from the Ask.
    UndeclaredItem,
    /// `FileStart` named a declared item that carries no data.
    NotAFile,
    /// `FileStart` was repeated or came out of the declared order.
    OutOfOrder,
    /// `FileStart.size` differs from the size declared in the Ask.
    SizeMismatch,
    /// A data frame goes past the size declared for its item.
    Overrun,
    /// A data frame arrived with no item open, including after an item was full.
    NoOpenItem,
    /// The next `FileStart` or `Complete` arrived before the open item was full.
    ShortItem,
    /// `Complete` arrived before every declared file started.
    MissingItem,
    /// A symlink or junction sits on the way to a file.
    LinkOnPath,
    /// A declared modification time is out of the range this platform can represent.
    BadMtime,
    /// A text is not valid UTF-8.
    NotUtf8,
    /// A text does not start with the preview the person saw in the Ask.
    PreviewMismatch,
    /// An image fails `png::check`.
    BadImage(PngError),
    /// The disk refused an operation.
    Io(io::Error),
    /// This transfer has already aborted.
    Aborted,
    /// Delivery failed, and some entries could not be moved back out of the destination.
    PartialRollback { cause: Box<ReceiveError>, left_behind: usize },
}

impl fmt::Display for ReceiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReceiveError::UndeclaredItem => write!(f, "data for an item absent from the Ask"),
            ReceiveError::NotAFile => write!(f, "data for an item that carries no data"),
            ReceiveError::OutOfOrder => write!(f, "item repeated or out of order"),
            ReceiveError::SizeMismatch => write!(f, "item size differs from the Ask"),
            ReceiveError::Overrun => write!(f, "data beyond the item's declared size"),
            ReceiveError::NoOpenItem => write!(f, "data with no item open"),
            ReceiveError::ShortItem => write!(f, "item ended before its declared size"),
            ReceiveError::MissingItem => write!(f, "a declared item has not been received"),
            ReceiveError::LinkOnPath => write!(f, "a link sits on the way to a destination"),
            ReceiveError::BadMtime => write!(f, "modification time out of range"),
            ReceiveError::NotUtf8 => write!(f, "the text is not valid UTF-8"),
            ReceiveError::PreviewMismatch => write!(f, "the text differs from its preview"),
            ReceiveError::BadImage(err) => write!(f, "{err}"),
            ReceiveError::Io(err) => write!(f, "disk operation failed: {err}"),
            ReceiveError::Aborted => write!(f, "the transfer has already aborted"),
            ReceiveError::PartialRollback { cause, left_behind } => {
                write!(f, "{cause}, and {left_behind} entries stayed in the destination")
            }
        }
    }
}

impl std::error::Error for ReceiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReceiveError::Io(err) => Some(err),
            ReceiveError::PartialRollback { cause, .. } => Some(cause),
            _ => None,
        }
    }
}

impl From<io::Error> for ReceiveError {
    fn from(err: io::Error) -> Self {
        ReceiveError::Io(err)
    }
}

/// What an `Entry` stands for.
enum Content {
    Dir,
    /// `name` is the last part of the path the sender gave, which `Receiver::progress` shows
    /// as the sender's own progress does.
    File { name: String },
    Text { preview: String },
    Image,
}

/// One `file`, `dir`, `text` or `image` item. In Ask order, which is the order data must come
/// in.
struct Entry {
    /// Where the guard put it. Empty for a text or an image, which have no path.
    relative: PathBuf,
    content: Content,
    size: u64,
    mtime: Option<i64>,
}

/// The path the guard assigns to a `file` or `dir` item.
fn guarded(guard: &mut PathGuard, item: &Item, kind: EntryKind) -> Result<PathBuf, Refusal> {
    let path = item.path.as_deref().ok_or(Refusal::InvalidItem("an item has no path"))?;
    Ok(guard.resolve(path, kind).map_err(Refusal::InvalidPath)?.relative)
}

/// An Ask the receiver can take. Holds no disk state, so declining needs no cleanup.
pub struct Plan {
    root: PathBuf,
    entries: Vec<Entry>,
    /// Every id in the Ask. `None` marks an item that takes no data.
    ids: HashMap<String, Option<usize>>,
    urls: Vec<String>,
    total_size: u64,
    /// The space this Ask holds until the receive ends. None when it writes no file.
    reservation: Option<Reservation>,
    /// The memory this Ask's image holds until the receive ends.
    image_hold: Option<ImageHold>,
}

impl Plan {
    /// Checks an Ask against the disk at `root`. An Ask of only `text` and `url` items, or of
    /// an image, writes nothing, so it does not look at the disk. An image takes its place in
    /// memory here instead, against `MAX_IMAGES_HELD`.
    pub fn new(
        root: impl Into<PathBuf>,
        items: &[Item],
        total_size: u64,
    ) -> Result<Plan, Refusal> {
        let mut plan = Plan::from_items(volume::receive_root(root.into()), items, total_size)?;
        if plan.writes_files() {
            plan.reservation = Some(Reservation::take(&plan.root, total_size)?);
        }
        let image = plan.entries.iter().filter(|entry| matches!(entry.content, Content::Image));
        let image_size = image.map(|entry| entry.size).sum();
        if image_size > 0 {
            plan.image_hold = Some(ImageHold::take(image_size)?);
        }
        Ok(plan)
    }

    fn from_items(root: PathBuf, items: &[Item], total_size: u64) -> Result<Plan, Refusal> {
        let mut guard = PathGuard::new(&root);
        let mut entries = Vec::new();
        let mut ids = HashMap::with_capacity(items.len());
        let mut urls = Vec::new();
        let mut sum = 0u64;

        for item in items {
            let entry = match item.kind.as_str() {
                "file" => {
                    let relative = guarded(&mut guard, item, EntryKind::File)?;
                    // The guard accepted the path, so it is there.
                    let path = item.path.as_deref().unwrap_or_default();
                    let name = path.rsplit('/').next().unwrap_or_default().to_owned();
                    Some((Content::File { name }, relative))
                }
                "dir" => Some((Content::Dir, guarded(&mut guard, item, EntryKind::Dir)?)),
                "text" => {
                    let preview = item.preview.clone();
                    let preview = preview.ok_or(Refusal::InvalidItem("a text item has no preview"))?;
                    Some((Content::Text { preview }, PathBuf::new()))
                }
                "image" => Some((Content::Image, PathBuf::new())),
                "url" => {
                    let url = item.content.clone();
                    urls.push(url.ok_or(Refusal::InvalidItem("a url item has no content"))?);
                    None
                }
                _ => return Err(Refusal::InvalidItem("unknown kind")),
            };
            let size = match item.kind.as_str() {
                "file" | "text" | "image" => {
                    item.size.ok_or(Refusal::InvalidItem("an item has no size"))?
                }
                _ => 0,
            };
            sum = sum.checked_add(size).ok_or(Refusal::InvalidItem("total_size overflows"))?;

            let slot = entry.map(|(content, relative)| {
                entries.push(Entry { relative, content, size, mtime: item.mtime });
                entries.len() - 1
            });
            if ids.insert(item.id.clone(), slot).is_some() {
                return Err(Refusal::InvalidItem("an item id is repeated"));
            }
        }
        if sum != total_size {
            return Err(Refusal::InvalidItem("total_size does not match the items"));
        }
        Ok(Plan { root, entries, ids, urls, total_size, reservation: None, image_hold: None })
    }

    fn writes_files(&self) -> bool {
        self.entries.iter().any(|entry| !matches!(entry.content, Content::Text { .. } | Content::Image))
    }

    /// Creates the temp folder and its empty folders, after the user accepts. A transfer that
    /// writes no file has no temp folder. Starts the clock for `Receiver::progress`, so the
    /// wait for the user does not count against the rate.
    pub fn begin(self) -> Result<Receiver, ReceiveError> {
        let writes_files = self.writes_files();
        let temp = self.root.join(temp_name()?);
        // Registered before it exists, so no sweep can take it.
        let live = writes_files.then(|| LiveTemp::register(&self.root, &temp));
        if writes_files {
            volume::create_private_folder(&temp)?;
            // Not removed on a failure here: what sits at that name may not be ours.
            check_own_folder(&temp)?;
        }
        // From here on, Drop removes the folder, whichever step fails.
        let receiver = Receiver {
            root: self.root,
            temp,
            entries: self.entries,
            ids: self.ids,
            texts: Vec::new(),
            image: None,
            urls: self.urls,
            next: 0,
            open: None,
            aborted: false,
            bytes_done: 0,
            bytes_total: self.total_size,
            started: Instant::now(),
            marks: Closer::new(),
            _live: live,
            _reservation: self.reservation,
            _image_hold: self.image_hold,
        };
        if writes_files {
            volume::hide_folder(&receiver.temp)?;
            for entry in &receiver.entries {
                if matches!(entry.content, Content::Dir) {
                    make_folders(&receiver.temp, &entry.relative)?;
                }
            }
        }
        Ok(receiver)
    }
}

/// What a sweep knows: the receive roots this process has swept, and the names of the temp
/// folders of its receives still running, which a sweep must leave. Names, not paths: one
/// folder can be reached through paths that differ (case, a junction, a mapped drive), and a
/// temp folder's 128 random bits already make its name unique.
struct Sweeps {
    swept: BTreeMap<PathBuf, Instant>,
    live: BTreeSet<OsString>,
}

static SWEEPS: Mutex<Sweeps> = Mutex::new(Sweeps { swept: BTreeMap::new(), live: BTreeSet::new() });

/// A leftover must be this old, by its folder's own time, before a sweep takes it. One account
/// can run the app on two PCs that share a redirected Downloads folder, and then a temp folder
/// this process does not know can still be another PC's running receive. A receive of over a
/// day is past every limit: the session ends after 30 s without a frame.
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// A root is swept again on a receive at most this often, so an app that runs for weeks still
/// takes the leftovers that grew old meanwhile.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// A running receive's temp folder, known to sweeps by name until this drops.
struct LiveTemp(OsString);

impl LiveTemp {
    /// Sweeps `root` first, the first time this process receives there, so the folders a crash
    /// or a power cut left behind go before the next receive adds its own. Only where listing
    /// the folder raises no dialog: see `volume::LISTING_IS_SILENT`.
    fn register(root: &Path, temp: &Path) -> LiveTemp {
        let name = temp.file_name().unwrap_or_default().to_os_string();
        let leftovers = {
            let mut sweeps = SWEEPS.lock().unwrap_or_else(PoisonError::into_inner);
            sweeps.live.insert(name.clone());
            let now = Instant::now();
            let due = sweeps
                .swept
                .get(root)
                .is_none_or(|last| now.saturating_duration_since(*last) >= SWEEP_EVERY);
            if due && volume::LISTING_IS_SILENT {
                sweeps.swept.insert(root.to_path_buf(), now);
                leftovers(root, &sweeps.live, SystemTime::now())
            } else {
                Vec::new()
            }
        };
        if !leftovers.is_empty() {
            remove_leftovers(leftovers);
        }
        LiveTemp(name)
    }
}

impl Drop for LiveTemp {
    fn drop(&mut self) {
        SWEEPS.lock().unwrap_or_else(PoisonError::into_inner).live.remove(&self.0);
    }
}

/// True for a name `temp_name` makes: the prefix and 32 lowercase hex digits.
fn is_temp_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix(TEMP_PREFIX))
        .is_some_and(|rest| {
            rest.len() == 32 && rest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// The temp folders a receive left in `root` when it never ended: a crash, a power cut, a
/// killed process. Only real folders with a temp folder's name that this account owns, never
/// a link, and none in `live`. One copy of the app runs per account (the instance mutex on
/// Windows), so a folder this process does not know is no running receive's.
fn leftovers(root: &Path, live: &BTreeSet<OsString>, now: SystemTime) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !is_temp_name(&name) || live.contains(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if volume::is_link(&metadata) || !metadata.is_dir() {
            continue;
        }
        let old = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= LEFTOVER_AGE);
        if !old {
            continue;
        }
        if volume::owned_by_me(&path, &metadata).unwrap_or(false) {
            found.push(path);
        }
    }
    found
}

/// Removes `leftovers` on a thread of its own, so a large crashed tree does not hold the receive
/// that found it, which a person has just accepted. In place if no thread starts. Best effort:
/// whatever fails stays. `remove_dir_all` removes a link inside, never what it points at.
fn remove_leftovers(leftovers: Vec<PathBuf>) {
    let remove = |leftovers: Vec<PathBuf>| {
        for leftover in leftovers {
            let _ = fs::remove_dir_all(&leftover);
        }
    };
    let (handed, kept) = mpsc::channel();
    let spawned = thread::Builder::new().name("osprey-sweep".to_owned()).stack_size(MARK_CLOSER_STACK).spawn(
        move || {
            if let Ok(leftovers) = kept.recv() {
                remove(leftovers);
            }
        },
    );
    if spawned.is_ok() {
        let _ = handed.send(leftovers);
    } else {
        remove(leftovers);
    }
}

/// Bytes that Asks still in flight hold, per receive root.
static RESERVED: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

/// The space one Ask holds on its receive root, from `Plan::new` until the `Plan` or its
/// `Receiver` goes: declined, refused, timed out, cancelled, failed, completed or dropped.
///
/// Each Ask is checked against the free space less what the others hold, so concurrent
/// sessions cannot each promise the same free bytes. It holds the whole `total_size` until
/// the end, so the bytes a running receive has written count twice, on the disk and here. That
/// errs on the side of refusing. The margin is not reserved, so it is kept once per root, not
/// once per Ask.
///
/// The key is the root, not the volume, so two roots on one volume do not see each other.
/// A person picks one receive folder, so concurrent Asks share it.
struct Reservation {
    root: PathBuf,
    bytes: u64,
}

impl Reservation {
    fn take(root: &Path, total: u64) -> Result<Reservation, Refusal> {
        // Held across the reading, so two sessions cannot both pass on one measure.
        let mut reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
        let free = volume::free_bytes(root).map_err(Refusal::Volume)?;
        let held = reserved.get(root).copied().unwrap_or(0);
        check_free_space(free.saturating_sub(held), total)?;
        let entry = reserved.entry(root.to_path_buf()).or_insert(0);
        *entry = entry.saturating_add(total);
        Ok(Reservation { root: root.to_path_buf(), bytes: total })
    }

    /// What every Ask on `root` holds now. For tests.
    #[cfg(test)]
    fn held(root: &Path) -> u64 {
        let reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
        reserved.get(&volume::receive_root(root.to_path_buf())).copied().unwrap_or(0)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut reserved = RESERVED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = reserved.get_mut(&self.root) {
            *held = held.saturating_sub(self.bytes);
            if *held == 0 {
                reserved.remove(&self.root);
            }
        }
    }
}

/// Most image bytes the receives running at once may hold in memory: two at
/// `wire::MAX_IMAGE_SIZE` (docs/protocol.md section 9). Up to 16 sessions run, and each could
/// otherwise hold one.
pub const MAX_IMAGES_HELD: u64 = 2 * wire::MAX_IMAGE_SIZE;

/// Image bytes every running receive holds or will hold, process-wide, as `RESERVED` is.
static IMAGES_HELD: Mutex<u64> = Mutex::new(0);

/// The memory one Ask's image holds, from the Ask until the receive ends.
struct ImageHold {
    bytes: u64,
}

impl ImageHold {
    fn take(bytes: u64) -> Result<ImageHold, Refusal> {
        if hold(&IMAGES_HELD, MAX_IMAGES_HELD, bytes) {
            Ok(ImageHold { bytes })
        } else {
            Err(Refusal::ImagesHeld)
        }
    }
}

impl Drop for ImageHold {
    fn drop(&mut self) {
        let mut held = IMAGES_HELD.lock().unwrap_or_else(PoisonError::into_inner);
        *held = held.saturating_sub(self.bytes);
    }
}

/// Adds `bytes` to `held` unless that goes over `limit`.
fn hold(held: &Mutex<u64>, limit: u64, bytes: u64) -> bool {
    let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
    match held.checked_add(bytes) {
        Some(total) if total <= limit => {
            *held = total;
            true
        }
        _ => false,
    }
}

fn check_free_space(free: u64, total: u64) -> Result<(), Refusal> {
    match total.checked_add(FREE_SPACE_MARGIN) {
        Some(needed) if free >= needed => Ok(()),
        _ => Err(Refusal::InsufficientStorage { free, total }),
    }
}

/// A random name, because a sender who could predict it could declare an item at that
/// path. That rules out the transfer id.
fn temp_name() -> io::Result<String> {
    let mut random = [0u8; 16];
    SystemRandom::new().fill(&mut random).map_err(|_| io::Error::other("no system randomness"))?;
    let mut name = String::from(TEMP_PREFIX);
    for byte in random {
        name.push_str(&format!("{byte:02x}"));
    }
    Ok(name)
}

/// Checks that the temp folder just created is still a folder of its own, not a link that
/// another account put in its place, before anything is written into it.
fn check_own_folder(path: &Path) -> Result<(), ReceiveError> {
    let metadata = fs::symlink_metadata(path)?;
    if volume::is_link(&metadata) {
        return Err(ReceiveError::LinkOnPath);
    }
    if !metadata.is_dir() {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    Ok(())
}

/// Creates each folder of `relative` under `base`, refusing to pass through a link.
fn make_folders(base: &Path, relative: &Path) -> Result<(), ReceiveError> {
    let mut path = base.to_path_buf();
    for part in relative {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if volume::is_link(&metadata) => return Err(ReceiveError::LinkOnPath),
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(io::Error::from(io::ErrorKind::AlreadyExists).into()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&path)?;
                volume::mark_received(&path)?;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn system_time(unix_seconds: i64) -> Option<SystemTime> {
    let offset = Duration::from_secs(unix_seconds.unsigned_abs());
    if unix_seconds >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(offset)
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(offset)
    }
}

/// The name to try on attempt `attempt`, counting from 1.
fn candidate(name: &str, attempt: u64) -> String {
    if attempt == 1 { name.to_owned() } else { numbered(name, attempt) }
}

/// Moves a finished file into `root` without replacing anything.
///
/// `rename` replaces its target, so `create_new` claims the name first. It is atomic, and
/// it sees a dangling symlink as taken, which `exists` would not. The rename then replaces
/// that empty file, so the name never shows partial data.
fn place_file(source: &Path, root: &Path, name: &str) -> Result<PathBuf, ReceiveError> {
    let mut attempt = 1;
    let target = loop {
        let target = root.join(candidate(name, attempt));
        match OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(_) => break target,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
            // Whatever error a platform gives for a name a folder holds, the name is taken.
            Err(_) if fs::symlink_metadata(&target).is_ok() => attempt += 1,
            Err(err) => return Err(err.into()),
        }
    };
    if let Err(err) = fs::rename(source, &target) {
        // Best effort. The rename's error is the one worth reporting.
        let _ = fs::remove_file(&target);
        return Err(err.into());
    }
    Ok(target)
}

/// Moves a finished folder into `root` without replacing anything.
///
/// No placeholder here, since Windows cannot rename onto a folder. A rename onto anything
/// that appears after the check fails, or at worst replaces an empty folder.
fn place_folder(source: &Path, root: &Path, name: &str) -> Result<PathBuf, ReceiveError> {
    let mut attempt = 1;
    let target = loop {
        let target = root.join(candidate(name, attempt));
        match fs::symlink_metadata(&target) {
            Ok(_) => attempt += 1,
            Err(err) if err.kind() == io::ErrorKind::NotFound => break target,
            Err(err) => return Err(err.into()),
        }
    };
    fs::rename(source, &target)?;
    Ok(target)
}

/// Moves entries back, newest first, and returns how many stayed in the destination.
///
/// They move rather than get deleted, so nothing here can remove what it did not place.
fn undo(moved: &[(PathBuf, PathBuf)]) -> usize {
    moved.iter().rev().filter(|(source, target)| fs::rename(target, source).is_err()).count()
}

/// Where the open item's bytes go.
enum Sink {
    File(File),
    Writer(FileWriter),
    Text { bytes: Vec<u8>, preview: String },
    Image(Vec<u8>),
}

/// One data frame, lent or handed over. A handed-over buffer goes to a writer thread as it
/// is, and a recycled one takes its place.
enum Frame<'a> {
    Lent(&'a [u8]),
    Given(&'a mut Vec<u8>),
}

impl Frame<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Frame::Lent(bytes) => bytes,
            Frame::Given(buffer) => buffer,
        }
    }
}

/// Writes one file on its own thread. The first write error stops the thread, and the next
/// `write` or `finish` returns it. Dropping it closes the file before it returns, which a
/// removal of the temp folder needs on Windows.
struct FileWriter {
    frames: Option<SyncSender<Vec<u8>>>,
    /// Buffers the thread has written, for the next frames.
    spare: Inbox<Vec<u8>>,
    thread: Option<JoinHandle<io::Result<File>>>,
}

impl FileWriter {
    fn start(mut file: File) -> io::Result<FileWriter> {
        let (frames, inbox) = mpsc::sync_channel::<Vec<u8>>(WRITER_QUEUE);
        let (give_back, spare) = mpsc::channel();
        let thread = thread::Builder::new().name("osprey-file-writer".to_owned()).spawn(move || {
            for frame in inbox {
                file.write_all(&frame)?;
                // The receiving side may be gone already, and then the buffer just goes.
                let _ = give_back.send(frame);
            }
            Ok(file)
        })?;
        Ok(FileWriter { frames: Some(frames), spare, thread: Some(thread) })
    }

    fn write(&mut self, frame: Frame<'_>) -> io::Result<()> {
        let recycled = self.spare.try_recv().unwrap_or_default();
        let buffer = match frame {
            Frame::Given(buffer) => mem::replace(buffer, recycled),
            Frame::Lent(bytes) => {
                let mut buffer = recycled;
                buffer.clear();
                buffer.extend_from_slice(bytes);
                buffer
            }
        };
        let sent = match &self.frames {
            Some(frames) => frames.send(buffer).is_ok(),
            None => false,
        };
        if sent {
            return Ok(());
        }
        // The thread stopped, which only a write error does.
        match self.finish() {
            Ok(_) => Err(io::Error::other("the file writer stopped")),
            Err(err) => Err(err),
        }
    }

    /// Waits for every frame to reach the file, and hands the file back.
    fn finish(&mut self) -> io::Result<File> {
        self.frames = None;
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err(io::Error::other("the file writer panicked")),
            None => Err(io::Error::other("the file writer already finished")),
        }
    }
}

impl Drop for FileWriter {
    fn drop(&mut self) {
        self.frames = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Closes what it is given on threads of its own, so the caller does not wait for the close.
/// `finish` and dropping it wait until everything given is closed, which a move out of the
/// temp folder and its removal both need. If no thread starts, a close happens in place.
struct Closer<T: Send + 'static> {
    queues: Vec<SyncSender<T>>,
    threads: Vec<JoinHandle<()>>,
    started: bool,
    next: usize,
}

impl<T: Send + 'static> Closer<T> {
    fn new() -> Closer<T> {
        Closer { queues: Vec::new(), threads: Vec::new(), started: false, next: 0 }
    }

    fn close(&mut self, handle: T) {
        if !self.started {
            self.started = true;
            self.start();
        }
        let Some(queue) = self.queues.get(self.next % self.queues.len().max(1)) else {
            drop(handle);
            return;
        };
        self.next = self.next.wrapping_add(1);
        // A closer only stops when its queue closes, so a refused send cannot happen; if it
        // did, the handle comes back in the error and closes here.
        if let Err(mpsc::SendError(handle)) = queue.send(handle) {
            drop(handle);
        }
    }

    fn start(&mut self) {
        for _ in 0..MARK_CLOSERS {
            let (queue, inbox) = mpsc::sync_channel::<T>(MARK_QUEUE);
            let spawned = thread::Builder::new()
                .name("osprey-mark-closer".to_owned())
                .stack_size(MARK_CLOSER_STACK)
                .spawn(move || inbox.into_iter().for_each(drop));
            match spawned {
                Ok(thread) => {
                    self.queues.push(queue);
                    self.threads.push(thread);
                }
                Err(_) => break,
            }
        }
    }

    /// Returns once everything given so far is closed.
    fn finish(&mut self) {
        self.queues.clear();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        self.started = false;
    }
}

impl<T: Send + 'static> Drop for Closer<T> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// The item currently receiving data.
struct OpenItem {
    sink: Sink,
    index: usize,
    remaining: u64,
}

/// What a finished transfer brought. Nothing here is acted on: a URL is never opened.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Delivered {
    /// The final path of every file, in Ask order.
    pub files: Vec<PathBuf>,
    /// Every text, in Ask order. These were never written to the disk.
    pub texts: Vec<String>,
    /// Every link, in Ask order.
    pub urls: Vec<String>,
    /// The PNG bytes of an image, which passed `png::check`. Never written to the disk, and
    /// never decoded here.
    pub image: Option<Vec<u8>>,
}

/// One accepted transfer in progress.
pub struct Receiver {
    root: PathBuf,
    temp: PathBuf,
    entries: Vec<Entry>,
    ids: HashMap<String, Option<usize>>,
    texts: Vec<String>,
    image: Option<Vec<u8>>,
    urls: Vec<String>,
    /// The first entry no `FileStart` has reached yet.
    next: usize,
    open: Option<OpenItem>,
    aborted: bool,
    /// Data bytes taken so far, of `bytes_total`, the Ask's `total_size`.
    bytes_done: u64,
    bytes_total: u64,
    started: Instant,
    /// Closes the marks of files started, before anything moves or the temp folder goes.
    marks: Closer<File>,
    /// Keeps sweeps off the temp folder. A field, so it lets go after `Drop` removed it.
    _live: Option<LiveTemp>,
    /// Held until the receiver goes, whether it completed, aborted or was dropped.
    _reservation: Option<Reservation>,
    /// The same for the memory of an image.
    _image_hold: Option<ImageHold>,
}

impl Receiver {
    /// True while the open item needs data frames. When false, the next frame is a control
    /// frame.
    pub fn wants_data(&self) -> bool {
        self.open.is_some()
    }

    /// Handles `FileStart`.
    pub fn file_start(&mut self, item_id: &str, size: u64) -> Result<(), ReceiveError> {
        let result = self.start_item(item_id, size);
        self.abort_on_error(result)
    }

    /// Handles one data frame. A frame past the declared size writes none of its bytes.
    pub fn chunk(&mut self, data: &[u8]) -> Result<(), ReceiveError> {
        let result = self.write_chunk(Frame::Lent(data));
        self.abort_on_error(result)
    }

    /// `chunk` for a frame in a buffer this may keep. A large file's writer thread takes the
    /// buffer and leaves a recycled or empty one in `frame`, so a data loop that reads into
    /// the same `Vec` each time copies nothing. A write error can show at the next frame or
    /// at the end of the item, one frame late.
    pub fn chunk_from(&mut self, frame: &mut Vec<u8>) -> Result<(), ReceiveError> {
        let result = self.write_chunk(Frame::Given(frame));
        self.abort_on_error(result)
    }

    /// Where the transfer stands at `now`, as `Sender::progress` says it on the other side:
    /// the name is the last file started, `None` before any and while a text is the item.
    pub fn progress(&self, now: Instant) -> Progress<'_> {
        let elapsed = now.saturating_duration_since(self.started);
        Progress {
            bytes_done: self.bytes_done,
            bytes_total: self.bytes_total,
            current_name: self.next.checked_sub(1).and_then(|started| {
                match &self.entries[started].content {
                    Content::File { name } => Some(name.as_str()),
                    Content::Dir | Content::Text { .. } | Content::Image => None,
                }
            }),
            seconds_left: send::seconds_left(self.bytes_done, self.bytes_total, elapsed),
        }
    }

    /// Handles `Complete`: moves everything to the destination and restores folder times.
    ///
    /// On an error, whatever already moved is moved back.
    pub fn complete(mut self) -> Result<Delivered, ReceiveError> {
        self.check_all_received()?;
        // Nothing leaves the temp folder while its mark is still being closed.
        self.marks.finish();
        let mut moved = Vec::new();
        let files = self.deliver(&mut moved).map_err(|cause| match undo(&moved) {
            0 => cause,
            left_behind => ReceiveError::PartialRollback { cause: Box::new(cause), left_behind },
        })?;
        let (texts, urls) = (mem::take(&mut self.texts), mem::take(&mut self.urls));
        Ok(Delivered { files, texts, urls, image: self.image.take() })
    }

    /// Stops the transfer and removes the temp folder. Dropping the receiver does the same.
    pub fn abort(mut self) {
        self.remove_temp();
    }

    fn abort_on_error<T>(
        &mut self,
        result: Result<T, ReceiveError>,
    ) -> Result<T, ReceiveError> {
        if result.is_err() {
            self.remove_temp();
        }
        result
    }

    fn remove_temp(&mut self) {
        // Windows cannot delete a file while it is open.
        self.open = None;
        self.marks.finish();
        if !self.aborted {
            self.aborted = true;
            // Best effort: this also runs in Drop, with nobody to report to.
            let _ = fs::remove_dir_all(&self.temp);
        }
    }

    fn start_item(&mut self, item_id: &str, size: u64) -> Result<(), ReceiveError> {
        if self.aborted {
            return Err(ReceiveError::Aborted);
        }
        if self.open.is_some() {
            return Err(ReceiveError::ShortItem);
        }
        let slot = self.ids.get(item_id).ok_or(ReceiveError::UndeclaredItem)?;
        let index = slot.ok_or(ReceiveError::NotAFile)?;
        let entry = &self.entries[index];
        if matches!(entry.content, Content::Dir) {
            return Err(ReceiveError::NotAFile);
        }
        if index < self.next || self.pending_item(index) {
            return Err(ReceiveError::OutOfOrder);
        }
        if size != entry.size {
            return Err(ReceiveError::SizeMismatch);
        }

        let sink = match &entry.content {
            Content::Text { preview } => {
                // Reserved, so the shape of the frames cannot double what a text holds.
                let bytes = Vec::with_capacity(size as usize);
                Sink::Text { bytes, preview: preview.clone() }
            }
            // Held in `ImageHold` since the Ask, so its size is reserved here too.
            Content::Image => Sink::Image(Vec::with_capacity(size as usize)),
            Content::Dir | Content::File { .. } => {
                if let Some(parent) = entry.relative.parent() {
                    make_folders(&self.temp, parent)?;
                }
                let path = self.temp.join(&entry.relative);
                let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
                if let Some(mark) = volume::mark_received_open(&path)? {
                    self.marks.close(mark);
                }
                if size >= WRITER_MIN_SIZE {
                    Sink::Writer(FileWriter::start(file)?)
                } else {
                    Sink::File(file)
                }
            }
        };
        self.next = index + 1;
        self.open = Some(OpenItem { sink, index, remaining: size });
        if size == 0 {
            self.finish_item()?;
        }
        Ok(())
    }

    /// True if an item with data sits between the last one started and `index`.
    fn pending_item(&self, index: usize) -> bool {
        self.entries[self.next..index].iter().any(|entry| !matches!(entry.content, Content::Dir))
    }

    fn write_chunk(&mut self, data: Frame<'_>) -> Result<(), ReceiveError> {
        if self.aborted {
            return Err(ReceiveError::Aborted);
        }
        let open = self.open.as_mut().ok_or(ReceiveError::NoOpenItem)?;
        let length = data.bytes().len() as u64;
        if length > open.remaining {
            return Err(ReceiveError::Overrun);
        }
        match &mut open.sink {
            Sink::File(file) => file.write_all(data.bytes())?,
            Sink::Writer(writer) => writer.write(data)?,
            Sink::Text { bytes, .. } | Sink::Image(bytes) => bytes.extend_from_slice(data.bytes()),
        }
        open.remaining -= length;
        self.bytes_done += length;
        if open.remaining == 0 {
            self.finish_item()?;
        }
        Ok(())
    }

    fn finish_item(&mut self) -> Result<(), ReceiveError> {
        let Some(open) = self.open.take() else {
            return Ok(());
        };
        match open.sink {
            Sink::File(file) => close_file(file, &self.entries[open.index]),
            Sink::Writer(mut writer) => close_file(writer.finish()?, &self.entries[open.index]),
            Sink::Text { bytes, preview } => {
                let text = String::from_utf8(bytes).map_err(|_| ReceiveError::NotUtf8)?;
                if !text.starts_with(&preview) {
                    return Err(ReceiveError::PreviewMismatch);
                }
                self.texts.push(text);
                Ok(())
            }
            Sink::Image(bytes) => {
                png::check(&bytes).map_err(ReceiveError::BadImage)?;
                self.image = Some(bytes);
                Ok(())
            }
        }
    }

    fn check_all_received(&self) -> Result<(), ReceiveError> {
        if self.aborted {
            return Err(ReceiveError::Aborted);
        }
        if self.open.is_some() {
            return Err(ReceiveError::ShortItem);
        }
        if self.pending_item(self.entries.len()) {
            return Err(ReceiveError::MissingItem);
        }
        Ok(())
    }

    fn deliver(&self, moved: &mut Vec<(PathBuf, PathBuf)>) -> Result<Vec<PathBuf>, ReceiveError> {
        let mut tops: HashMap<&OsStr, PathBuf> = HashMap::new();
        for entry in &self.entries {
            let mut parts = entry.relative.iter();
            let Some(top) = parts.next() else { continue };
            if tops.contains_key(top) {
                continue;
            }
            let is_folder = matches!(entry.content, Content::Dir) || parts.next().is_some();
            let source = self.temp.join(top);
            let name = top.to_string_lossy();
            let place = if is_folder { place_folder } else { place_file };
            let target = place(&source, &self.root, &name)?;
            moved.push((source, target.clone()));
            tops.insert(top, target);
        }

        let final_path = |relative: &Path| -> PathBuf {
            let mut parts = relative.iter();
            let top = parts.next().and_then(|top| tops.get(top));
            let mut path = top.cloned().unwrap_or_default();
            path.extend(parts);
            path
        };

        // Folder times come last, because every move changes the folder it lands in.
        for entry in self.entries.iter().filter(|entry| matches!(entry.content, Content::Dir)) {
            if let Some(seconds) = entry.mtime {
                let time = system_time(seconds).ok_or(ReceiveError::BadMtime)?;
                volume::open_folder_for_times(&final_path(&entry.relative))?.set_modified(time)?;
            }
        }

        let files = self.entries.iter().filter(|entry| matches!(entry.content, Content::File { .. }));
        Ok(files.map(|entry| final_path(&entry.relative)).collect())
    }
}

/// Closes a full file. Its time is set here, and a rename keeps it.
///
/// Only a large file is synced. This runs in the session's only read loop, where a sync per
/// small file would keep a `Cancel` waiting behind every file already in flight, and use up
/// the sender's `Ack` limit.
fn close_file(file: File, entry: &Entry) -> Result<(), ReceiveError> {
    if let Some(seconds) = entry.mtime {
        file.set_modified(system_time(seconds).ok_or(ReceiveError::BadMtime)?)?;
    }
    if entry.size >= SYNC_MIN_SIZE {
        file.sync_all()?;
    }
    if file.metadata()?.len() != entry.size {
        return Err(io::Error::other("file length differs from the bytes written").into());
    }
    Ok(())
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.remove_temp();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, symlink};

    use unicode_normalization::UnicodeNormalization;

    use super::*;
    use crate::paths::{MAX_PATH_BYTES, path_of_bytes};
    use crate::volume::test_support::{landed, link_folder, link_target, mtime_seconds};
    use crate::wire::{self, MAX_FRAME_LEN};

    /// A root and a sibling folder that nothing may ever touch. Removed on drop.
    struct Scratch {
        base: PathBuf,
        root: PathBuf,
        outside: PathBuf,
    }

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let base = std::env::temp_dir().join(format!("osprey-receive-{}-{test}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            let root = base.join("root");
            let outside = base.join("outside");
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("keep.txt"), "outside").unwrap();
            Scratch { base, root, outside }
        }

        fn temp_folders(&self) -> Vec<PathBuf> {
            let entries = fs::read_dir(&self.root).unwrap().map(|entry| entry.unwrap().path());
            entries
                .filter(|path| {
                    path.file_name().unwrap().to_string_lossy().starts_with(TEMP_PREFIX)
                })
                .collect()
        }

        /// Where the receiver puts `relative`, in the form it reports.
        fn landed(&self, relative: &str) -> PathBuf {
            landed(&self.root, relative)
        }

        fn begin(&self, items: &[Item]) -> Receiver {
            let plan = Plan::new(&self.root, items, declared_total(items));
            plan.unwrap_or_else(|_| panic!("plan refused")).begin().unwrap()
        }

        /// Sends `items` in full, with each file's bytes as its content, and completes.
        fn receive(&self, items: &[Item]) -> Result<Delivered, ReceiveError> {
            let mut receiver = self.begin(items);
            for item in items.iter().filter(|item| item.kind == "file") {
                send_file(&mut receiver, item)?;
            }
            receiver.complete()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn declared_total(items: &[Item]) -> u64 {
        items.iter().filter_map(|item| item.size).sum()
    }

    fn content_of(item: &Item) -> Vec<u8> {
        let seed = item.id.as_bytes()[0];
        (0..item.size.unwrap()).map(|index| seed.wrapping_add(index as u8)).collect()
    }

    fn send_file(receiver: &mut Receiver, item: &Item) -> Result<(), ReceiveError> {
        receiver.file_start(&item.id, item.size.unwrap())?;
        for chunk in content_of(item).chunks(1000) {
            receiver.chunk(chunk)?;
        }
        Ok(())
    }

    fn item(id: &str, kind: &str) -> Item {
        Item {
            id: id.into(),
            kind: kind.into(),
            path: None,
            size: None,
            content: None,
            preview: None,
            mtime: None,
        }
    }

    fn file(id: &str, path: &str, size: u64) -> Item {
        Item { path: Some(path.into()), size: Some(size), ..item(id, "file") }
    }

    fn dir(id: &str, path: &str) -> Item {
        Item { path: Some(path.into()), ..item(id, "dir") }
    }

    fn text(id: &str, content: &str) -> Item {
        let preview = content[..content.floor_char_boundary(wire::MAX_TEXT_PREVIEW)].to_owned();
        Item { size: Some(content.len() as u64), preview: Some(preview), ..item(id, "text") }
    }

    fn link(id: &str) -> Item {
        Item { content: Some("https://example.com/".into()), ..item(id, "url") }
    }

    fn timed(item: Item, mtime: i64) -> Item {
        Item { mtime: Some(mtime), ..item }
    }

    /// Everything under `path`: names, kinds, contents, link targets and file times.
    fn snapshot(path: &Path) -> BTreeMap<PathBuf, String> {
        let mut found = BTreeMap::new();
        let mut pending = vec![path.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                let time = metadata.modified().unwrap();
                let summary = if metadata.file_type().is_symlink() {
                    format!("link to {:?}", fs::read_link(&path).unwrap())
                } else if metadata.is_dir() {
                    pending.push(path.clone());
                    "folder".to_owned()
                } else {
                    format!("file {:?} {time:?}", fs::read(&path).unwrap())
                };
                found.insert(path, summary);
            }
        }
        found
    }

    fn mtime_of(path: &Path) -> i64 {
        mtime_seconds(&fs::metadata(path).unwrap())
    }

    /// Runs `failing` and proves the failure left no trace.
    fn assert_no_trace<T>(scratch: &Scratch, failing: impl FnOnce() -> T) -> T {
        let root = snapshot(&scratch.root);
        let outside = snapshot(&scratch.outside);
        let result = failing();
        assert_eq!(snapshot(&scratch.root), root, "the destination changed");
        assert_eq!(snapshot(&scratch.outside), outside, "something landed outside the root");
        result
    }

    // Planning

    #[test]
    fn free_space_boundary() {
        const TOTAL: u64 = 1_000;
        assert!(check_free_space(TOTAL + FREE_SPACE_MARGIN, TOTAL).is_ok());
        assert!(check_free_space(TOTAL + FREE_SPACE_MARGIN + 1, TOTAL).is_ok());
        assert!(check_free_space(u64::MAX, 0).is_ok());

        let refused = check_free_space(TOTAL + FREE_SPACE_MARGIN - 1, TOTAL).unwrap_err();
        assert_eq!(refused.reason(), Some(RejectReason::InsufficientStorage));

        assert!(check_free_space(FREE_SPACE_MARGIN - 1, 0).is_err());
        assert_eq!(FREE_SPACE_MARGIN, 67_108_864);
    }

    #[test]
    fn images_held_in_memory_stop_at_their_limit() {
        let held = Mutex::new(0);
        assert!(hold(&held, MAX_IMAGES_HELD, wire::MAX_IMAGE_SIZE));
        assert!(hold(&held, MAX_IMAGES_HELD, wire::MAX_IMAGE_SIZE));
        assert!(!hold(&held, MAX_IMAGES_HELD, 1), "a third image waits for one to go");
        assert_eq!(*held.lock().unwrap(), MAX_IMAGES_HELD);
        assert!(!hold(&Mutex::new(u64::MAX), MAX_IMAGES_HELD, 1));
        assert_eq!(Refusal::ImagesHeld.reason(), Some(RejectReason::Busy));
        assert_eq!(MAX_IMAGES_HELD, 67_108_864);
    }

    #[test]
    fn an_image_plan_writes_nothing_and_lets_go_of_its_memory() {
        let scratch = Scratch::new("image-plan");
        let image = Item { size: Some(1000), ..item("1", "image") };
        let plan = Plan::new(&scratch.root, &[image], 1000).unwrap();
        assert!(plan.reservation.is_none() && plan.image_hold.as_ref().is_some_and(|hold| hold.bytes == 1000));
        let receiver = plan.begin().unwrap();
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0, "no temp folder");
        drop(receiver);
        // Other tests may hold images meanwhile, so only this one's going is certain.
        assert!(*IMAGES_HELD.lock().unwrap() <= MAX_IMAGES_HELD);
    }

    #[test]
    fn a_total_near_the_top_of_u64_is_refused_without_a_panic() {
        assert!(check_free_space(u64::MAX, u64::MAX).is_err());
        assert!(check_free_space(u64::MAX - 1, u64::MAX - FREE_SPACE_MARGIN).is_err());
    }

    /// A share of the free space that one Ask may take and two may not, with room for other
    /// tests writing to the same disk meanwhile.
    fn two_thirds_of_the_free_space(scratch: &Scratch) -> u64 {
        let free = free_space(&scratch.root).unwrap();
        assert!(free > 4 * FREE_SPACE_MARGIN, "the test needs some free space");
        (free - FREE_SPACE_MARGIN) / 3 * 2
    }

    #[test]
    fn concurrent_asks_cannot_promise_the_same_free_space() {
        let scratch = Scratch::new("reserve-two");
        let total = two_thirds_of_the_free_space(&scratch);
        let items = [file("1", "big.bin", total)];

        let first = Plan::new(&scratch.root, &items, total).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(Reservation::held(&scratch.root), total);
        let second = Plan::new(&scratch.root, &items, total);
        let Err(refused) = second else { panic!("two Asks were promised the same space") };
        assert!(matches!(refused, Refusal::InsufficientStorage { .. }), "{refused:?}");
        assert_eq!(Reservation::held(&scratch.root), total, "a refusal holds nothing");

        // A declined or timed-out Ask drops its plan, and the space comes back.
        drop(first);
        assert_eq!(Reservation::held(&scratch.root), 0);
        let again = Plan::new(&scratch.root, &items, total).unwrap_or_else(|err| panic!("{err}"));
        drop(again);
        assert_eq!(Reservation::held(&scratch.root), 0);
    }

    #[test]
    fn a_receive_holds_its_space_until_it_ends_in_any_way() {
        let scratch = Scratch::new("reserve-end");
        let total = two_thirds_of_the_free_space(&scratch);
        let items = [file("1", "big.bin", total)];
        let plan = || Plan::new(&scratch.root, &items, total).unwrap_or_else(|err| panic!("{err}"));

        // Aborted, as a cancel ends.
        let receiver = plan().begin().unwrap();
        assert_eq!(Reservation::held(&scratch.root), total);
        assert!(Plan::new(&scratch.root, &items, total).is_err(), "space promised twice");
        receiver.abort();
        assert_eq!(Reservation::held(&scratch.root), 0);

        // Dropped, as a lost connection ends.
        drop(plan().begin().unwrap());
        assert_eq!(Reservation::held(&scratch.root), 0);

        // Failed, then dropped.
        let mut receiver = plan().begin().unwrap();
        assert!(receiver.file_start("1", total + 1).is_err());
        assert_eq!(Reservation::held(&scratch.root), total, "held until the receiver goes");
        drop(receiver);
        assert_eq!(Reservation::held(&scratch.root), 0);

        // Completed.
        let small = [file("1", "small.bin", 10)];
        let mut receiver = Plan::new(&scratch.root, &small, 10).unwrap().begin().unwrap();
        assert_eq!(Reservation::held(&scratch.root), 10);
        send_file(&mut receiver, &small[0]).unwrap();
        receiver.complete().unwrap();
        assert_eq!(Reservation::held(&scratch.root), 0);
    }

    /// Text never reaches the disk, and the margin is kept once per root, so small Asks in
    /// parallel do not add up margins.
    #[test]
    fn only_file_bytes_are_reserved() {
        let scratch = Scratch::new("reserve-kinds");
        let texts = [text("1", "hello")];
        let plan = Plan::new(&scratch.root, &texts, 5).unwrap();
        assert_eq!(Reservation::held(&scratch.root), 0);
        drop(plan);

        let items = [file("1", "a.bin", 1)];
        let plans: Vec<Plan> =
            (0..16).map(|_| Plan::new(&scratch.root, &items, 1).unwrap()).collect();
        assert_eq!(Reservation::held(&scratch.root), 16);
        drop(plans);
        assert_eq!(Reservation::held(&scratch.root), 0);
    }

    #[test]
    fn an_ask_larger_than_the_real_volume_is_refused_and_writes_nothing() {
        let scratch = Scratch::new("too-large");
        let huge = 1 << 62;
        let items = [file("1", "huge.bin", huge)];
        let refused = assert_no_trace(&scratch, || Plan::new(&scratch.root, &items, huge));
        let Err(refused) = refused else { panic!("accepted") };
        assert!(matches!(refused, Refusal::InsufficientStorage { .. }), "{refused:?}");
        assert_eq!(refused.reason(), Some(RejectReason::InsufficientStorage));
    }

    #[test]
    fn a_failed_measurement_does_not_accept() {
        let scratch = Scratch::new("no-volume");
        let missing = scratch.base.join("missing");
        let Err(refused) = Plan::new(&missing, &[file("1", "a", 1)], 1) else { panic!("accepted") };
        assert!(matches!(refused, Refusal::Volume(_)), "{refused:?}");
        assert_eq!(refused.reason(), None);
    }

    #[test]
    fn a_plan_touches_nothing_until_begin() {
        let scratch = Scratch::new("plan-only");
        let items = [dir("1", "d"), file("2", "d/a.txt", 3)];
        assert_no_trace(&scratch, || drop(Plan::new(&scratch.root, &items, 3)));
    }

    #[test]
    fn invalid_items_refuse_the_ask_as_invalid_ask() {
        let scratch = Scratch::new("invalid");
        let no_path = Item { size: Some(1), ..item("1", "file") };
        let no_size = Item { path: Some("a".into()), ..item("1", "file") };
        let no_dir_path = item("1", "dir");
        let unknown = item("1", "symlink");
        let text_no_preview = Item { size: Some(0), ..item("1", "text") };
        let text_no_size = Item { preview: Some(String::new()), ..item("1", "text") };
        let url_no_content = item("1", "url");
        let table: &[(&[Item], u64)] = &[
            (std::slice::from_ref(&no_path), 1),
            (std::slice::from_ref(&no_size), 0),
            (std::slice::from_ref(&no_dir_path), 0),
            (std::slice::from_ref(&unknown), 0),
            (std::slice::from_ref(&text_no_preview), 0),
            (std::slice::from_ref(&text_no_size), 0),
            (std::slice::from_ref(&url_no_content), 0),
            (&[file("1", "a", 1), file("1", "b", 1)], 2),
            (&[file("1", "a", 1), link("1")], 1),
            (&[text("1", "a"), text("1", "b")], 2),
            (&[text("1", "abc")], 2),
            (&[file("1", "../a", 1)], 1),
            (&[dir("1", "/etc")], 0),
            (&[file("1", "a", 1)], 2),
            (&[file("1", "a", u64::MAX), file("2", "b", 2)], 1),
        ];
        for (items, total) in table {
            let result = assert_no_trace(&scratch, || Plan::new(&scratch.root, items, *total));
            let Err(refused) = result else { panic!("accepted {items:?}") };
            assert_eq!(refused.reason(), Some(RejectReason::InvalidAsk), "{items:?}");
        }
    }

    // Writing to the temp folder

    #[test]
    fn partial_data_stays_in_a_hidden_folder_on_the_destination_volume() {
        let scratch = Scratch::new("hidden");
        let items = [dir("1", "empty"), file("2", "top.txt", 10), file("3", "sub/a.txt", 5)];
        let mut receiver = scratch.begin(&items);

        let temps = scratch.temp_folders();
        assert_eq!(temps.len(), 1);
        let name = temps[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with('.'), "{name:?}");
        assert_eq!(name.len(), TEMP_PREFIX.len() + 32);
        #[cfg(unix)]
        {
            let volume = fs::metadata(&scratch.root).unwrap().dev();
            assert_eq!(fs::metadata(&temps[0]).unwrap().dev(), volume);
        }
        // A leading dot hides nothing in Explorer, so the folder carries the hidden attribute.
        // It is a plain child of the root, so it shares the root's volume.
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
            let metadata = fs::symlink_metadata(&temps[0]).unwrap();
            assert!(metadata.is_dir() && !volume::is_link(&metadata));
            assert_ne!(metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN, 0);
        }

        receiver.file_start("2", 10).unwrap();
        receiver.chunk(b"part").unwrap();
        assert!(receiver.wants_data());
        assert_eq!(fs::read(temps[0].join("top.txt")).unwrap(), b"part");

        // Only the temp folder is visible, with no item at its final path.
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 1);
        assert!(!scratch.root.join("top.txt").exists());
        assert!(!scratch.root.join("empty").exists());
    }

    #[test]
    fn two_transfers_get_different_temp_folders() {
        let scratch = Scratch::new("two-temps");
        let first = scratch.begin(&[file("1", "a", 1)]);
        let second = scratch.begin(&[file("1", "a", 1)]);
        assert_eq!(scratch.temp_folders().len(), 2);
        drop(first);
        assert_eq!(scratch.temp_folders().len(), 1);
        drop(second);
        assert_eq!(scratch.temp_folders().len(), 0);
    }

    #[test]
    fn wants_data_follows_the_item() {
        let scratch = Scratch::new("wants-data");
        let mut receiver = scratch.begin(&[file("1", "a", 2), file("2", "b", 0), file("3", "c", 1)]);
        assert!(!receiver.wants_data());
        receiver.file_start("1", 2).unwrap();
        assert!(receiver.wants_data());
        receiver.chunk(b"x").unwrap();
        assert!(receiver.wants_data());
        receiver.chunk(b"y").unwrap();
        assert!(!receiver.wants_data());
        receiver.file_start("2", 0).unwrap();
        assert!(!receiver.wants_data());
        receiver.file_start("3", 1).unwrap();
        assert!(receiver.wants_data());
    }

    // Aborts during the Data phase

    type Step<'a> = &'a dyn Fn(&mut Receiver) -> Result<(), ReceiveError>;
    type Violation<'a> = (&'a str, &'a [Step<'a>], fn(&ReceiveError) -> bool);

    /// Each row runs its steps. The last must fail with the named error, and every abort
    /// must leave no temp folder and an unchanged destination.
    #[test]
    fn protocol_violations_abort_the_transfer() {
        let items = [
            dir("d", "folder"),
            file("1", "one.txt", 4),
            link("u"),
            file("2", "two.txt", 2),
            file("3", "empty.txt", 0),
        ];
        let table: &[Violation] = &[
            (
                "undeclared id",
                &[&|r| r.file_start("nope", 4)],
                |e| matches!(e, ReceiveError::UndeclaredItem),
            ),
            (
                "undeclared id with the size of a declared item",
                &[&|r| r.file_start("99", 4)],
                |e| matches!(e, ReceiveError::UndeclaredItem),
            ),
            ("dir item", &[&|r| r.file_start("d", 0)], |e| matches!(e, ReceiveError::NotAFile)),
            ("url item", &[&|r| r.file_start("u", 0)], |e| matches!(e, ReceiveError::NotAFile)),
            (
                "second before first",
                &[&|r| r.file_start("2", 2)],
                |e| matches!(e, ReceiveError::OutOfOrder),
            ),
            (
                "third before second",
                &[&|r| r.file_start("1", 4), &|r| r.chunk(b"full"), &|r| r.file_start("3", 0)],
                |e| matches!(e, ReceiveError::OutOfOrder),
            ),
            (
                "repeated",
                &[&|r| r.file_start("1", 4), &|r| r.chunk(b"full"), &|r| r.file_start("1", 4)],
                |e| matches!(e, ReceiveError::OutOfOrder),
            ),
            (
                "size differs from the Ask",
                &[&|r| r.file_start("1", 5)],
                |e| matches!(e, ReceiveError::SizeMismatch),
            ),
            (
                "one frame past the size",
                &[&|r| r.file_start("1", 4), &|r| r.chunk(b"12345")],
                |e| matches!(e, ReceiveError::Overrun),
            ),
            (
                "second frame past the size",
                &[&|r| r.file_start("1", 4), &|r| r.chunk(b"12"), &|r| r.chunk(b"345")],
                |e| matches!(e, ReceiveError::Overrun),
            ),
            (
                "a frame after a full item",
                &[&|r| r.file_start("1", 4), &|r| r.chunk(b"full"), &|r| r.chunk(b"x")],
                |e| matches!(e, ReceiveError::NoOpenItem),
            ),
            (
                "a frame for an empty file",
                &[
                    &|r| r.file_start("1", 4),
                    &|r| r.chunk(b"full"),
                    &|r| r.file_start("2", 2),
                    &|r| r.chunk(b"ok"),
                    &|r| r.file_start("3", 0),
                    &|r| r.chunk(b"x"),
                ],
                |e| matches!(e, ReceiveError::NoOpenItem),
            ),
            ("data before any item", &[&|r| r.chunk(b"x")], |e| matches!(e, ReceiveError::NoOpenItem)),
            (
                "short item at the next FileStart",
                &[&|r| r.file_start("1", 4), &|r| r.chunk(b"abc"), &|r| r.file_start("2", 2)],
                |e| matches!(e, ReceiveError::ShortItem),
            ),
        ];
        expect_aborts("violations", &items, table);
    }

    /// A text takes its place in the order of data items, under the same rules as a file.
    #[test]
    fn text_items_follow_the_rules_of_file_items() {
        let items = [file("1", "one.txt", 2), text("t", "abc"), file("2", "two.txt", 1)];
        let table: &[Violation] = &[
            ("text before its turn", &[&|r| r.file_start("t", 3)], |e| {
                matches!(e, ReceiveError::OutOfOrder)
            }),
            (
                "a file past the text",
                &[&|r| r.file_start("1", 2), &|r| r.chunk(b"ab"), &|r| r.file_start("2", 1)],
                |e| matches!(e, ReceiveError::OutOfOrder),
            ),
            (
                "text repeated",
                &[
                    &|r| r.file_start("1", 2),
                    &|r| r.chunk(b"ab"),
                    &|r| r.file_start("t", 3),
                    &|r| r.chunk(b"abc"),
                    &|r| r.file_start("t", 3),
                ],
                |e| matches!(e, ReceiveError::OutOfOrder),
            ),
            (
                "text of another size",
                &[&|r| r.file_start("1", 2), &|r| r.chunk(b"ab"), &|r| r.file_start("t", 2)],
                |e| matches!(e, ReceiveError::SizeMismatch),
            ),
            (
                "text past its size",
                &[
                    &|r| r.file_start("1", 2),
                    &|r| r.chunk(b"ab"),
                    &|r| r.file_start("t", 3),
                    &|r| r.chunk(b"abcd"),
                ],
                |e| matches!(e, ReceiveError::Overrun),
            ),
            (
                "text cut short",
                &[
                    &|r| r.file_start("1", 2),
                    &|r| r.chunk(b"ab"),
                    &|r| r.file_start("t", 3),
                    &|r| r.chunk(b"ab"),
                    &|r| r.file_start("2", 1),
                ],
                |e| matches!(e, ReceiveError::ShortItem),
            ),
            (
                "text that breaks off inside a character",
                &[
                    &|r| r.file_start("1", 2),
                    &|r| r.chunk(b"ab"),
                    &|r| r.file_start("t", 3),
                    &|r| r.chunk(b"ab\xc4"),
                ],
                |e| matches!(e, ReceiveError::NotUtf8),
            ),
            (
                "text that is not the preview",
                &[
                    &|r| r.file_start("1", 2),
                    &|r| r.chunk(b"ab"),
                    &|r| r.file_start("t", 3),
                    &|r| r.chunk(b"xyz"),
                ],
                |e| matches!(e, ReceiveError::PreviewMismatch),
            ),
        ];
        expect_aborts("text-violations", &items, table);
    }

    /// `test` names the folder, because tests share one process and run at once.
    fn expect_aborts(test: &str, items: &[Item], table: &[Violation]) {
        for (name, steps, expected) in table {
            let scratch = Scratch::new(test);
            let (last, first) = steps.split_last().unwrap();
            let mut receiver = scratch.begin(items);
            for step in first {
                step(&mut receiver).unwrap_or_else(|err| panic!("{name}: {err}"));
            }
            let Err(err) = last(&mut receiver) else { panic!("{name}: accepted") };
            assert!(expected(&err), "{name}: {err:?}");

            assert!(scratch.temp_folders().is_empty(), "{name}");
            assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0, "{name}");

            assert!(matches!(receiver.chunk(b"x"), Err(ReceiveError::Aborted)), "{name}");
            assert!(matches!(receiver.file_start("1", 4), Err(ReceiveError::Aborted)), "{name}");
            assert!(!receiver.wants_data(), "{name}");
            assert!(matches!(receiver.complete(), Err(ReceiveError::Aborted)), "{name}");
        }
    }

    #[test]
    fn an_overrun_writes_none_of_its_bytes() {
        let scratch = Scratch::new("overrun");
        let mut receiver = scratch.begin(&[file("1", "a", 4)]);
        let temp = scratch.temp_folders().remove(0);
        receiver.file_start("1", 4).unwrap();
        receiver.chunk(b"ab").unwrap();
        // Keep a second name for the file, so its length can be read after the abort.
        fs::hard_link(temp.join("a"), scratch.base.join("seen")).unwrap();
        assert!(matches!(receiver.chunk(b"cde"), Err(ReceiveError::Overrun)));
        assert_eq!(fs::read(scratch.base.join("seen")).unwrap(), b"ab");
    }

    #[test]
    fn complete_too_early_aborts() {
        let items = [file("1", "a", 2), file("2", "b", 1)];

        let scratch = Scratch::new("early-open");
        let mut receiver = scratch.begin(&items);
        receiver.file_start("1", 2).unwrap();
        receiver.chunk(b"x").unwrap();
        let result = receiver.complete();
        assert!(matches!(result, Err(ReceiveError::ShortItem)), "{result:?}");
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);

        let scratch = Scratch::new("early-missing");
        let mut receiver = scratch.begin(&items);
        receiver.file_start("1", 2).unwrap();
        receiver.chunk(b"xy").unwrap();
        let result = receiver.complete();
        assert!(matches!(result, Err(ReceiveError::MissingItem)), "{result:?}");
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);

        let scratch = Scratch::new("early-nothing");
        let receiver = scratch.begin(&items);
        let result = receiver.complete();
        assert!(matches!(result, Err(ReceiveError::MissingItem)), "{result:?}");
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);
    }

    #[test]
    fn a_dropped_receiver_removes_the_temp_folder() {
        let scratch = Scratch::new("drop");
        fs::write(scratch.root.join("mine.txt"), "mine").unwrap();
        let before = snapshot(&scratch.root);
        let mut receiver = scratch.begin(&[file("1", "a/b.txt", 4)]);
        receiver.file_start("1", 4).unwrap();
        receiver.chunk(b"pa").unwrap();
        assert_eq!(scratch.temp_folders().len(), 1);
        drop(receiver);
        assert_eq!(snapshot(&scratch.root), before);
    }

    #[test]
    fn abort_removes_the_temp_folder() {
        let scratch = Scratch::new("abort");
        let receiver = scratch.begin(&[file("1", "a", 4)]);
        receiver.abort();
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);
    }

    #[test]
    fn a_disk_failure_during_data_aborts() {
        let scratch = Scratch::new("disk-failure");
        let mut receiver = scratch.begin(&[file("1", "a", 1), file("2", "b", 1)]);
        receiver.file_start("1", 1).unwrap();
        receiver.chunk(b"x").unwrap();
        fs::remove_dir_all(scratch.temp_folders().remove(0)).unwrap();
        assert!(matches!(receiver.file_start("2", 1), Err(ReceiveError::Io(_))));
        assert!(matches!(receiver.chunk(b"x"), Err(ReceiveError::Aborted)));
    }

    #[test]
    fn a_large_file_written_through_its_thread_lands_whole() {
        let scratch = Scratch::new("writer-thread");
        let size = 3 * WRITER_MIN_SIZE + 5;
        let item = file("1", "big.bin", size);
        let mut receiver = scratch.begin(std::slice::from_ref(&item));
        receiver.file_start("1", size).unwrap();
        assert!(matches!(receiver.open.as_ref().map(|open| &open.sink), Some(Sink::Writer(_))));
        let content = content_of(&item);
        let mut frame = Vec::new();
        for (index, piece) in content.chunks(64 * 1024).enumerate() {
            // Lent and given frames mix, as nothing stops a caller from using both.
            if index % 3 == 0 {
                receiver.chunk(piece).unwrap();
            } else {
                frame.clear();
                frame.extend_from_slice(piece);
                receiver.chunk_from(&mut frame).unwrap();
            }
        }
        let delivered = receiver.complete().unwrap();
        assert_eq!(fs::read(&delivered.files[0]).unwrap(), content);
    }

    #[test]
    fn a_small_file_writes_in_place() {
        let scratch = Scratch::new("small-in-place");
        let mut receiver = scratch.begin(&[file("1", "small.bin", WRITER_MIN_SIZE - 1)]);
        receiver.file_start("1", WRITER_MIN_SIZE - 1).unwrap();
        assert!(matches!(receiver.open.as_ref().map(|open| &open.sink), Some(Sink::File(_))));
    }

    fn temp_named(scratch: &Scratch, digits: &str) -> PathBuf {
        scratch.root.join(format!("{TEMP_PREFIX}{digits}"))
    }

    /// Sets a folder's time two days back, past `LEFTOVER_AGE`.
    fn age(folder: &Path) {
        let two_days_ago = SystemTime::now() - 2 * LEFTOVER_AGE;
        volume::open_folder_for_times(folder).unwrap().set_modified(two_days_ago).unwrap();
    }

    /// The sweep removes on a thread of its own.
    fn gone_soon(path: &Path) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        while fs::symlink_metadata(path).is_ok() && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        fs::symlink_metadata(path).is_err()
    }

    #[test]
    fn a_receive_sweeps_old_leftovers_of_a_crash_and_nothing_else() {
        let scratch = Scratch::new("sweep");
        let leftover = temp_named(&scratch, &"0123456789abcdef".repeat(2));
        fs::create_dir_all(leftover.join("deep/er")).unwrap();
        fs::write(leftover.join("deep/er/part.bin"), b"partial").unwrap();
        // A link inside a leftover goes, and what it points at stays.
        link_folder(&scratch.outside, &leftover.join("deep/out"));
        age(&leftover);
        // Too young: it could be another PC's running receive in a shared folder.
        let young = temp_named(&scratch, &"4".repeat(32));
        fs::create_dir(&young).unwrap();
        // Not a temp folder's name: one digit more, one less, other text, a person's own.
        let kept = [
            format!("{TEMP_PREFIX}{}0", "0123456789abcdef".repeat(2)),
            format!("{TEMP_PREFIX}{}", "3".repeat(31)),
            format!("{TEMP_PREFIX}mine"),
            "photos".to_owned(),
        ];
        for name in &kept {
            fs::create_dir(scratch.root.join(name)).unwrap();
            age(&scratch.root.join(name));
        }
        let file = temp_named(&scratch, &"f".repeat(32));
        fs::write(&file, b"a file, not a folder").unwrap();
        let link = temp_named(&scratch, &"e".repeat(32));
        link_folder(&scratch.outside, &link);

        let delivered = scratch.receive(&[self::file("a", "a.txt", 5)]).unwrap();

        assert_eq!(delivered.files, [scratch.landed("a.txt")]);
        if volume::LISTING_IS_SILENT {
            assert!(gone_soon(&leftover), "the leftover stayed");
        } else {
            assert!(leftover.is_dir(), "swept where listing asks the person");
        }
        assert!(young.is_dir(), "a young one went");
        for name in &kept {
            assert!(scratch.root.join(name).is_dir(), "{name} went");
        }
        assert!(file.is_file());
        assert!(fs::symlink_metadata(&link).is_ok(), "the link went");
        assert_eq!(fs::read_to_string(scratch.outside.join("keep.txt")).unwrap(), "outside");
    }

    /// A running receive is known by its folder's name, so a root spelled another way, as the
    /// same folder in other case, still leaves it, however old its folder's time.
    #[test]
    fn a_sweep_leaves_a_running_receive_reached_through_another_spelling() {
        let scratch = Scratch::new("sweep-live");
        let mut running = scratch.begin(&[file("a", "a.txt", 5)]);
        running.file_start("a", 5).unwrap();
        let live = scratch.temp_folders();
        assert_eq!(live.len(), 1);
        age(&live[0]);

        let other = PathBuf::from(scratch.root.to_string_lossy().to_uppercase());
        if other.is_dir() {
            let items = [file("b", "b.txt", 3)];
            let mut receiver = Plan::new(&other, &items, 3).unwrap().begin().unwrap();
            send_file(&mut receiver, &items[0]).unwrap();
            receiver.complete().unwrap();
            thread::sleep(Duration::from_millis(200));
        }
        assert!(live[0].is_dir(), "a running receive's folder went");

        running.chunk(&content_of(&file("a", "a.txt", 5))).unwrap();
        assert_eq!(running.complete().unwrap().files, [scratch.landed("a.txt")]);
    }

    #[test]
    fn leftovers_need_their_root_age_and_a_folder_this_account_owns() {
        let scratch = Scratch::new("sweep-owner");
        let now = SystemTime::now();
        assert!(leftovers(&scratch.root.join("gone"), &BTreeSet::new(), now).is_empty());
        let leftover = temp_named(&scratch, &"2".repeat(32));
        fs::create_dir(&leftover).unwrap();
        let root = volume::receive_root(scratch.root.clone());
        let name = leftover.file_name().unwrap().to_os_string();
        assert!(leftovers(&root, &BTreeSet::new(), now).is_empty(), "a fresh one is no leftover");
        if cfg!(any(windows, target_os = "macos")) {
            let metadata = fs::symlink_metadata(&leftover).unwrap();
            assert!(volume::owned_by_me(&leftover, &metadata).unwrap());
            let later = now + 2 * LEFTOVER_AGE;
            assert!(leftovers(&root, &BTreeSet::from([name.clone()]), later).is_empty());
            assert_eq!(leftovers(&root, &BTreeSet::new(), later), [root.join(name)]);
        }
    }

    #[test]
    fn temp_names_are_what_temp_name_makes() {
        assert!(is_temp_name(OsStr::new(&temp_name().unwrap())));
        assert!(!is_temp_name(OsStr::new(TEMP_PREFIX)));
        assert!(!is_temp_name(OsStr::new(&format!("{TEMP_PREFIX}{}", "g".repeat(32)))));
    }

    /// Counts its drops, each after a wait, as a mark's close waits for the system's check.
    struct SlowClose(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl Drop for SlowClose {
        fn drop(&mut self) {
            thread::sleep(Duration::from_millis(20));
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn a_closer_does_not_make_the_caller_wait_and_finish_waits_for_every_close() {
        let closed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut closer = Closer::new();
        let handed = Instant::now();
        for _ in 0..MARK_CLOSERS {
            closer.close(SlowClose(closed.clone()));
        }
        // In place, these closes would take 20 ms each.
        assert!(handed.elapsed() < Duration::from_millis(20), "{:?}", handed.elapsed());
        for _ in 0..3 * MARK_CLOSERS {
            closer.close(SlowClose(closed.clone()));
        }
        closer.finish();
        assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 4 * MARK_CLOSERS);

        // It starts again after a finish, and dropping it waits too.
        closer.close(SlowClose(closed.clone()));
        drop(closer);
        assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 4 * MARK_CLOSERS + 1);
    }

    #[test]
    fn a_closer_that_never_got_anything_starts_no_thread() {
        let mut closer = Closer::<File>::new();
        closer.finish();
        assert!(closer.threads.is_empty() && !closer.started);
    }

    /// Only Windows hands a mark back open, so only there does a receive start closers.
    #[test]
    fn files_received_start_closers_only_where_a_mark_stays_open() {
        let scratch = Scratch::new("mark-closers");
        let mut receiver = scratch.begin(&[file("1", "a.bin", 1), file("2", "b.bin", 1)]);
        receiver.file_start("1", 1).unwrap();
        receiver.chunk(b"a").unwrap();
        assert_eq!(receiver.marks.started, cfg!(windows));
        receiver.file_start("2", 1).unwrap();
        receiver.chunk(b"b").unwrap();
        let delivered = receiver.complete().unwrap();
        assert_eq!(delivered.files.len(), 2);
    }

    #[test]
    fn a_write_error_on_the_writer_thread_comes_back_and_aborts() {
        let scratch = Scratch::new("writer-error");
        let path = scratch.root.join("read-only.bin");
        fs::write(&path, b"").unwrap();
        // Opened for reading only, so every write fails.
        let mut writer = FileWriter::start(File::open(&path).unwrap()).unwrap();
        let mut failed = None;
        for _ in 0..=WRITER_QUEUE + 2 {
            if let Err(err) = writer.write(Frame::Lent(b"data")) {
                failed = Some(err);
                break;
            }
        }
        assert!(failed.is_some(), "no write reported the failure");
        assert!(writer.finish().is_err());
    }

    #[test]
    fn finishing_a_writer_reports_its_error() {
        let scratch = Scratch::new("writer-finish-error");
        let path = scratch.root.join("read-only.bin");
        fs::write(&path, b"").unwrap();
        let mut writer = FileWriter::start(File::open(&path).unwrap()).unwrap();
        writer.write(Frame::Lent(b"data")).unwrap();
        assert!(writer.finish().is_err());
    }

    #[test]
    fn a_write_error_at_the_end_of_an_item_fails_it() {
        let scratch = Scratch::new("writer-close-error");
        let size = WRITER_MIN_SIZE;
        let mut receiver = scratch.begin(&[file("1", "big.bin", size)]);
        receiver.file_start("1", size).unwrap();
        let read_only = scratch.root.join("read-only.bin");
        fs::write(&read_only, b"").unwrap();
        let writer = FileWriter::start(File::open(&read_only).unwrap()).unwrap();
        receiver.open.as_mut().unwrap().sink = Sink::Writer(writer);
        // The whole item in one frame, so the error can only come back when the item closes.
        let mut frame = vec![0u8; size as usize];
        // The write on a file opened for reading, not a later step on another file: EBADF, or
        // ERROR_ACCESS_DENIED on Windows.
        let refused_write = if cfg!(windows) { 5 } else { 9 };
        match receiver.chunk_from(&mut frame) {
            Err(ReceiveError::Io(err)) => {
                assert_eq!(err.raw_os_error(), Some(refused_write), "{err}");
            }
            other => panic!("{other:?}"),
        }
        assert!(scratch.temp_folders().is_empty());
    }

    #[test]
    fn dropping_a_writer_waits_until_the_file_is_written_and_closed() {
        let scratch = Scratch::new("writer-drop");
        let path = scratch.root.join("out.bin");
        let mut writer = FileWriter::start(File::create(&path).unwrap()).unwrap();
        let frame = vec![9u8; 256 * 1024];
        for _ in 0..8 {
            writer.write(Frame::Lent(&frame)).unwrap();
        }
        drop(writer);
        assert_eq!(fs::metadata(&path).unwrap().len(), 8 * 256 * 1024);
    }

    #[test]
    fn a_cancelled_large_file_leaves_no_temp_folder() {
        let scratch = Scratch::new("writer-abort");
        let size = 4 * WRITER_MIN_SIZE;
        let mut receiver = scratch.begin(&[file("1", "big.bin", size)]);
        receiver.file_start("1", size).unwrap();
        let mut frame = vec![1u8; 64 * 1024];
        receiver.chunk_from(&mut frame).unwrap();
        drop(receiver);
        assert!(scratch.temp_folders().is_empty());
    }

    #[test]
    fn a_temp_folder_swapped_for_a_link_is_refused() {
        let scratch = Scratch::new("swapped-temp");
        let real = scratch.root.join("real");
        fs::create_dir(&real).unwrap();
        check_own_folder(&real).unwrap();

        let swapped = scratch.root.join(format!("{TEMP_PREFIX}swapped"));
        link_folder(&scratch.outside, &swapped);
        assert!(matches!(check_own_folder(&swapped), Err(ReceiveError::LinkOnPath)));
        let file = scratch.root.join("file");
        fs::write(&file, "").unwrap();
        assert!(matches!(check_own_folder(&file), Err(ReceiveError::Io(_))));
    }

    /// `C:\Users\Public\Downloads` lets every interactive user change what is in it. The temp
    /// folder must not inherit that, or another account could swap it for a junction.
    #[cfg(windows)]
    #[test]
    fn the_temp_folder_is_closed_to_other_accounts() {
        use crate::volume::test_support::{dacl_sddl, grant_everyone, whoami_sid};

        let scratch = Scratch::new("private-temp");
        grant_everyone(&scratch.root, "(OI)(CI)(M)");
        assert!(dacl_sddl(&scratch.root).contains(";WD)"), "the shared folder is set up");

        let items = [dir("1", "folder"), file("2", "folder/a.txt", 3)];
        let mut receiver = scratch.begin(&items);
        receiver.file_start("2", 3).unwrap();
        let [temp] = scratch.temp_folders().try_into().unwrap();
        let sid = whoami_sid();
        let inside = [temp.clone(), temp.join("folder"), temp.join("folder").join("a.txt")];
        for path in &inside {
            let sddl = dacl_sddl(path);
            assert!(!sddl.contains(";WD)"), "everyone reaches {path:?}: {sddl}");
            assert!(sddl.contains(&format!(";FA;;;{sid})")), "{path:?}: {sddl}");
            assert!(sddl.contains(";FA;;;SY)"), "{path:?}: {sddl}");
        }
        let own = dacl_sddl(&temp);
        assert!(own.starts_with("D:P"), "inheritance is blocked: {own}");
        assert!(!own.contains(";ID;"), "nothing is inherited: {own}");
        drop(receiver);
        assert!(scratch.temp_folders().is_empty());
    }

    #[test]
    fn a_failed_begin_leaves_nothing() {
        let scratch = Scratch::new("failed-begin");
        // Too long for any path, Windows' long form included (32,767 units), so creating the
        // folder fails inside `begin`. Long names keep the folders made before that few. No
        // Ask can carry it past `MAX_PATH_BYTES`, so the plan is built here without the guard.
        let relative: PathBuf = std::iter::repeat_n("f".repeat(255), 130).collect();
        let root = volume::receive_root(scratch.root.clone());
        let plan = Plan {
            reservation: Some(Reservation::take(&root, 1).unwrap()),
            root,
            entries: vec![Entry { relative, content: Content::Dir, size: 0, mtime: None }],
            ids: HashMap::from([("1".to_owned(), Some(0))]),
            urls: Vec::new(),
            total_size: 0,
            image_hold: None,
        };
        assert_eq!(Reservation::held(&scratch.root), 1);
        let result = assert_no_trace(&scratch, || plan.begin());
        assert!(matches!(result, Err(ReceiveError::Io(_))));
        assert_eq!(Reservation::held(&scratch.root), 0, "a failed begin keeps no space");
    }

    #[test]
    fn begin_does_not_recreate_a_root_that_vanished() {
        let scratch = Scratch::new("vanished-root");
        let plan = Plan::new(&scratch.root, &[file("1", "a", 1)], 1).unwrap();
        fs::remove_dir(&scratch.root).unwrap();
        assert!(matches!(plan.begin(), Err(ReceiveError::Io(_))));
        assert!(!scratch.root.exists());
    }

    #[test]
    fn a_file_longer_on_disk_than_declared_aborts() {
        let scratch = Scratch::new("grown-file");
        let mut receiver = scratch.begin(&[file("1", "a", 4)]);
        let temp = scratch.temp_folders().remove(0);
        receiver.file_start("1", 4).unwrap();
        receiver.chunk(b"ab").unwrap();
        let mut other = OpenOptions::new().append(true).open(temp.join("a")).unwrap();
        other.write_all(b"written by something else").unwrap();
        assert!(matches!(receiver.chunk(b"cd"), Err(ReceiveError::Io(_))));
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);
    }

    #[test]
    fn an_item_path_over_1024_bytes_refuses_the_ask() {
        let scratch = Scratch::new("path-limit");
        // One byte, two (Turkish) and NFD, which is longer on the wire than the NFC it means.
        let sent = |unit: &str, bytes: usize| -> String { path_of_bytes(unit, bytes).nfd().collect() };
        for unit in ["a", "\u{11f}", "\u{e9}"] {
            let longest = sent(unit, MAX_PATH_BYTES);
            let over = sent(unit, MAX_PATH_BYTES + 1);
            for items in [vec![file("1", &longest, 1)], vec![dir("1", &longest)]] {
                let total = declared_total(&items);
                assert!(Plan::new(&scratch.root, &items, total).is_ok(), "{unit:?}");
            }
            let refused_asks = [
                vec![file("1", &over, 1)],
                vec![dir("1", &over)],
                vec![file("1", "first.txt", 1), dir("2", &over)],
            ];
            for items in refused_asks {
                let total = declared_total(&items);
                let result = assert_no_trace(&scratch, || Plan::new(&scratch.root, &items, total));
                let Err(refused) = result else { panic!("accepted {unit:?}") };
                assert!(matches!(refused, Refusal::InvalidPath(PathError::PathTooLong)), "{refused}");
                assert_eq!(refused.reason(), Some(RejectReason::InvalidAsk));
                assert!(scratch.temp_folders().is_empty());
            }
        }
    }

    /// Not on a Mac: its PATH_MAX of 1024 bytes counts the root as well, so the write is
    /// expected to fail there with `Io`.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn an_item_path_of_1024_bytes_lands_whole() {
        let scratch = Scratch::new("path-limit-write");
        let path = path_of_bytes("\u{11f}", MAX_PATH_BYTES);
        let items = [file("1", &path, 3)];
        scratch.receive(&items).unwrap();
        assert_eq!(fs::read(scratch.landed(&path)).unwrap(), content_of(&items[0]));
        assert!(scratch.temp_folders().is_empty());
    }

    // Links

    #[test]
    fn a_link_on_the_way_is_refused_while_writing() {
        let scratch = Scratch::new("temp-link");
        let items = [file("1", "sub/a.txt", 1), file("2", "sub/inner/b.txt", 1)];
        let mut receiver = scratch.begin(&items);
        let temp = scratch.temp_folders().remove(0);
        fs::create_dir(temp.join("sub")).unwrap();
        link_folder(&scratch.outside, &temp.join("sub").join("inner"));
        receiver.file_start("1", 1).unwrap();
        receiver.chunk(b"x").unwrap();

        let outside = snapshot(&scratch.outside);
        let result = receiver.file_start("2", 1);
        assert!(matches!(result, Err(ReceiveError::LinkOnPath)), "{result:?}");
        assert_eq!(snapshot(&scratch.outside), outside);
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);
    }

    #[test]
    fn a_link_at_the_file_itself_is_not_written_through() {
        let scratch = Scratch::new("file-link");
        let mut receiver = scratch.begin(&[file("1", "a.txt", 1)]);
        let temp = scratch.temp_folders().remove(0);
        #[cfg(unix)]
        symlink(scratch.outside.join("keep.txt"), temp.join("a.txt")).unwrap();
        // A file symlink needs Developer Mode, and a junction at the name tests the same rule.
        #[cfg(windows)]
        link_folder(&scratch.outside, &temp.join("a.txt"));
        let outside = snapshot(&scratch.outside);
        let result = receiver.file_start("1", 1);
        let writable = receiver.chunk(b"x");
        assert!(matches!(result, Err(ReceiveError::Io(_))), "{result:?}");
        assert!(matches!(writable, Err(ReceiveError::Aborted)), "{writable:?}");
        assert_eq!(snapshot(&scratch.outside), outside);
    }

    /// Asks the system's own tool, so this reads what Finder and Gatekeeper would read.
    #[cfg(target_os = "macos")]
    fn quarantine_of(path: &Path) -> Option<String> {
        let output = std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(path)
            .output()
            .unwrap();
        output.status.success().then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
    }

    #[cfg(target_os = "macos")]
    fn assert_marked(path: &Path) {
        let value = quarantine_of(path).unwrap_or_else(|| panic!("{} has no mark", path.display()));
        let fields: Vec<_> = value.split(';').collect();
        assert_eq!(fields[0], "0081", "{value}");
        assert_eq!(fields[2], "Osprey", "{value}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn every_received_file_and_folder_is_marked() {
        let scratch = Scratch::new("marked");
        let items = [
            dir("e", "empty"),
            file("p", "plain.txt", 5),
            file("z", "nothing.bin", 0),
            file("r", "App.app/Contents/MacOS/run", 7),
        ];
        let delivered = scratch.receive(&items).unwrap();

        assert_eq!(delivered.files.len(), 3);
        for path in &delivered.files {
            assert_marked(path);
        }
        for folder in ["empty", "App.app", "App.app/Contents", "App.app/Contents/MacOS"] {
            assert_marked(&scratch.root.join(folder));
        }
    }

    /// The file a rename puts over its claim on the name is the marked one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_numbered_name_keeps_its_mark() {
        let scratch = Scratch::new("marked-numbered");
        fs::write(scratch.root.join("a.txt"), "mine").unwrap();
        let delivered = scratch.receive(&[file("a", "a.txt", 5)]).unwrap();

        assert_eq!(delivered.files, [scratch.root.join("a (2).txt")]);
        assert_marked(&delivered.files[0]);
        assert_eq!(quarantine_of(&scratch.root.join("a.txt")), None, "my own file changed");
    }

    /// A partial file is as reachable as a whole one, so its mark comes before its first byte.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_file_is_marked_before_its_data() {
        let scratch = Scratch::new("marked-early");
        let mut receiver = scratch.begin(&[file("a", "a.txt", 5)]);
        receiver.file_start("a", 5).unwrap();
        assert_marked(&scratch.temp_folders()[0].join("a.txt"));
    }

    /// The `Zone.Identifier` stream of `path`, as SmartScreen and Explorer read it.
    #[cfg(windows)]
    fn zone_of(path: &Path) -> Option<String> {
        let stream = volume::zone_stream(path.as_os_str());
        match fs::read_to_string(&stream) {
            Ok(text) => Some(text),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => panic!("{}: {err}", path.display()),
        }
    }

    /// FR-21 on Windows: each file carries zone 3, and a folder carries nothing, since
    /// Windows reads the mark on files only.
    #[cfg(windows)]
    #[test]
    fn every_received_file_is_in_the_internet_zone_and_no_folder_is_marked() {
        let scratch = Scratch::new("zoned");
        let items = [
            dir("e", "empty"),
            file("p", "plain.txt", 5),
            file("z", "nothing.bin", 0),
            file("r", "Setup/bin/run.exe", 7),
            file("b", "Setup/big.bin", WRITER_MIN_SIZE + 3),
        ];
        let delivered = scratch.receive(&items).unwrap();

        assert_eq!(delivered.files.len(), 4);
        for path in &delivered.files {
            assert_eq!(zone_of(path).as_deref(), Some(volume::ZONE_IDENTIFIER), "{path:?}");
            assert!(zone_of(path).unwrap().contains("ZoneId=3"));
        }
        for folder in ["empty", "Setup", "Setup/bin"] {
            assert_eq!(zone_of(&scratch.landed(folder)), None, "{folder}");
        }
    }

    /// The file a rename puts over its claim on the name is the marked one.
    #[cfg(windows)]
    #[test]
    fn a_numbered_name_keeps_its_zone() {
        let scratch = Scratch::new("zoned-numbered");
        fs::write(scratch.root.join("a.txt"), "mine").unwrap();
        let delivered = scratch.receive(&[file("a", "a.txt", 5)]).unwrap();

        assert_eq!(delivered.files, [scratch.landed("a (2).txt")]);
        assert_eq!(zone_of(&delivered.files[0]).as_deref(), Some(volume::ZONE_IDENTIFIER));
        assert_eq!(zone_of(&scratch.root.join("a.txt")), None, "my own file changed");
    }

    /// A partial file is as reachable as a whole one, so its mark comes before its first byte.
    #[cfg(windows)]
    #[test]
    fn a_file_is_in_the_internet_zone_before_its_data() {
        let scratch = Scratch::new("zoned-early");
        let mut receiver = scratch.begin(&[file("a", "a.txt", 5)]);
        receiver.file_start("a", 5).unwrap();
        let partial = scratch.temp_folders()[0].join("a.txt");
        assert_eq!(zone_of(&partial).as_deref(), Some(volume::ZONE_IDENTIFIER));
        assert_eq!(fs::metadata(&partial).unwrap().len(), 0);
    }

    #[test]
    fn make_folders_refuses_a_link_and_a_file() {
        let scratch = Scratch::new("make-folders");
        link_folder(&scratch.outside, &scratch.root.join("link"));
        link_folder(&scratch.base.join("gone"), &scratch.root.join("dangling"));
        fs::write(scratch.root.join("plain"), "").unwrap();

        for relative in ["link", "link/deep", "dangling", "dangling/deep"] {
            let result = make_folders(&scratch.root, Path::new(relative));
            assert!(matches!(result, Err(ReceiveError::LinkOnPath)), "{relative}: {result:?}");
        }
        for relative in ["plain", "plain/x"] {
            let result = make_folders(&scratch.root, Path::new(relative));
            assert!(matches!(result, Err(ReceiveError::Io(_))), "{relative}: {result:?}");
        }
        assert!(!scratch.base.join("gone").exists());
        assert!(!scratch.outside.join("deep").exists());

        make_folders(&scratch.root, Path::new("new/deep")).unwrap();
        make_folders(&scratch.root, Path::new("new/deep")).unwrap();
        assert!(scratch.root.join("new/deep").is_dir());
    }

    #[test]
    fn a_link_at_a_top_level_name_is_not_followed() {
        let scratch = Scratch::new("top-link");
        let link = scratch.root.join("link");
        link_folder(&scratch.outside, &link);
        let outside = snapshot(&scratch.outside);

        let items = [file("1", "link/a.txt", 3), dir("2", "link/sub")];
        let delivered = scratch.receive(&items).unwrap();

        assert_eq!(delivered.files, [scratch.landed("link (2)/a.txt")]);
        assert!(scratch.root.join("link (2)/sub").is_dir());
        assert_eq!(link_target(&link), scratch.outside);
        assert_eq!(snapshot(&scratch.outside), outside);
    }

    #[test]
    fn a_dangling_link_counts_as_a_taken_name() {
        let scratch = Scratch::new("dangling");
        let target = scratch.base.join("would-be-created");
        link_folder(&target, &scratch.root.join("a.txt"));
        link_folder(&target, &scratch.root.join("folder"));

        let items = [file("1", "a.txt", 3), dir("2", "folder")];
        let delivered = scratch.receive(&items).unwrap();

        assert_eq!(delivered.files, [scratch.landed("a (2).txt")]);
        assert!(scratch.root.join("folder (2)").is_dir());
        assert_eq!(link_target(&scratch.root.join("a.txt")), target);
        assert_eq!(link_target(&scratch.root.join("folder")), target);
        assert!(!target.exists());
    }

    #[test]
    fn a_link_at_a_top_level_name_differing_by_case_is_not_followed() {
        let scratch = Scratch::new("case-link");
        link_folder(&scratch.outside, &scratch.root.join("Link"));
        let outside = snapshot(&scratch.outside);
        scratch.receive(&[file("1", "LINK/a.txt", 3)]).unwrap();
        assert_eq!(snapshot(&scratch.outside), outside);
    }

    // Delivery

    #[test]
    fn a_mixed_transfer_lands_complete_with_its_times() {
        let scratch = Scratch::new("mixed");
        let items = [
            timed(dir("1", "album"), 1_500_000_000),
            timed(dir("2", "album/empty"), 1_400_000_000),
            timed(dir("3", "album/nested"), 1_300_000_000),
            timed(file("4", "album/nested/deep.bin", 5_000), 1_200_000_000),
            timed(file("5", "album/a.txt", 1_000), 1_100_000_000),
            timed(file("6", "album/zero.txt", 0), 1_000_000_000),
            timed(file("7", "top.txt", 2_500), 900_000_000),
            file("8", "no-time.txt", 1),
            timed(file("9", "old.txt", 1), -86_400),
            dir("a", "untimed"),
        ];
        let delivered = scratch.receive(&items).unwrap();

        let root = &scratch.root;
        assert_eq!(
            delivered.files,
            [
                scratch.landed("album/nested/deep.bin"),
                scratch.landed("album/a.txt"),
                scratch.landed("album/zero.txt"),
                scratch.landed("top.txt"),
                scratch.landed("no-time.txt"),
                scratch.landed("old.txt"),
            ]
        );
        for sent in items.iter().filter(|item| item.kind == "file") {
            let path = root.join(sent.path.as_ref().unwrap());
            assert_eq!(fs::read(&path).unwrap(), content_of(sent), "{path:?}");
        }
        for sent in &items {
            if let Some(mtime) = sent.mtime {
                let path = root.join(sent.path.as_ref().unwrap());
                assert_eq!(mtime_of(&path), mtime, "{path:?}");
            }
        }
        assert!(root.join("album/empty").is_dir());
        assert!(root.join("untimed").is_dir());
        assert!(scratch.temp_folders().is_empty());
    }

    #[test]
    fn a_frame_of_the_largest_size_is_written() {
        let scratch = Scratch::new("large-frame");
        let size = u64::from(MAX_FRAME_LEN) * 2 + 7;
        let sent = file("1", "large.bin", size);
        let delivered = scratch.receive(std::slice::from_ref(&sent)).unwrap();
        assert_eq!(fs::read(&delivered.files[0]).unwrap(), content_of(&sent));
    }

    #[test]
    fn a_url_item_writes_nothing() {
        let scratch = Scratch::new("url-item");
        let items = [link("u"), file("1", "a.txt", 2)];
        let mut receiver = Plan::new(&scratch.root, &items, 2).unwrap().begin().unwrap();
        send_file(&mut receiver, &items[1]).unwrap();
        assert_eq!(receiver.complete().unwrap().urls, ["https://example.com/"]);
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 1);
    }

    #[test]
    fn progress_counts_data_and_names_files_as_the_sender_does() {
        let scratch = Scratch::new("progress");
        let items = [dir("d", "folder"), file("1", "folder/a.txt", 3), text("t", "hello")];
        let mut receiver = Plan::new(&scratch.root, &items, 8).unwrap().begin().unwrap();
        let begun = Instant::now();
        let at = |receiver: &Receiver| {
            let progress = receiver.progress(begun);
            (progress.bytes_done, progress.bytes_total, progress.current_name.map(str::to_owned))
        };
        assert_eq!(at(&receiver), (0, 8, None));

        receiver.file_start("1", 3).unwrap();
        let name = Some("a.txt".to_owned());
        assert_eq!(at(&receiver), (0, 8, name.clone()));
        receiver.chunk(b"abc").unwrap();
        assert_eq!(at(&receiver), (3, 8, name));
        receiver.file_start("t", 5).unwrap();
        assert_eq!(at(&receiver), (3, 8, None));
        receiver.chunk(b"hello").unwrap();
        assert_eq!(at(&receiver), (8, 8, None));
        assert_eq!(receiver.progress(begun).seconds_left, Some(0));
    }

    #[test]
    fn progress_estimates_from_the_rate_since_begin() {
        let scratch = Scratch::new("progress-rate");
        let items = [file("1", "a", 100)];
        let mut receiver = Plan::new(&scratch.root, &items, 100).unwrap().begin().unwrap();
        let later = Instant::now() + Duration::from_secs(5);
        assert_eq!(receiver.progress(later).seconds_left, None, "no rate before data");
        receiver.file_start("1", 100).unwrap();
        receiver.chunk(&[0; 25]).unwrap();
        // 25 of 100 bytes in 5 s and a moment leaves three times that.
        let left = receiver.progress(later).seconds_left.unwrap();
        assert!((15..=16).contains(&left), "{left}");
    }

    #[test]
    fn a_text_is_held_in_memory_and_writes_nothing() {
        let scratch = Scratch::new("text-item");
        let items = [text("t", "Merhaba d\u{fc}nya"), link("u")];
        let mut receiver = Plan::new(&scratch.root, &items, 14).unwrap().begin().unwrap();
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);

        receiver.file_start("t", 14).unwrap();
        assert!(receiver.wants_data());
        receiver.chunk("Merhaba d\u{fc}nya".as_bytes()).unwrap();
        assert!(!receiver.wants_data());
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);

        let delivered = receiver.complete().unwrap();
        assert_eq!(delivered.texts, ["Merhaba d\u{fc}nya"]);
        assert_eq!(delivered.urls, ["https://example.com/"]);
        assert!(delivered.files.is_empty());
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);
    }

    #[test]
    fn the_shape_of_the_frames_does_not_grow_what_a_text_holds() {
        let scratch = Scratch::new("text-capacity");
        let content = "a".repeat(524_289);
        let items = [text("t", &content)];
        let mut receiver = scratch.begin(&items);
        receiver.file_start("t", content.len() as u64).unwrap();
        receiver.chunk(&content.as_bytes()[..524_288]).unwrap();
        receiver.chunk(&content.as_bytes()[524_288..]).unwrap();
        assert_eq!(receiver.complete().unwrap().texts[0].capacity(), content.len());
    }

    #[test]
    fn a_character_cut_in_two_by_frames_is_still_valid() {
        let scratch = Scratch::new("text-split");
        let content = "\u{1F600}\u{11F}";
        let items = [text("t", content)];
        let mut receiver = scratch.begin(&items);
        receiver.file_start("t", content.len() as u64).unwrap();
        for byte in content.as_bytes() {
            receiver.chunk(&[*byte]).unwrap();
        }
        assert_eq!(receiver.complete().unwrap().texts, [content]);
    }

    #[test]
    fn an_empty_text_needs_no_data() {
        let scratch = Scratch::new("text-empty");
        let items = [text("t", "")];
        let mut receiver = scratch.begin(&items);
        receiver.file_start("t", 0).unwrap();
        assert!(!receiver.wants_data());
        assert_eq!(receiver.complete().unwrap().texts, [""]);
    }

    #[test]
    fn a_text_declared_but_never_sent_cannot_complete() {
        let scratch = Scratch::new("text-missing");
        let items = [text("t", "hello"), file("1", "a.txt", 2)];
        let result = scratch.begin(&items).complete();
        assert!(matches!(result, Err(ReceiveError::MissingItem)), "{result:?}");
        assert!(scratch.temp_folders().is_empty());
    }

    #[test]
    fn texts_and_links_need_no_destination_but_files_do() {
        let scratch = Scratch::new("text-no-folder");
        let missing = scratch.root.join("missing");

        let items = [text("t", "hi"), link("u")];
        let mut receiver = Plan::new(&missing, &items, 2).unwrap().begin().unwrap();
        receiver.file_start("t", 2).unwrap();
        receiver.chunk(b"hi").unwrap();
        assert_eq!(receiver.complete().unwrap().texts, ["hi"]);
        assert!(!missing.exists());

        let items = [text("t", "hi"), file("1", "a", 1)];
        let refused = Plan::new(&missing, &items, 3).err().expect("refused");
        assert!(matches!(refused, Refusal::Volume(_)), "{refused:?}");
    }

    #[test]
    fn an_empty_plan_delivers_nothing() {
        let scratch = Scratch::new("empty-plan");
        let delivered = scratch.receive(&[link("u")]).unwrap();
        assert!(delivered.files.is_empty());
        assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0);
    }

    #[test]
    fn names_already_on_disk_get_numbered() {
        let table: &[(&str, &[&str], &str)] = &[
            ("a.txt", &["a.txt"], "a (2).txt"),
            ("a.txt", &["a.txt", "a (2).txt"], "a (3).txt"),
            ("a.txt", &["a.txt", "a (2).txt", "a (3).txt"], "a (4).txt"),
            ("archive.tar.gz", &["archive.tar.gz"], "archive.tar (2).gz"),
            (".bashrc", &[".bashrc"], ".bashrc (2)"),
            ("notes", &["notes"], "notes (2)"),
            ("a.txt", &["other.txt"], "a.txt"),
        ];
        for (sent, existing, expected) in table {
            let scratch = Scratch::new("numbered");
            for name in existing.iter() {
                fs::write(scratch.root.join(name), format!("old {name}")).unwrap();
            }
            let items = [file("1", sent, 3)];
            let delivered = scratch.receive(&items).unwrap();
            assert_eq!(delivered.files, [scratch.landed(expected)]);
            assert_eq!(fs::read(scratch.root.join(expected)).unwrap(), content_of(&items[0]));
            for name in existing.iter() {
                let kept = fs::read_to_string(scratch.root.join(name)).unwrap();
                assert_eq!(kept, format!("old {name}"), "{sent}");
            }
        }
    }

    #[test]
    fn a_name_taken_only_by_case_or_normal_form_is_still_taken_where_the_disk_says_so() {
        let scratch = Scratch::new("disk-case");
        fs::write(scratch.root.join("README.md"), "old").unwrap();
        fs::write(scratch.root.join("e\u{301}.txt"), "old").unwrap();
        let insensitive = scratch.root.join("readme.md").exists();

        scratch.receive(&[file("1", "readme.md", 3), file("2", "\u{e9}.txt", 3)]).unwrap();

        assert_eq!(fs::read(scratch.root.join("README.md")).unwrap(), b"old");
        assert_eq!(scratch.root.join("readme (2).md").exists(), insensitive);
        assert_eq!(fs::read(scratch.root.join("e\u{301}.txt")).unwrap(), b"old");
    }

    #[test]
    fn an_existing_folder_is_never_merged_into() {
        let scratch = Scratch::new("no-merge");
        fs::create_dir(scratch.root.join("Photos")).unwrap();
        fs::write(scratch.root.join("Photos/a.jpg"), "old").unwrap();
        let existing = snapshot(&scratch.root.join("Photos"));

        let items = [dir("1", "Photos"), file("2", "Photos/a.jpg", 3), file("3", "Photos/b.jpg", 3)];
        let delivered = scratch.receive(&items).unwrap();

        assert_eq!(
            delivered.files,
            [scratch.landed("Photos (2)/a.jpg"), scratch.landed("Photos (2)/b.jpg")]
        );
        assert_eq!(snapshot(&scratch.root.join("Photos")), existing);
    }

    #[test]
    fn a_file_and_a_folder_conflict_with_each_other_on_disk() {
        let scratch = Scratch::new("file-folder");
        fs::write(scratch.root.join("wasfile"), "old").unwrap();
        fs::create_dir(scratch.root.join("wasfolder")).unwrap();

        let items = [file("1", "wasfile/a.txt", 3), file("2", "wasfolder", 3)];
        let delivered = scratch.receive(&items).unwrap();

        assert_eq!(
            delivered.files,
            [scratch.landed("wasfile (2)/a.txt"), scratch.landed("wasfolder (2)")]
        );
        assert_eq!(fs::read(scratch.root.join("wasfile")).unwrap(), b"old");
        assert!(scratch.root.join("wasfolder").is_dir());
    }

    #[test]
    fn names_the_guard_assigned_stay_distinct_on_disk() {
        let scratch = Scratch::new("guard-names");
        fs::write(scratch.root.join("a.txt"), "old").unwrap();
        let items = [file("1", "a.txt", 2), file("2", "a.txt", 3), file("3", "A.txt", 4)];
        let delivered = scratch.receive(&items).unwrap();

        let mut names = delivered.files.clone();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 3);
        for (path, sent) in delivered.files.iter().zip(&items) {
            assert_eq!(fs::read(path).unwrap(), content_of(sent), "{path:?}");
        }
        assert_eq!(fs::read(scratch.root.join("a.txt")).unwrap(), b"old");
    }

    #[test]
    fn nfd_names_arrive_composed() {
        let scratch = Scratch::new("nfd");
        let delivered = scratch.receive(&[file("1", "Cafe\u{301}/Re\u{301}sume\u{301}.pdf", 3)]).unwrap();
        assert_eq!(delivered.files, [scratch.landed("Caf\u{e9}/R\u{e9}sum\u{e9}.pdf")]);
    }

    // Failures during delivery

    /// Receives `items`, then removes one entry from the temp folder, so its move fails.
    fn receive_losing(
        scratch: &Scratch,
        items: &[Item],
        lost: &str,
    ) -> Result<Delivered, ReceiveError> {
        let mut receiver = scratch.begin(items);
        for item in items.iter().filter(|item| item.kind == "file") {
            send_file(&mut receiver, item).unwrap();
        }
        let path = scratch.temp_folders().remove(0).join(lost);
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
        receiver.complete()
    }

    #[test]
    fn a_failure_partway_through_delivery_moves_everything_back() {
        let scratch = Scratch::new("rollback");
        fs::write(scratch.root.join("a.txt"), "old").unwrap();
        fs::create_dir(scratch.root.join("existing")).unwrap();
        fs::write(scratch.root.join("existing/kept.txt"), "old").unwrap();

        let items = [
            file("1", "first.txt", 3),
            file("2", "a.txt", 3),
            dir("3", "empty"),
            file("4", "folder/inner.txt", 3),
            file("5", "existing/new.txt", 3),
            file("6", "lost.txt", 3),
            file("7", "after.txt", 3),
        ];
        let result = assert_no_trace(&scratch, || receive_losing(&scratch, &items, "lost.txt"));
        assert!(matches!(result, Err(ReceiveError::Io(_))), "{result:?}");
    }

    #[test]
    fn a_failed_rename_gives_back_the_claimed_name() {
        let scratch = Scratch::new("claimed-name");
        let missing = scratch.base.join("missing");
        let result = assert_no_trace(&scratch, || place_file(&missing, &scratch.root, "a.txt"));
        assert!(matches!(result, Err(ReceiveError::Io(_))), "{result:?}");
    }

    #[test]
    fn a_failure_on_the_first_entry_leaves_no_trace() {
        let scratch = Scratch::new("rollback-first");
        fs::write(scratch.root.join("old.txt"), "old").unwrap();
        let items = [file("1", "lost.txt", 3), file("2", "after.txt", 3)];
        let result = assert_no_trace(&scratch, || receive_losing(&scratch, &items, "lost.txt"));
        assert!(matches!(result, Err(ReceiveError::Io(_))), "{result:?}");
    }

    #[test]
    fn a_failure_on_a_folder_name_moves_everything_back() {
        let scratch = Scratch::new("rollback-folder");
        let items = [file("1", "first.txt", 3), dir("2", "plain"), dir("3", "lost")];
        let result = assert_no_trace(&scratch, || receive_losing(&scratch, &items, "lost"));
        assert!(matches!(result, Err(ReceiveError::Io(_))), "{result:?}");
    }

    #[test]
    fn a_conflict_on_the_longest_name_still_lands() {
        let scratch = Scratch::new("longest-name");
        let name = format!("{}.txt", "n".repeat(251));
        let folder = "f".repeat(255);
        fs::write(scratch.root.join(&name), "old").unwrap();
        fs::create_dir(scratch.root.join(&folder)).unwrap();

        let delivered = scratch.receive(&[file("1", &name, 3), dir("2", &folder)]).unwrap();

        assert_eq!(delivered.files, [scratch.landed(&format!("{} (2).txt", "n".repeat(247)))]);
        assert!(scratch.root.join(format!("{} (2)", "f".repeat(251))).is_dir());
        assert_eq!(fs::read(scratch.root.join(&name)).unwrap(), b"old");
    }

    // Unix permission bits; see the Windows version below, which denies the folder's
    // write-attributes right instead.
    #[cfg(unix)]
    #[test]
    fn a_folder_time_failure_after_the_last_move_moves_everything_back() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = Scratch::new("rollback-time");
        fs::write(scratch.root.join("mine.txt"), "old").unwrap();
        let before = snapshot(&scratch.root);
        let items = [file("1", "first.txt", 3), timed(dir("2", "folder"), 1_000_000_000)];
        let mut receiver = scratch.begin(&items);
        send_file(&mut receiver, &items[0]).unwrap();

        // Without read permission the folder still moves, but cannot be opened for its time.
        let temp = scratch.temp_folders().remove(0);
        let folder = temp.join("folder");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o300)).unwrap();
        let result = receiver.complete();
        let moved_back = fs::metadata(&folder).is_ok();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();

        assert!(matches!(result, Err(ReceiveError::Io(_))), "{result:?}");
        assert!(moved_back);
        // The unreadable folder kept `remove_dir_all` from finishing, so temp is still here.
        fs::remove_dir_all(&temp).unwrap();
        assert_eq!(snapshot(&scratch.root), before);
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_time_failure_after_the_last_move_moves_everything_back() {
        use crate::volume::test_support::Denied;

        let scratch = Scratch::new("rollback-time");
        fs::write(scratch.root.join("mine.txt"), "old").unwrap();
        let before = snapshot(&scratch.root);
        let items = [file("1", "first.txt", 3), timed(dir("2", "folder"), 1_000_000_000)];
        let mut receiver = scratch.begin(&items);
        send_file(&mut receiver, &items[0]).unwrap();

        // Without write-attributes the folder still moves, but cannot be opened for its time.
        let temp = scratch.temp_folders().remove(0);
        let folder = temp.join("folder");
        let denied = Denied::new(&folder, "WA");
        let result = receiver.complete();
        let temp_left = temp.exists();
        drop(denied);

        assert!(matches!(result, Err(ReceiveError::Io(_))), "{result:?}");
        // Unlike an unreadable folder on Unix, this one can still be deleted, so the folder
        // moved back and went with the temp folder, and the destination is as it was.
        assert!(!temp_left);
        assert_eq!(snapshot(&scratch.root), before);
    }

    #[test]
    fn extreme_times_never_panic_and_a_failure_leaves_no_trace() {
        for mtime in [i64::MAX, i64::MIN] {
            let scratch = Scratch::new("extreme-time");
            let items = [timed(dir("1", "d"), mtime), timed(file("2", "a.txt", 1), mtime)];
            if scratch.receive(&items).is_err() {
                assert_eq!(fs::read_dir(&scratch.root).unwrap().count(), 0, "{mtime}");
            }
        }
    }

    #[test]
    fn undo_counts_what_it_could_not_move_back() {
        let scratch = Scratch::new("undo");
        let placed = scratch.root.join("placed");
        fs::write(&placed, "x").unwrap();
        let back = scratch.base.join("back");
        let unreachable = scratch.base.join("no-such-folder/back");

        assert_eq!(undo(&[(back.clone(), placed.clone())]), 0);
        assert_eq!(fs::read(&back).unwrap(), b"x");
        assert!(!placed.exists());

        fs::write(&placed, "x").unwrap();
        assert_eq!(undo(&[(unreachable, placed.clone())]), 1);
        assert!(placed.exists());
    }

    #[test]
    fn undo_runs_newest_first() {
        let scratch = Scratch::new("undo-order");
        let new = scratch.root.join("new");
        fs::write(&new, "new").unwrap();
        let (a, b) = (scratch.base.join("a"), scratch.base.join("b"));
        let moves = [(a.clone(), new.clone()), (b.clone(), new.clone())];
        assert_eq!(undo(&moves), 1);
        assert_eq!(fs::read(&b).unwrap(), b"new");
        assert!(!a.exists());
    }

    #[test]
    fn a_partial_rollback_says_so() {
        let cause = Box::new(ReceiveError::LinkOnPath);
        let err = ReceiveError::PartialRollback { cause, left_behind: 2 };
        assert!(err.to_string().contains("2 entries stayed"));
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn errors_do_not_echo_what_the_sender_sent() {
        let scratch = Scratch::new("no-echo");
        let Err(refused) = Plan::new(&scratch.root, &[file("1", "secret/../name", 1)], 1) else {
            panic!("accepted");
        };
        assert!(!refused.to_string().contains("secret"));

        let mut receiver = scratch.begin(&[file("1", "a", 1)]);
        let err = receiver.file_start("secret", 1).unwrap_err();
        assert!(!err.to_string().contains("secret"));
    }

    #[test]
    fn system_time_handles_the_extremes() {
        assert_eq!(system_time(0), Some(SystemTime::UNIX_EPOCH));
        assert_eq!(
            system_time(-1),
            SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(1))
        );
        // Whatever the platform can represent, these must not panic.
        let _ = system_time(i64::MAX);
        let _ = system_time(i64::MIN);
    }
}
