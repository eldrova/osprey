//! The file sender (docs/protocol.md sections 5.4 to 5.6a and 6, FR-14).
//!
//! This module owns the disk, not the socket. US-011 runs the session and calls it:
//!
//! 1. `expand` turns the user's files and folders into a `Manifest`, whose `items` go in Ask.
//!    `Manifest::add_text` and `Manifest::add_url` add clipboard content to any `Manifest`, and
//!    `Manifest::add_image` adds a clipboard picture to an empty one, which then takes nothing
//!    else.
//! 2. `Sender::new` after the accept.
//! 3. `Sender::step` until it returns `false`. Each call writes one frame, so the session can
//!    look for a `Cancel` and read `progress` between frames.
//! 4. The session sends `Complete`, and any error ends the transfer.
//!
//! A name the receiver's path guard would refuse is an error here, naming the file. The
//! receiver would otherwise refuse the whole Ask, and renaming the file is not the sender's
//! call. Sizes are checked again at send time, because a file can change during the wait for
//! an accept, and a frame past the declared size would abort the transfer on the far side.
//!
//! At most the start of a long text goes in Ask, and none of a short one. The text stays here
//! until `Sender::step` sends it after the accept, as data frames, like a file. An image does the
//! same, and only its size goes in Ask.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::paths::{self, PathError};
use crate::png::{self, PngError};
use crate::volume;
use crate::wire::{self, Item, Message, WireError};

/// Size of a data frame, 64 KiB. Only the last frame of a file is shorter.
///
/// The session looks for a peer's `Cancel` between frames, and a partial frame cannot be
/// interrupted, so this sets how soon either side's `Cancel` gets through on a slow link.
pub const CHUNK_SIZE: usize = 64 * 1024;

/// Why a send failed. These name local files, which are the user's own.
#[derive(Debug)]
pub enum SendError {
    /// No input was given, or every input was skipped.
    NothingToSend,
    /// An input has no final name, such as `/` or `..`.
    Unnamed(PathBuf),
    /// A name is not valid Unicode, so it cannot go in an Ask.
    NotUtf8(PathBuf),
    /// The receiver's path guard would refuse this name.
    BadName { path: PathBuf, reason: PathError },
    /// The file sizes add up to more than a `u64` holds.
    TotalTooLarge,
    /// A text is over `wire::MAX_TEXT_SIZE`. Holds its size in bytes.
    TextTooLarge(u64),
    /// The texts of one Ask add up to more than `wire::MAX_ASK_TEXT`. Holds their size in bytes.
    AskTextTooLarge(u64),
    /// A link fails `wire::is_valid_url`.
    BadUrl,
    /// An image fails `png::check`.
    BadImage(PngError),
    /// An image goes only on its own, and something else was given with it.
    ImageNotAlone,
    /// A file's size differs from the one declared in the Ask.
    SizeChanged { path: PathBuf, declared: u64, actual: u64 },
    /// Something other than a regular file now sits at this path.
    NotAFile(PathBuf),
    /// The disk refused an operation.
    Disk { path: PathBuf, source: io::Error },
    /// A frame could not be written.
    Wire(WireError),
    /// This transfer has already failed.
    Aborted,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::NothingToSend => write!(f, "nothing to send"),
            SendError::Unnamed(path) => write!(f, "{} has no name to send", path.display()),
            SendError::NotUtf8(path) => {
                write!(f, "{} cannot be sent: its name is not valid Unicode", path.display())
            }
            SendError::BadName { path, reason } => {
                write!(f, "{} cannot be sent: {reason}", path.display())
            }
            SendError::TotalTooLarge => write!(f, "the files are too large to send together"),
            SendError::TextTooLarge(size) => write!(
                f,
                "the text is too large to send: {size} bytes, and the limit is {} bytes",
                wire::MAX_TEXT_SIZE
            ),
            SendError::AskTextTooLarge(size) => write!(
                f,
                "the texts are too large to send together: {size} bytes, and the limit is {} bytes",
                wire::MAX_ASK_TEXT
            ),
            SendError::BadUrl => write!(
                f,
                "only http and https links with a host, no control or format characters and at most {} bytes can be sent",
                wire::MAX_URL_LEN
            ),
            SendError::BadImage(err) => write!(f, "the image cannot be sent: {err}"),
            SendError::ImageNotAlone => write!(f, "an image is sent on its own"),
            SendError::SizeChanged { path, declared, actual } => write!(
                f,
                "{} changed size during sending: {declared} bytes declared, {actual} found",
                path.display()
            ),
            SendError::NotAFile(path) => {
                write!(f, "{} is no longer a regular file", path.display())
            }
            SendError::Disk { path, source } => {
                write!(f, "could not read {}: {source}", path.display())
            }
            SendError::Wire(err) => write!(f, "could not send: {err}"),
            SendError::Aborted => write!(f, "the transfer has already failed"),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SendError::BadName { reason, .. } => Some(reason),
            SendError::Disk { source, .. } => Some(source),
            SendError::Wire(err) => Some(err),
            SendError::BadImage(err) => Some(err),
            _ => None,
        }
    }
}

impl From<WireError> for SendError {
    fn from(err: WireError) -> Self {
        SendError::Wire(err)
    }
}

fn disk(path: &Path) -> impl FnOnce(io::Error) -> SendError {
    let path = path.to_path_buf();
    move |source| SendError::Disk { path, source }
}

/// Where the bytes of an item are.
#[derive(Debug)]
enum Content {
    /// `name` is the last component of the wire path, in NFC.
    File { name: String, path: PathBuf },
    /// A text's UTF-8 or an image's PNG bytes, held here until they go.
    Inline(Vec<u8>),
}

/// One item that sends data: a `file`, a `text` or an `image`.
#[derive(Debug)]
struct Source {
    id: String,
    size: u64,
    content: Content,
}

/// What a transfer will send.
#[derive(Debug, Default)]
pub struct Manifest {
    items: Vec<Item>,
    /// The items with data, in Ask order, which is the order their `FileStart`s go in.
    sources: Vec<Source>,
    total_size: u64,
    /// The part of `total_size` that is text, kept under `wire::MAX_ASK_TEXT`.
    text_size: u64,
    /// The manifest holds an image, so it takes nothing more.
    image: bool,
}

fn check_text(text: &str) -> Result<(), SendError> {
    let size = text.len() as u64;
    if size == 0 {
        return Err(SendError::NothingToSend);
    }
    if size > wire::MAX_TEXT_SIZE {
        return Err(SendError::TextTooLarge(size));
    }
    Ok(())
}

/// What `Manifest::add_text` and `add_url` would refuse, for a caller that must refuse it
/// before it connects. A failed connection would otherwise hide the error the user can act on.
pub fn check_inline(texts: &[String], urls: &[String]) -> Result<(), SendError> {
    // Sizes come first, so the error for a large text does not depend on the order of the list.
    let largest = texts.iter().map(|text| text.len() as u64).max().unwrap_or(0);
    if largest > wire::MAX_TEXT_SIZE {
        return Err(SendError::TextTooLarge(largest));
    }
    let text_size = texts.iter().map(|text| text.len() as u64).sum();
    if text_size > wire::MAX_ASK_TEXT {
        return Err(SendError::AskTextTooLarge(text_size));
    }
    texts.iter().try_for_each(|text| check_text(text))?;
    if urls.iter().all(|url| wire::is_valid_url(url)) { Ok(()) } else { Err(SendError::BadUrl) }
}

/// What `Manifest::add_image` would refuse, before a connection is made. `alone` is false when
/// anything else would go with the image.
pub fn check_image(image: &[u8], alone: bool) -> Result<(), SendError> {
    png::check(image).map_err(SendError::BadImage)?;
    if alone { Ok(()) } else { Err(SendError::ImageNotAlone) }
}

impl Manifest {
    /// The items for Ask, in the order `Sender` sends them.
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The sum of all file, text and image sizes, for `Ask.total_size`.
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    /// True when this manifest is an image, which only a peer that said `media.image` takes.
    pub fn has_image(&self) -> bool {
        self.image
    }

    /// Adds a clipboard picture as PNG bytes. It goes on its own, as a clipboard holds one
    /// thing: the manifest must be empty, and it takes nothing after.
    pub fn add_image(&mut self, image: Vec<u8>) -> Result<(), SendError> {
        check_image(&image, self.items.is_empty())?;
        let size = image.len() as u64;
        self.total_size = size;
        self.image = true;
        let id = self.next_id();
        self.items.push(Item {
            id: id.clone(),
            kind: "image".into(),
            path: None,
            size: Some(size),
            content: None,
            preview: None,
            mtime: None,
        });
        self.sources.push(Source { id, size, content: Content::Inline(image) });
        Ok(())
    }

    /// Adds a text. Ask carries only the start of a long one, and no part of a short one. The
    /// text itself goes out after the accept.
    pub fn add_text(&mut self, text: String) -> Result<(), SendError> {
        check_text(&text)?;
        if self.image {
            return Err(SendError::ImageNotAlone);
        }
        let size = text.len() as u64;
        let text_size = self.text_size + size;
        if text_size > wire::MAX_ASK_TEXT {
            return Err(SendError::AskTextTooLarge(text_size));
        }
        self.total_size = self.total_size.checked_add(size).ok_or(SendError::TotalTooLarge)?;
        self.text_size = text_size;
        // A preview that held the whole text would send it before the accept.
        let preview = if text.len() <= wire::MAX_TEXT_PREVIEW {
            ""
        } else {
            &text[..text.floor_char_boundary(wire::MAX_TEXT_PREVIEW)]
        };
        let id = self.next_id();
        self.items.push(Item {
            id: id.clone(),
            kind: "text".into(),
            path: None,
            size: Some(size),
            content: None,
            preview: Some(preview.to_owned()),
            mtime: None,
        });
        self.sources.push(Source { id, size, content: Content::Inline(text.into_bytes()) });
        Ok(())
    }

    /// Adds an `http` or `https` link. It goes in Ask, because a person needs it to decide.
    pub fn add_url(&mut self, url: String) -> Result<(), SendError> {
        if !wire::is_valid_url(&url) {
            return Err(SendError::BadUrl);
        }
        if self.image {
            return Err(SendError::ImageNotAlone);
        }
        self.items.push(Item {
            id: self.next_id(),
            kind: "url".into(),
            path: None,
            size: None,
            content: Some(url),
            preview: None,
            mtime: None,
        });
        Ok(())
    }

    fn next_id(&self) -> String {
        (self.items.len() + 1).to_string()
    }

    /// Adds `path`, and queues its children in `pending` if it is a folder.
    fn add(
        &mut self,
        path: PathBuf,
        parent: Option<String>,
        pending: &mut Vec<(PathBuf, Option<String>)>,
    ) -> Result<(), SendError> {
        let Some(name) = path.file_name().filter(|name| !is_junk(name)) else {
            return Ok(());
        };
        // Not `metadata`, which would follow the link this has to skip. Windows cannot open a
        // name with a trailing dot or space through its plain path, and reads it as missing,
        // so a name the receiver would refuse is judged before a failure is reported.
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) => {
                wire_path(parent.as_deref(), name, &path)?;
                return Err(disk(&path)(err));
            }
        };
        if volume::is_link(&metadata) || !(metadata.is_dir() || metadata.is_file()) {
            // Nothing else has bytes to send, and opening a FIFO would block for good.
            return Ok(());
        }
        let wire_path = wire_path(parent.as_deref(), name, &path)?;
        let mtime = metadata.modified().ok().and_then(unix_seconds);
        let id = self.next_id();

        if metadata.is_dir() {
            self.items.push(Item {
                id,
                kind: "dir".into(),
                path: Some(wire_path.clone()),
                size: None,
                content: None,
                preview: None,
                mtime,
            });
            let mut children = Vec::new();
            for entry in fs::read_dir(&path).map_err(disk(&path))? {
                children.push(entry.map_err(disk(&path))?.path());
            }
            // `pending` is a stack, so descending here sends names in ascending order.
            children.sort_unstable_by(|a, b| b.cmp(a));
            pending.extend(children.into_iter().map(|child| (child, Some(wire_path.clone()))));
        } else {
            let size = metadata.len();
            self.total_size = self.total_size.checked_add(size).ok_or(SendError::TotalTooLarge)?;
            let file_name = wire_path.rsplit('/').next().unwrap_or_default().to_owned();
            let content = Content::File { name: file_name, path };
            self.sources.push(Source { id: id.clone(), size, content });
            self.items.push(Item {
                id,
                kind: "file".into(),
                path: Some(wire_path),
                size: Some(size),
                content: None,
                preview: None,
                mtime,
            });
        }
        Ok(())
    }
}

/// Expands the user's files and folders into a `Manifest`.
///
/// Each input arrives under its own name, and a folder keeps its structure, including empty
/// folders. Symlinks and junctions, `.DS_Store`, `._*` and anything that is neither a file
/// nor a folder are skipped, at the top level as well as inside folders.
pub fn expand<P: AsRef<Path>>(inputs: &[P]) -> Result<Manifest, SendError> {
    let mut manifest = Manifest::default();
    for input in inputs {
        // Rebuilding the path drops a trailing slash, which would make lstat follow a link.
        let path: PathBuf = input.as_ref().components().collect();
        if path.file_name().is_none() {
            return Err(SendError::Unnamed(path));
        }
        // An explicit stack, because a folder tree can be deeper than the thread's stack.
        let mut pending = vec![(path, None)];
        while let Some((path, parent)) = pending.pop() {
            manifest.add(path, parent, &mut pending)?;
        }
    }
    if manifest.items.is_empty() {
        return Err(SendError::NothingToSend);
    }
    Ok(manifest)
}

/// True for macOS metadata files, which mean nothing on the other side.
fn is_junk(name: &OsStr) -> bool {
    let name = name.as_encoded_bytes();
    name == b".DS_Store" || name.starts_with(b"._")
}

/// The wire path of `name` under `parent`, in NFC, passed through the receiver's own rules.
fn wire_path(parent: Option<&str>, name: &OsStr, path: &Path) -> Result<String, SendError> {
    let name = name.to_str().ok_or_else(|| SendError::NotUtf8(path.to_path_buf()))?;
    let joined = match parent {
        Some(parent) => format!("{parent}/{name}"),
        None => name.to_owned(),
    };
    let parts = paths::validate(&joined)
        .map_err(|reason| SendError::BadName { path: path.to_path_buf(), reason })?;
    Ok(parts.join("/"))
}

/// Whole seconds since the Unix epoch, rounded down like `stat`, so a time before 1970 stays
/// on the same second.
fn unix_seconds(time: SystemTime) -> Option<i64> {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).ok(),
        Err(before) => {
            let before = before.duration();
            let seconds = i64::try_from(before.as_secs()).ok()?;
            Some(-seconds - i64::from(before.subsec_nanos() > 0))
        }
    }
}

/// Where a transfer stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress<'a> {
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// The name of the file being sent, or the last one once all are sent. `None` before
    /// the first file, while a text is the item being sent, and when there are no files.
    pub current_name: Option<&'a str>,
    /// Estimated seconds left. `None` until there is a rate to estimate from.
    pub seconds_left: Option<u64>,
}

/// Remaining time at the average rate so far. A LAN transfer holds a steady rate, and the
/// average does not jump between chunks.
pub(crate) fn seconds_left(done: u64, total: u64, elapsed: Duration) -> Option<u64> {
    if done >= total {
        return Some(0);
    }
    if done == 0 || elapsed.is_zero() {
        return None;
    }
    let left = elapsed.as_secs_f64() * (total - done) as f64 / done as f64;
    Some(left.ceil() as u64)
}

/// The file currently being sent.
struct OpenFile {
    file: File,
    path: PathBuf,
    size: u64,
    remaining: u64,
}

/// The item currently being sent.
enum OpenItem {
    File(OpenFile),
    /// `bytes[..sent]` of a text or an image have gone out. They moved here from the manifest.
    Inline { bytes: Vec<u8>, sent: usize },
}

/// Fills `buffer` unless the reader ends first, and returns the bytes read. One `read` can
/// return less than asked, and only a file's last frame may be short.
fn read_full<R: Read>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

/// One accepted transfer in progress.
pub struct Sender {
    manifest: Manifest,
    /// The first item no `FileStart` has gone out for.
    next: usize,
    open: Option<OpenItem>,
    /// `open` is taken for each step, so it cannot answer this once a step has failed.
    in_item: bool,
    buffer: Vec<u8>,
    bytes_done: u64,
    started: Instant,
    aborted: bool,
}

impl Sender {
    /// Starts the clock for `progress`. Call this after the accept, not at the Ask, so the
    /// wait for the user does not count against the rate.
    pub fn new(manifest: Manifest, now: Instant) -> Sender {
        Sender {
            manifest,
            next: 0,
            open: None,
            in_item: false,
            buffer: vec![0; CHUNK_SIZE],
            bytes_done: 0,
            started: now,
            aborted: false,
        }
    }

    /// Writes the next frame, `FileStart` or data, and flushes it. Returns `false`, having
    /// written nothing, once every item is sent.
    ///
    /// An error ends the transfer, and every later call returns `Aborted`.
    pub fn step<W: Write>(&mut self, out: &mut W) -> Result<bool, SendError> {
        if self.aborted {
            return Err(SendError::Aborted);
        }
        let result = match self.open.take() {
            Some(OpenItem::File(open)) => self.send_chunk(open, out).map(|()| true),
            Some(OpenItem::Inline { bytes, sent }) => self.send_inline(bytes, sent, out).map(|()| true),
            None => self.start_next(out),
        };
        self.aborted = result.is_err();
        result
    }

    /// True while the receiver expects a data frame, as `Receiver::wants_data` says on the
    /// other side. Holds after a failed step too. Then the failure came before its frame,
    /// unless it is `SendError::Wire`, which leaves a frame part written.
    pub fn in_item(&self) -> bool {
        self.in_item
    }

    /// Where the transfer stands at `now`. Only flushed data frames count as done.
    pub fn progress(&self, now: Instant) -> Progress<'_> {
        let elapsed = now.saturating_duration_since(self.started);
        let bytes_total = self.manifest.total_size;
        Progress {
            bytes_done: self.bytes_done,
            bytes_total,
            current_name: self.next.checked_sub(1).and_then(|started| {
                match &self.manifest.sources[started].content {
                    Content::File { name, .. } => Some(name.as_str()),
                    Content::Inline(_) => None,
                }
            }),
            seconds_left: seconds_left(self.bytes_done, bytes_total, elapsed),
        }
    }

    fn start_next<W: Write>(&mut self, out: &mut W) -> Result<bool, SendError> {
        let Some(source) = self.manifest.sources.get_mut(self.next) else {
            return Ok(false);
        };
        let size = source.size;
        let open = match &mut source.content {
            Content::File { path, .. } => OpenItem::File(open_file(path, size)?),
            Content::Inline(bytes) => OpenItem::Inline { bytes: std::mem::take(bytes), sent: 0 },
        };

        let start = Message::FileStart { item_id: source.id.clone(), size };
        wire::write_message(out, &start)?;
        flush(out)?;
        if size > 0 {
            self.open = Some(open);
            self.in_item = true;
        }
        self.next += 1;
        Ok(true)
    }

    fn send_chunk<W: Write>(&mut self, mut open: OpenFile, out: &mut W) -> Result<(), SendError> {
        let path = &open.path;
        let wanted = open.remaining.min(CHUNK_SIZE as u64) as usize;
        let buffer = &mut self.buffer[..wanted];
        let read = read_full(&mut open.file, buffer).map_err(disk(path))?;
        if read < wanted {
            return Err(SendError::SizeChanged {
                path: path.clone(),
                declared: open.size,
                actual: open.size - open.remaining + read as u64,
            });
        }
        let remaining = open.remaining - read as u64;
        // Checked before the last frame goes out, so a changed file never arrives whole.
        if remaining == 0 && read_full(&mut open.file, &mut [0; 1]).map_err(disk(path))? > 0 {
            let actual = open.file.metadata().map_err(disk(path))?.len();
            return Err(SendError::SizeChanged {
                path: path.clone(),
                declared: open.size,
                actual: actual.max(open.size + 1),
            });
        }

        wire::write_frame(out, buffer)?;
        flush(out)?;
        self.bytes_done += read as u64;
        if remaining > 0 {
            open.remaining = remaining;
            self.open = Some(OpenItem::File(open));
        } else {
            self.in_item = false;
        }
        Ok(())
    }

    /// Frames cut a text anywhere, even inside a character. The receiver joins them first.
    fn send_inline<W: Write>(&mut self, bytes: Vec<u8>, sent: usize, out: &mut W) -> Result<(), SendError> {
        let end = bytes.len().min(sent + CHUNK_SIZE);
        wire::write_frame(out, &bytes[sent..end])?;
        flush(out)?;
        self.bytes_done += (end - sent) as u64;
        if end < bytes.len() {
            self.open = Some(OpenItem::Inline { bytes, sent: end });
        } else {
            self.in_item = false;
        }
        Ok(())
    }
}

/// Opens a file for sending, and checks it is still what the Ask declared.
fn open_file(path: &Path, size: u64) -> Result<OpenFile, SendError> {
    // `File::open` follows a link, and a link can have replaced the file since `expand`.
    if !fs::symlink_metadata(path).map_err(disk(path))?.is_file() {
        return Err(SendError::NotAFile(path.to_path_buf()));
    }
    let file = File::open(path).map_err(disk(path))?;
    let actual = file.metadata().map_err(disk(path))?.len();
    if actual != size {
        return Err(SendError::SizeChanged { path: path.to_path_buf(), declared: size, actual });
    }
    Ok(OpenFile { file, path: path.to_path_buf(), size, remaining: size })
}

fn flush<W: Write>(out: &mut W) -> Result<(), SendError> {
    out.flush().map_err(|err| SendError::Wire(WireError::Io(err)))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Cursor;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[cfg(unix)]
    use std::process::Command;

    use super::*;
    use crate::receive::{Delivered, Plan, ReceiveError};
    use crate::volume::test_support::{landed, link_folder, mtime_seconds};

    const CHUNK: usize = CHUNK_SIZE;

    /// A folder of inputs and a separate destination. Removed on drop.
    struct Scratch {
        base: PathBuf,
        source: PathBuf,
        destination: PathBuf,
    }

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let base = std::env::temp_dir().join(format!("osprey-send-{}-{test}", std::process::id()));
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

        /// `write` through the long form on Windows, which keeps a name such as `a.` or `CON`
        /// that Windows' own path clean-up would change or send to a device.
        fn write_exact(&self, relative: &str, content: &[u8]) -> PathBuf {
            let path = landed(&self.source, relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        fn folder(&self, relative: &str) -> PathBuf {
            let path = self.source.join(relative);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn time(seconds: i64) -> SystemTime {
        let offset = Duration::from_secs(seconds.unsigned_abs());
        if seconds >= 0 {
            SystemTime::UNIX_EPOCH + offset
        } else {
            SystemTime::UNIX_EPOCH - offset
        }
    }

    /// For a file or a folder. Windows needs write-attributes, and a folder handle there needs
    /// backup semantics, which is what the receiver's own call opens with.
    fn set_time(path: &Path, seconds: i64) {
        volume::open_folder_for_times(path).unwrap().set_modified(time(seconds)).unwrap();
    }

    /// Bytes with no repeats a compressor could use.
    fn noise(length: usize) -> Vec<u8> {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    /// Kind, wire path and size of every item.
    fn summary(manifest: &Manifest) -> Vec<(&str, &str, Option<u64>)> {
        let items = manifest.items().iter();
        items.map(|item| (item.kind.as_str(), item.path.as_deref().unwrap(), item.size)).collect()
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Frame {
        Start(String, u64),
        Data(Vec<u8>),
    }

    /// Decodes a sender's output. Data frames follow only after a `FileStart`.
    fn frames(stream: &[u8]) -> Vec<Frame> {
        let mut cursor = Cursor::new(stream);
        let mut found = Vec::new();
        let mut remaining = 0;
        while (cursor.position() as usize) < stream.len() {
            if remaining > 0 {
                let data = wire::read_frame(&mut cursor).unwrap();
                remaining -= data.len() as u64;
                found.push(Frame::Data(data));
            } else {
                match wire::read_message(&mut cursor).unwrap() {
                    Message::FileStart { item_id, size } => {
                        remaining = size;
                        found.push(Frame::Start(item_id, size));
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
        }
        found
    }

    fn send_all(manifest: Manifest) -> Vec<u8> {
        let mut sender = Sender::new(manifest, Instant::now());
        let mut out = Vec::new();
        while sender.step(&mut out).unwrap() {}
        out
    }

    fn data_lengths(found: &[Frame]) -> Vec<usize> {
        let data = found.iter().filter_map(|frame| match frame {
            Frame::Data(data) => Some(data.len()),
            Frame::Start(..) => None,
        });
        data.collect()
    }

    /// Plays a sender's output into the real receiver.
    fn deliver(items: &[Item], total: u64, root: &Path, stream: &[u8]) -> Result<Delivered, ReceiveError> {
        let mut receiver = Plan::new(root, items, total).unwrap().begin().unwrap();
        let mut cursor = Cursor::new(stream);
        while (cursor.position() as usize) < stream.len() {
            if receiver.wants_data() {
                receiver.chunk(&wire::read_frame(&mut cursor).unwrap())?;
            } else if let Message::FileStart { item_id, size } =
                wire::read_message(&mut cursor).unwrap()
            {
                receiver.file_start(&item_id, size)?;
            }
        }
        receiver.complete()
    }

    /// Everything under `path`: names, kinds, contents and times.
    fn snapshot(path: &Path) -> BTreeMap<PathBuf, (Option<Vec<u8>>, i64)> {
        let mut found = BTreeMap::new();
        let mut pending = vec![path.to_path_buf()];
        while let Some(current) = pending.pop() {
            let metadata = fs::symlink_metadata(&current).unwrap();
            let relative = current.strip_prefix(path).unwrap().to_path_buf();
            let mtime = mtime_seconds(&metadata);
            if metadata.is_dir() {
                found.insert(relative, (None, mtime));
                pending.extend(fs::read_dir(&current).unwrap().map(|entry| entry.unwrap().path()));
            } else {
                found.insert(relative, (Some(fs::read(&current).unwrap()), mtime));
            }
        }
        found
    }

    // Expanding inputs

    #[test]
    fn a_folder_keeps_its_structure_sizes_and_times() {
        let scratch = Scratch::new("structure");
        let album = scratch.folder("album");
        let top = scratch.write("album/top.txt", b"12345");
        let deep = scratch.write("album/nested/deeper/deep.bin", b"123");
        let zero = scratch.write("album/nested/zero.txt", b"");
        let empty = scratch.folder("album/empty");
        let deeper = scratch.source.join("album/nested/deeper");
        let nested = scratch.source.join("album/nested");
        for (path, seconds) in [
            (&top, 1_100_000_000),
            (&deep, 1_200_000_000),
            (&zero, 1_300_000_000),
            (&empty, 1_400_000_000),
            (&deeper, 1_500_000_000),
            (&nested, 1_600_000_000),
            (&album, 1_650_000_000),
        ] {
            set_time(path, seconds);
        }

        let manifest = expand(&[&album]).unwrap();

        let expected: Vec<(&str, &str, Option<u64>, i64)> = vec![
            ("dir", "album", None, 1_650_000_000),
            ("dir", "album/empty", None, 1_400_000_000),
            ("dir", "album/nested", None, 1_600_000_000),
            ("dir", "album/nested/deeper", None, 1_500_000_000),
            ("file", "album/nested/deeper/deep.bin", Some(3), 1_200_000_000),
            ("file", "album/nested/zero.txt", Some(0), 1_300_000_000),
            ("file", "album/top.txt", Some(5), 1_100_000_000),
        ];
        assert_eq!(manifest.items().len(), expected.len());
        for (index, (item, want)) in manifest.items().iter().zip(&expected).enumerate() {
            assert_eq!(item.id, (index + 1).to_string());
            assert_eq!(item.kind, want.0);
            assert_eq!(item.path.as_deref(), Some(want.1));
            assert_eq!(item.size, want.2, "{item:?}");
            assert_eq!(item.mtime, Some(want.3), "{item:?}");
            assert_eq!(item.content, None);
        }
        assert_eq!(manifest.total_size(), 8);
    }

    #[test]
    fn inputs_arrive_under_their_own_names_in_the_given_order() {
        let scratch = Scratch::new("inputs");
        let file = scratch.write("deep/down/one.txt", b"1");
        let folder = scratch.folder("far/away/folder");
        scratch.write("far/away/folder/two.txt", b"22");

        let manifest = expand(&[file, folder]).unwrap();

        assert_eq!(
            summary(&manifest),
            [
                ("file", "one.txt", Some(1)),
                ("dir", "folder", None),
                ("file", "folder/two.txt", Some(2)),
            ]
        );
        assert_eq!(manifest.total_size(), 3);
    }

    #[test]
    fn an_empty_folder_alone_can_be_sent() {
        let scratch = Scratch::new("empty-folder");
        let manifest = expand(&[scratch.folder("empty")]).unwrap();
        assert_eq!(summary(&manifest), [("dir", "empty", None)]);
        assert_eq!(manifest.total_size(), 0);
    }

    #[test]
    fn a_trailing_slash_and_a_dot_do_not_change_the_name() {
        let scratch = Scratch::new("trailing");
        scratch.write("folder/a", b"1");
        let base = scratch.source.to_string_lossy().into_owned();
        for input in [format!("{base}/folder/"), format!("{base}/folder/.")] {
            let manifest = expand(&[input]).unwrap();
            assert_eq!(summary(&manifest), [("dir", "folder", None), ("file", "folder/a", Some(1))]);
        }
    }

    #[test]
    fn links_metadata_files_and_special_files_are_skipped() {
        let scratch = Scratch::new("skips");
        let outside = scratch.base.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();

        let folder = scratch.folder("folder");
        scratch.write("folder/kept.txt", b"1");
        scratch.write("folder/.hidden", b"2");
        scratch.write("folder/.DS_Store", b"x");
        scratch.write("folder/._kept.txt", b"x");
        scratch.write("folder/._", b"x");
        scratch.write("folder/sub/.DS_Store", b"x");
        scratch.write("folder/sub/._resource", b"x");
        scratch.folder("folder/._folder");
        scratch.write("folder/._folder/inside.txt", b"x");
        link_folder(&outside, &folder.join("folder-link"));
        link_folder(&scratch.base.join("gone"), &folder.join("dangling"));
        // A file symlink needs Developer Mode on Windows, and a FIFO has no Windows form.
        #[cfg(unix)]
        {
            symlink(outside.join("secret.txt"), folder.join("file-link")).unwrap();
            let fifo = folder.join("pipe");
            assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        }

        let manifest = expand(&[folder]).unwrap();

        assert_eq!(
            summary(&manifest),
            [
                ("dir", "folder", None),
                ("file", "folder/.hidden", Some(1)),
                ("file", "folder/kept.txt", Some(1)),
                ("dir", "folder/sub", None),
            ]
        );
    }

    #[test]
    fn skipped_inputs_are_skipped_at_the_top_level_too() {
        let scratch = Scratch::new("skips-top");
        let kept = scratch.write("kept.txt", b"1");
        let ds_store = scratch.write(".DS_Store", b"x");
        let resource = scratch.write("._kept.txt", b"x");
        let folder_link = scratch.source.join("folder-link");
        link_folder(&scratch.folder("real"), &folder_link);
        // With a trailing slash, lstat would follow the link.
        let slashed = format!("{}/", folder_link.display());

        let mut inputs = vec![ds_store, resource, folder_link, PathBuf::from(slashed)];
        // A file symlink needs Developer Mode on Windows.
        #[cfg(unix)]
        {
            let link = scratch.source.join("link");
            symlink(&kept, &link).unwrap();
            inputs.push(link);
        }
        inputs.push(kept);
        assert_eq!(summary(&expand(&inputs).unwrap()), [("file", "kept.txt", Some(1))]);
    }

    #[test]
    fn nothing_left_to_send_is_an_error() {
        let scratch = Scratch::new("nothing");
        let ds_store = scratch.write(".DS_Store", b"x");
        let no_inputs: [&Path; 0] = [];
        assert!(matches!(expand(&no_inputs), Err(SendError::NothingToSend)));
        assert!(matches!(expand(&[ds_store]), Err(SendError::NothingToSend)));
    }

    #[test]
    fn an_input_with_no_name_is_an_error() {
        for input in ["", "/", ".", "..", "folder/.."] {
            let result = expand(&[input]);
            assert!(matches!(result, Err(SendError::Unnamed(_))), "{input:?}: {result:?}");
        }
    }

    #[test]
    fn a_missing_input_is_an_error_naming_it() {
        let scratch = Scratch::new("missing");
        let missing = scratch.source.join("missing.txt");
        let err = expand(&[&missing]).unwrap_err();
        assert!(matches!(err, SendError::Disk { .. }), "{err:?}");
        assert!(err.to_string().contains("missing.txt"), "{err}");
    }

    // Unix permission bits; see the Windows version below, which denies listing instead.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_read_is_an_error_not_a_gap() {
        let scratch = Scratch::new("unreadable");
        let locked = scratch.folder("folder/locked");
        scratch.write("folder/locked/a.txt", b"1");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let result = expand(&[scratch.source.join("folder")]);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(result, Err(SendError::Disk { .. })), "{result:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_that_cannot_be_read_is_an_error_not_a_gap() {
        let scratch = Scratch::new("unreadable");
        let locked = scratch.folder("folder/locked");
        scratch.write("folder/locked/a.txt", b"1");
        let denied = crate::volume::test_support::Denied::new(&locked, "RD");
        let result = expand(&[scratch.source.join("folder")]);
        drop(denied);
        assert!(matches!(result, Err(SendError::Disk { .. })), "{result:?}");
    }

    /// Each of these is legal on a Mac, and the receiver would refuse the whole Ask.
    #[test]
    fn a_name_the_receiver_would_refuse_fails_here_and_names_the_file() {
        let table = [
            ("a:b.txt", PathError::Colon),
            ("a\\b.txt", PathError::Backslash),
            ("tab\there.txt", PathError::ControlCharacter),
            ("ends in a dot.", PathError::TrailingDotOrSpace),
            ("ends in a space ", PathError::TrailingDotOrSpace),
            ("CON.txt", PathError::ReservedName),
            ("nul", PathError::ReservedName),
            // Shows as `photoexe.jpg` in Explorer and Finder.
            ("photo\u{202E}gpj.exe", PathError::FormatCharacter),
        ];
        for (name, expected) in table {
            // No Windows volume can hold these three in a name.
            let impossible = [PathError::Colon, PathError::Backslash, PathError::ControlCharacter];
            if cfg!(windows) && impossible.contains(&expected) {
                continue;
            }
            let scratch = Scratch::new("bad-names");
            scratch.write_exact(&format!("folder/{name}"), b"1");
            let result = expand(&[scratch.source.join("folder")]);
            let Err(err) = result else { panic!("{name:?} accepted") };
            assert!(
                matches!(&err, SendError::BadName { reason, .. } if *reason == expected),
                "{name:?}: {err:?}"
            );
            assert!(err.to_string().contains(name), "{err}");

            // A top-level input is judged the same way.
            let input = scratch.write_exact(name, b"1");
            assert!(matches!(expand(&[input]), Err(SendError::BadName { .. })), "{name:?}");
        }
    }

    /// `expand` runs this for every item, so this is the sender's whole check, on any disk.
    #[test]
    fn a_path_over_1024_bytes_fails_here() {
        use unicode_normalization::UnicodeNormalization;

        let check = |path: &str| {
            let (parent, name) = path.rsplit_once('/').unwrap();
            // A parent is already a wire path, while a name comes from the disk, maybe in NFD.
            let name: String = name.nfd().collect();
            wire_path(Some(&parent.nfc().collect::<String>()), OsStr::new(&name), Path::new(path))
        };
        for unit in ["a", "\u{11f}", "\u{e9}", "\u{1f600}"] {
            let longest = paths::path_of_bytes(unit, paths::MAX_PATH_BYTES);
            assert_eq!(check(&longest).unwrap(), longest);
            let over = paths::path_of_bytes(unit, paths::MAX_PATH_BYTES + 1);
            let result = check(&over);
            assert!(
                matches!(result, Err(SendError::BadName { reason: PathError::PathTooLong, .. })),
                "{unit:?}: {result:?}"
            );
        }
    }

    /// A Mac cannot reach these files: its PATH_MAX of 1024 bytes counts the scratch folder too.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_folder_with_a_path_over_1024_bytes_fails_before_ask() {
        let scratch = Scratch::new("path-limit");
        let longest = format!("top/{}", paths::path_of_bytes("\u{11f}", paths::MAX_PATH_BYTES - 4));
        scratch.write(&longest, b"1");
        let manifest = expand(&[scratch.source.join("top")]).unwrap();
        assert!(manifest.items.iter().any(|item| item.path.as_deref() == Some(longest.as_str())));

        let over = format!("top/{}", paths::path_of_bytes("\u{11f}", paths::MAX_PATH_BYTES - 3));
        let _ = fs::remove_dir_all(scratch.source.join("top"));
        scratch.write(&over, b"1");
        let result = expand(&[scratch.source.join("top")]);
        assert!(
            matches!(result, Err(SendError::BadName { reason: PathError::PathTooLong, .. })),
            "{result:?}"
        );
    }

    #[test]
    fn a_skipped_name_is_not_judged() {
        let scratch = Scratch::new("skipped-bad-name");
        let folder = scratch.folder("folder");
        #[cfg(unix)]
        {
            scratch.write("folder/._a:b", b"x");
            symlink("target", folder.join("link:name")).unwrap();
        }
        // A trailing dot is the refused name Windows can hold. `mklink` drops a trailing dot,
        // so no link with a refused name can be made here.
        #[cfg(windows)]
        scratch.write_exact("folder/._a.", b"x");
        assert_eq!(summary(&expand(&[folder]).unwrap()), [("dir", "folder", None)]);
    }

    #[test]
    fn a_name_that_is_not_unicode_is_refused() {
        #[cfg(unix)]
        let (name, junk) =
            (OsStr::from_bytes(b"caf\xE9.txt").to_owned(), OsStr::from_bytes(b"._caf\xE9").to_owned());
        // A lone surrogate is what a Windows name holds that is not Unicode.
        #[cfg(windows)]
        let (name, junk) = {
            use std::os::windows::ffi::OsStringExt;
            let wide = |text: &str| {
                let mut units: Vec<u16> = text.encode_utf16().collect();
                units.insert(units.len() - 4, 0xD800);
                std::ffi::OsString::from_wide(&units)
            };
            (wide("caf.txt"), wide("._ca.bin"))
        };
        let path = Path::new("/somewhere").join(&name);
        assert!(matches!(wire_path(None, &name, &path), Err(SendError::NotUtf8(_))));
        assert!(!is_junk(&name));
        assert!(is_junk(&junk));
    }

    #[test]
    fn decomposed_names_go_out_composed_and_still_read_from_disk() {
        let scratch = Scratch::new("nfd");
        let name = "Cafe\u{301}";
        scratch.write(&format!("{name}/Re\u{301}sume\u{301}.txt"), b"data");
        let manifest = expand(&[scratch.source.join(name)]).unwrap();
        assert_eq!(
            summary(&manifest),
            [
                ("dir", "Caf\u{e9}", None),
                ("file", "Caf\u{e9}/R\u{e9}sum\u{e9}.txt", Some(4)),
            ]
        );
        let found = frames(&send_all(manifest));
        assert_eq!(found[1], Frame::Data(b"data".to_vec()));
    }

    #[test]
    fn times_before_1970_round_down_to_their_second() {
        assert_eq!(unix_seconds(SystemTime::UNIX_EPOCH), Some(0));
        assert_eq!(unix_seconds(time(1_700_000_000)), Some(1_700_000_000));
        assert_eq!(unix_seconds(time(-86_400)), Some(-86_400));
        let half = SystemTime::UNIX_EPOCH - Duration::from_millis(1_500);
        assert_eq!(unix_seconds(half), Some(-2));
        let half = SystemTime::UNIX_EPOCH + Duration::from_millis(1_500);
        assert_eq!(unix_seconds(half), Some(1));
    }

    #[test]
    fn a_time_before_1970_comes_from_the_file() {
        let scratch = Scratch::new("old-time");
        let file = scratch.write("old.txt", b"1");
        set_time(&file, -86_400);
        let manifest = expand(&[&file]).unwrap();
        assert_eq!(manifest.items()[0].mtime, Some(-86_400));
    }

    // Sending data

    #[test]
    fn files_go_out_in_1_mib_chunks() {
        let table: &[(usize, &[usize])] = &[
            (0, &[]),
            (1, &[1]),
            (CHUNK - 1, &[CHUNK - 1]),
            (CHUNK, &[CHUNK]),
            (CHUNK + 1, &[CHUNK, 1]),
            (2 * CHUNK, &[CHUNK, CHUNK]),
            (2 * CHUNK + 7, &[CHUNK, CHUNK, 7]),
        ];
        assert_eq!(CHUNK, 65_536);
        for (size, lengths) in table {
            let scratch = Scratch::new("chunks");
            let content = noise(*size);
            let file = scratch.write("data.bin", &content);
            let manifest = expand(&[file]).unwrap();

            let found = frames(&send_all(manifest));

            assert_eq!(found[0], Frame::Start("1".into(), *size as u64), "{size}");
            assert_eq!(found.len(), 1 + lengths.len(), "{size}");
            assert_eq!(data_lengths(&found), *lengths, "{size}");
            let sent: Vec<u8> = found[1..]
                .iter()
                .flat_map(|frame| match frame {
                    Frame::Data(data) => data.clone(),
                    Frame::Start(..) => panic!("a second FileStart"),
                })
                .collect();
            assert!(sent == content, "{size}: the bytes differ");
        }
    }

    /// A compressor would shrink this to almost nothing, so equal lengths prove none ran.
    #[test]
    fn data_is_not_compressed() {
        let scratch = Scratch::new("no-compression");
        let size = 2 * CHUNK + 1;
        let file = scratch.write("zeros.bin", &vec![0u8; size]);
        let stream = send_all(expand(&[file]).unwrap());

        let found = frames(&stream);
        assert_eq!(data_lengths(&found), [CHUNK, CHUNK, 1]);
        assert!(found[1..].iter().all(|frame| match frame {
            Frame::Data(data) => data.iter().all(|byte| *byte == 0),
            Frame::Start(..) => false,
        }));
        assert!(stream.len() > size, "{}", stream.len());
    }

    #[test]
    fn every_file_gets_one_file_start_in_declared_order_and_folders_get_none() {
        let scratch = Scratch::new("order");
        scratch.write("folder/b.txt", b"bb");
        scratch.write("folder/a.txt", b"");
        scratch.folder("folder/empty");
        let last = scratch.write("last.txt", b"c");
        let manifest = expand(&[scratch.source.join("folder"), last]).unwrap();
        assert_eq!(
            summary(&manifest),
            [
                ("dir", "folder", None),
                ("file", "folder/a.txt", Some(0)),
                ("file", "folder/b.txt", Some(2)),
                ("dir", "folder/empty", None),
                ("file", "last.txt", Some(1)),
            ]
        );

        assert_eq!(
            frames(&send_all(manifest)),
            [
                Frame::Start("2".into(), 0),
                Frame::Start("3".into(), 2),
                Frame::Data(b"bb".to_vec()),
                Frame::Start("5".into(), 1),
                Frame::Data(b"c".to_vec()),
            ]
        );
    }

    #[test]
    fn a_transfer_of_empty_folders_sends_nothing() {
        let scratch = Scratch::new("no-files");
        let manifest = expand(&[scratch.folder("empty")]).unwrap();
        let now = Instant::now();
        let mut sender = Sender::new(manifest, now);
        let mut out = Vec::new();
        assert!(!sender.step(&mut out).unwrap());
        assert!(out.is_empty());
        let progress = sender.progress(now);
        assert_eq!(progress.current_name, None);
        assert_eq!(progress.seconds_left, Some(0));
    }

    #[test]
    fn stepping_after_the_end_writes_nothing() {
        let scratch = Scratch::new("after-end");
        let manifest = expand(&[scratch.write("a", b"1")]).unwrap();
        let mut sender = Sender::new(manifest, Instant::now());
        let mut out = Vec::new();
        while sender.step(&mut out).unwrap() {}
        let length = out.len();
        assert!(!sender.step(&mut out).unwrap());
        assert_eq!(out.len(), length);
    }

    // Files that change

    type Change<'a> = &'a dyn Fn(&Path);

    /// Sends `size` bytes, runs `change` after `steps` frames, and expects a size error
    /// with these sizes, leaving the sent data short of the declared size.
    fn expect_size_change(
        test: &str,
        size: usize,
        steps: usize,
        change: Change,
        actual: u64,
        lengths: &[usize],
    ) {
        let scratch = Scratch::new(test);
        let file = scratch.write("changing.bin", &noise(size));
        let manifest = expand(&[&file]).unwrap();
        let mut sender = Sender::new(manifest, Instant::now());
        let mut out = Vec::new();
        for _ in 0..steps {
            assert!(sender.step(&mut out).unwrap(), "{test}");
        }
        change(&file);

        // Bounded, so a sender that stops making progress fails here instead of hanging.
        let mut err = None;
        for _ in 0..8 {
            match sender.step(&mut out) {
                Ok(true) => {}
                Ok(false) => panic!("{test}: the change went unnoticed"),
                Err(found) => {
                    err = Some(found);
                    break;
                }
            }
        }
        let err = err.unwrap_or_else(|| panic!("{test}: the sender did not stop"));

        let SendError::SizeChanged { path, declared, actual: found } = &err else {
            panic!("{test}: {err:?}");
        };
        assert_eq!(path, &file, "{test}");
        assert_eq!(*declared, size as u64, "{test}");
        assert_eq!(*found, actual, "{test}");
        let message = err.to_string();
        assert!(message.contains("changing.bin") && message.contains("changed size"), "{message}");

        assert_eq!(data_lengths(&frames(&out)), lengths, "{test}");
        let done = sender.progress(Instant::now()).bytes_done;
        assert_eq!(done, lengths.iter().sum::<usize>() as u64, "{test}");

        // Nothing more goes out, even though the file is still there.
        let length = out.len();
        assert!(matches!(sender.step(&mut out), Err(SendError::Aborted)), "{test}");
        assert_eq!(out.len(), length, "{test}");
    }

    fn set_length(path: &Path, length: u64) {
        File::options().write(true).open(path).unwrap().set_len(length).unwrap();
    }

    #[test]
    fn a_file_that_grows_before_its_turn_fails_before_file_start() {
        let grow: Change = &|path| set_length(path, 11);
        expect_size_change("grow-before", 10, 0, grow, 11, &[]);
        let scratch = Scratch::new("grow-before-no-start");
        let file = scratch.write("a", b"12");
        let manifest = expand(&[&file]).unwrap();
        set_length(&file, 3);
        let mut out = Vec::new();
        let result = Sender::new(manifest, Instant::now()).step(&mut out);
        assert!(matches!(result, Err(SendError::SizeChanged { .. })), "{result:?}");
        assert!(out.is_empty());
    }

    #[test]
    fn a_file_that_shrinks_before_its_turn_fails() {
        let shrink: Change = &|path| set_length(path, 4);
        expect_size_change("shrink-before", 10, 0, shrink, 4, &[]);
    }

    #[test]
    fn an_empty_file_that_gains_data_fails() {
        let grow: Change = &|path| set_length(path, 1);
        expect_size_change("empty-grows", 0, 0, grow, 1, &[]);
    }

    #[test]
    fn a_file_that_shrinks_during_sending_fails() {
        // After FileStart and one chunk. The short read ends the file partway through a frame.
        let size = 3 * CHUNK;
        let cut = (CHUNK + CHUNK / 2) as u64;
        let shrink: Change = &|path| set_length(path, cut);
        expect_size_change("shrink-during", size, 2, shrink, cut, &[CHUNK]);
    }

    #[test]
    fn a_file_that_shrinks_to_a_chunk_boundary_during_sending_fails() {
        let size = 3 * CHUNK;
        let cut = CHUNK as u64;
        let shrink: Change = &|path| set_length(path, cut);
        expect_size_change("shrink-boundary", size, 2, shrink, cut, &[CHUNK]);
    }

    #[test]
    fn a_file_that_grows_during_sending_fails_before_its_last_frame() {
        let size = 2 * CHUNK + 7;
        let grown = size as u64 + 100;
        let grow: Change = &|path| set_length(path, grown);
        expect_size_change("grow-during", size, 2, grow, grown, &[CHUNK, CHUNK]);
    }

    #[test]
    fn a_file_of_whole_chunks_that_grows_fails_before_its_last_frame() {
        let size = 2 * CHUNK;
        let grown = size as u64 + 1;
        let grow: Change = &|path| set_length(path, grown);
        expect_size_change("grow-whole", size, 2, grow, grown, &[CHUNK]);
    }

    #[test]
    fn a_later_file_that_changes_stops_a_transfer_already_running() {
        let scratch = Scratch::new("later-file");
        let first = scratch.write("first", b"1");
        let second = scratch.write("second", b"2");
        let manifest = expand(&[first, second.clone()]).unwrap();
        let mut sender = Sender::new(manifest, Instant::now());
        let mut out = Vec::new();
        assert!(sender.step(&mut out).unwrap());
        assert!(sender.step(&mut out).unwrap());
        set_length(&second, 2);
        assert!(matches!(sender.step(&mut out), Err(SendError::SizeChanged { .. })));
        assert_eq!(frames(&out).len(), 2);
    }

    #[test]
    fn a_file_deleted_before_its_turn_fails_naming_it() {
        let scratch = Scratch::new("deleted");
        let file = scratch.write("gone.txt", b"1");
        let manifest = expand(&[&file]).unwrap();
        fs::remove_file(&file).unwrap();
        let mut out = Vec::new();
        let err = Sender::new(manifest, Instant::now()).step(&mut out).unwrap_err();
        assert!(matches!(err, SendError::Disk { .. }), "{err:?}");
        assert!(err.to_string().contains("gone.txt"), "{err}");
        assert!(out.is_empty());
    }

    #[test]
    fn a_link_swapped_in_before_its_turn_is_not_followed() {
        let scratch = Scratch::new("swapped");
        let secret = scratch.base.join("secret");
        fs::write(&secret, "x").unwrap();
        let file = scratch.write("a.txt", b"1");
        let manifest = expand(&[&file]).unwrap();
        fs::remove_file(&file).unwrap();
        #[cfg(unix)]
        symlink(&secret, &file).unwrap();
        // A file symlink needs Developer Mode, and a junction tests the same rule.
        #[cfg(windows)]
        link_folder(&scratch.base, &file);

        let mut out = Vec::new();
        let result = Sender::new(manifest, Instant::now()).step(&mut out);
        assert!(matches!(result, Err(SendError::NotAFile(_))), "{result:?}");
        assert!(out.is_empty());
    }

    /// Accepts `budget` bytes, then fails.
    struct Limited {
        budget: usize,
    }

    impl Write for Limited {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.budget == 0 {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let accepted = data.len().min(self.budget);
            self.budget -= accepted;
            Ok(accepted)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_write_ends_the_transfer_and_does_not_count_as_progress() {
        let scratch = Scratch::new("failed-write");
        let manifest = expand(&[scratch.write("a", b"12345")]).unwrap();
        let mut sender = Sender::new(manifest, Instant::now());
        let start_frame = {
            let start = Message::FileStart { item_id: "1".into(), size: 5 };
            let mut bytes = Vec::new();
            wire::write_message(&mut bytes, &start).unwrap();
            bytes.len()
        };
        let mut out = Limited { budget: start_frame + 6 };
        assert!(sender.step(&mut out).unwrap());
        let result = sender.step(&mut out);
        assert!(matches!(result, Err(SendError::Wire(_))), "{result:?}");
        assert_eq!(sender.progress(Instant::now()).bytes_done, 0);
        assert!(matches!(sender.step(&mut out), Err(SendError::Aborted)));
    }

    /// Returns one byte per call, with an interrupted call before each byte.
    struct Stingy {
        bytes: Vec<u8>,
        interrupt: bool,
    }

    impl Read for Stingy {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.interrupt = !self.interrupt;
            if self.interrupt {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.bytes.is_empty() {
                return Ok(0);
            }
            buffer[0] = self.bytes.remove(0);
            Ok(1)
        }
    }

    #[test]
    fn short_and_interrupted_reads_still_fill_the_frame() {
        let mut full = [0; 3];
        let mut reader = Stingy { bytes: b"abcde".to_vec(), interrupt: false };
        assert_eq!(read_full(&mut reader, &mut full).unwrap(), 3);
        assert_eq!(&full, b"abc");

        let mut longer = [0; 8];
        let mut reader = Stingy { bytes: b"abcde".to_vec(), interrupt: false };
        assert_eq!(read_full(&mut reader, &mut longer).unwrap(), 5);
        assert_eq!(&longer[..5], b"abcde");
    }

    /// Counts flushes, so a test can see each frame is pushed out.
    #[derive(Default)]
    struct Counting {
        bytes: Vec<u8>,
        flushes: usize,
    }

    impl Write for Counting {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    #[test]
    fn every_frame_is_flushed() {
        let scratch = Scratch::new("flush");
        let manifest = expand(&[scratch.write("a", &noise(CHUNK + 1))]).unwrap();
        let mut sender = Sender::new(manifest, Instant::now());
        let mut out = Counting::default();
        for flushes in 1..=3 {
            assert!(sender.step(&mut out).unwrap());
            assert_eq!(out.flushes, flushes);
        }
        assert!(!sender.step(&mut out).unwrap());
        assert_eq!(out.flushes, 3);
    }

    // Progress

    #[test]
    fn seconds_left_follows_the_average_rate() {
        const S: fn(u64) -> Duration = Duration::from_secs;
        assert_eq!(seconds_left(0, 100, S(5)), None);
        assert_eq!(seconds_left(50, 100, Duration::ZERO), None);
        assert_eq!(seconds_left(50, 100, S(5)), Some(5));
        assert_eq!(seconds_left(25, 100, S(5)), Some(15));
        assert_eq!(seconds_left(75, 100, S(9)), Some(3));
        assert_eq!(seconds_left(99, 100, S(1)), Some(1), "rounds up");
        assert_eq!(seconds_left(100, 100, S(5)), Some(0));
        assert_eq!(seconds_left(0, 0, S(5)), Some(0));
        assert_eq!(seconds_left(1, u64::MAX, S(1_000_000)), Some(u64::MAX), "saturates");
    }

    #[test]
    fn progress_reports_bytes_name_and_time_left_after_every_frame() {
        let scratch = Scratch::new("progress");
        scratch.write("album/one.bin", &noise(CHUNK + 10));
        scratch.write("album/two.bin", &noise(10));
        let manifest = expand(&[scratch.source.join("album")]).unwrap();
        let total = (CHUNK + 20) as u64;
        assert_eq!(manifest.total_size(), total);

        let start = Instant::now();
        let later = start + Duration::from_secs(10);
        let mut sender = Sender::new(manifest, start);
        let mut out = Vec::new();

        let expect = |done: u64, name: Option<&'static str>, left: Option<u64>| Progress {
            bytes_done: done,
            bytes_total: total,
            current_name: name,
            seconds_left: left,
        };

        assert_eq!(sender.progress(later), expect(0, None, None));

        sender.step(&mut out).unwrap();
        assert_eq!(sender.progress(later), expect(0, Some("one.bin"), None));

        sender.step(&mut out).unwrap();
        let done = CHUNK as u64;
        let left = (10.0 * 20.0 / CHUNK as f64).ceil() as u64;
        assert_eq!(sender.progress(later), expect(done, Some("one.bin"), Some(left)));

        sender.step(&mut out).unwrap();
        let done = (CHUNK + 10) as u64;
        assert_eq!(sender.progress(later), expect(done, Some("one.bin"), Some(1)));

        sender.step(&mut out).unwrap();
        assert_eq!(sender.progress(later), expect(done, Some("two.bin"), Some(1)));

        sender.step(&mut out).unwrap();
        assert_eq!(sender.progress(later), expect(total, Some("two.bin"), Some(0)));

        assert!(!sender.step(&mut out).unwrap());
        assert_eq!(sender.progress(later), expect(total, Some("two.bin"), Some(0)));
    }

    #[test]
    fn a_clock_reading_before_the_start_does_not_panic() {
        let scratch = Scratch::new("clock");
        let manifest = expand(&[scratch.write("a", b"12")]).unwrap();
        let later = Instant::now() + Duration::from_secs(5);
        let sender = Sender::new(manifest, later);
        assert_eq!(sender.progress(Instant::now()).seconds_left, None);
    }

    // Against the real receiver

    #[test]
    fn a_tree_arrives_intact_through_the_real_receiver() {
        let scratch = Scratch::new("round-trip");
        let album = scratch.folder("album");
        scratch.write("album/large.bin", &noise(2 * CHUNK + 7));
        scratch.write("album/whole.bin", &noise(CHUNK));
        scratch.write("album/zero.txt", b"");
        scratch.write("album/.hidden", b"kept");
        scratch.write("album/nested/deeper/deep.txt", b"deep");
        scratch.folder("album/empty");
        scratch.folder("album/nested/empty too");

        let timed = [
            ("album/large.bin", 1_100_000_000),
            ("album/whole.bin", 1_150_000_000),
            ("album/zero.txt", 1_200_000_000),
            ("album/.hidden", -86_400),
            ("album/nested/deeper/deep.txt", 1_250_000_000),
            ("album/nested/deeper", 1_300_000_000),
            ("album/nested/empty too", 1_350_000_000),
            ("album/nested", 1_400_000_000),
            ("album/empty", 1_450_000_000),
            ("album", 1_500_000_000),
        ];
        let set_times = || {
            for (relative, seconds) in timed {
                set_time(&scratch.source.join(relative), seconds);
            }
        };
        set_times();
        let expected = snapshot(&album);

        // Junk comes after the snapshot, so equality below proves none of it arrives.
        scratch.write("album/.DS_Store", b"x");
        scratch.write("album/._large.bin", b"x");
        link_folder(&album, &album.join("loop"));
        // A file symlink needs Developer Mode on Windows.
        #[cfg(unix)]
        symlink(album.join("zero.txt"), album.join("nested/link.txt")).unwrap();
        set_times();

        let manifest = expand(&[&album]).unwrap();
        let items = manifest.items().to_vec();
        let total = manifest.total_size();
        let stream = send_all(manifest);

        deliver(&items, total, &scratch.destination, &stream).unwrap();

        assert!(snapshot(&scratch.destination.join("album")) == expected, "the trees differ");
        assert_eq!(fs::read_dir(&scratch.destination).unwrap().count(), 1);
    }

    #[test]
    fn single_files_and_a_folder_arrive_side_by_side() {
        let scratch = Scratch::new("round-trip-mixed");
        let one = scratch.write("elsewhere/one.txt", b"one");
        let two = scratch.write("other/two.txt", b"two");
        let folder = scratch.folder("folder");
        scratch.write("folder/three.txt", b"three");

        let manifest = expand(&[one, two, folder]).unwrap();
        let items = manifest.items().to_vec();
        let total = manifest.total_size();
        let stream = send_all(manifest);
        let delivered = deliver(&items, total, &scratch.destination, &stream).unwrap();

        let destination = &scratch.destination;
        assert_eq!(
            delivered.files,
            [
                landed(destination, "one.txt"),
                landed(destination, "two.txt"),
                landed(destination, "folder/three.txt"),
            ]
        );
        assert_eq!(fs::read(destination.join("folder/three.txt")).unwrap(), b"three");
    }

    #[test]
    fn a_transfer_cut_short_by_a_change_never_completes_at_the_receiver() {
        let scratch = Scratch::new("round-trip-changed");
        let file = scratch.write("a.bin", &noise(2 * CHUNK));
        let manifest = expand(&[&file]).unwrap();
        let items = manifest.items().to_vec();
        let total = manifest.total_size();
        let mut sender = Sender::new(manifest, Instant::now());
        let mut out = Vec::new();
        sender.step(&mut out).unwrap();
        sender.step(&mut out).unwrap();
        set_length(&file, 2 * CHUNK as u64 + 1);
        assert!(sender.step(&mut out).is_err());

        let result = deliver(&items, total, &scratch.destination, &out);
        assert!(matches!(result, Err(ReceiveError::ShortItem)), "{result:?}");
        assert_eq!(fs::read_dir(&scratch.destination).unwrap().count(), 0);
    }

    #[test]
    fn in_item_follows_what_the_receiver_expects_frame_by_frame() {
        let scratch = Scratch::new("in-item");
        scratch.write("folder/a-empty", b"");
        scratch.write("folder/b-whole", &vec![1; CHUNK]);
        scratch.write("folder/c-two", &vec![2; CHUNK + 1]);
        let input = scratch.write("folder/d-small", b"xyz").parent().unwrap().to_path_buf();
        let manifest = expand(&[&input]).unwrap();
        let root = scratch.destination.clone();
        let plan = Plan::new(root, manifest.items(), manifest.total_size());
        let mut receiver = plan.expect("plan").begin().expect("begin");

        let mut sender = Sender::new(manifest, Instant::now());
        assert!(!sender.in_item());
        let mut steps = 0;
        loop {
            let mut frame = Vec::new();
            let more = sender.step(&mut frame).unwrap();
            if !more {
                break;
            }
            let mut reader = Cursor::new(frame);
            if receiver.wants_data() {
                receiver.chunk(&wire::read_frame(&mut reader).unwrap()).unwrap();
            } else {
                let Message::FileStart { item_id, size } = wire::read_message(&mut reader).unwrap() else {
                    panic!("expected FileStart");
                };
                receiver.file_start(&item_id, size).unwrap();
            }
            assert_eq!(sender.in_item(), receiver.wants_data(), "after step {steps}");
            steps += 1;
        }
        assert_eq!(steps, 8);
    }

    fn with_text(text: &str) -> Manifest {
        let mut manifest = Manifest::default();
        manifest.add_text(text.to_owned()).unwrap();
        manifest
    }

    #[test]
    fn a_text_at_the_limit_is_taken_and_one_byte_more_is_refused_with_a_clear_error() {
        let limit = wire::MAX_TEXT_SIZE as usize;
        let manifest = with_text(&"a".repeat(limit));
        assert_eq!(manifest.total_size(), limit as u64);

        let mut manifest = Manifest::default();
        let err = manifest.add_text("a".repeat(limit + 1)).unwrap_err();
        assert!(matches!(err, SendError::TextTooLarge(size) if size == limit as u64 + 1), "{err:?}");
        assert_eq!(
            err.to_string(),
            "the text is too large to send: 1048577 bytes, and the limit is 1048576 bytes"
        );
        assert!(manifest.items().is_empty());
        assert_eq!(manifest.total_size(), 0);
    }

    #[test]
    fn the_texts_of_an_ask_stop_at_their_shared_limit() {
        let mib = wire::MAX_TEXT_SIZE as usize;
        let mut manifest = Manifest::default();
        for _ in 0..4 {
            manifest.add_text("a".repeat(mib)).unwrap();
        }
        assert_eq!(manifest.total_size(), wire::MAX_ASK_TEXT);

        let err = manifest.add_text("a".to_owned()).unwrap_err();
        assert!(matches!(err, SendError::AskTextTooLarge(4_194_305)), "{err:?}");
        assert_eq!(
            err.to_string(),
            "the texts are too large to send together: 4194305 bytes, and the limit is 4194304 bytes"
        );
        assert_eq!(manifest.items().len(), 4);
        assert_eq!(manifest.total_size(), wire::MAX_ASK_TEXT);

        let mut texts = vec!["a".repeat(mib); 4];
        assert!(check_inline(&texts, &[]).is_ok());
        texts.push("a".to_owned());
        assert!(matches!(check_inline(&texts, &[]), Err(SendError::AskTextTooLarge(4_194_305))));

        let empty_first = [String::new(), "a".repeat(mib + 1)];
        assert!(matches!(check_inline(&empty_first, &[]), Err(SendError::TextTooLarge(_))));
    }

    #[test]
    fn an_empty_text_is_nothing_to_send() {
        let err = Manifest::default().add_text(String::new()).unwrap_err();
        assert!(matches!(err, SendError::NothingToSend), "{err:?}");
    }

    #[test]
    fn a_preview_is_empty_for_a_short_text_and_else_the_start_cut_on_a_character_boundary() {
        let ascii = "a".repeat(255);
        let table = [
            ("short".to_owned(), String::new()),
            ("a".repeat(255), String::new()),
            ("a".repeat(256), String::new()),
            ("\u{11F}".repeat(128), String::new()),
            ("a".repeat(257), "a".repeat(256)),
            ("\u{11F}".repeat(129), "\u{11F}".repeat(128)),
            (format!("{ascii}\u{11F}"), ascii.clone()),
            (format!("{ascii}\u{1F600}"), ascii.clone()),
            (format!("{}\u{1F600}", "a".repeat(254)), "a".repeat(254)),
            (format!("{}\u{1F600}", "a".repeat(252)), String::new()),
            (format!("{}\u{1F600}b", "a".repeat(252)), format!("{}\u{1F600}", "a".repeat(252))),
        ];
        for (text, preview) in table {
            let manifest = with_text(&text);
            let item = &manifest.items()[0];
            assert_eq!(item.preview.as_deref(), Some(preview.as_str()));
            assert_eq!(item.size, Some(text.len() as u64));
            assert_eq!((item.kind.as_str(), &item.path, &item.content), ("text", &None, &None));
        }
    }

    #[test]
    fn a_link_goes_in_the_ask_and_sends_no_frames() {
        let mut manifest = Manifest::default();
        manifest.add_url("https://example.com/a".to_owned()).unwrap();
        let item = &manifest.items()[0];
        assert_eq!(item.content.as_deref(), Some("https://example.com/a"));
        assert_eq!((item.kind.as_str(), &item.size, &item.preview), ("url", &None, &None));
        assert_eq!(manifest.total_size(), 0);
        assert!(send_all(manifest).is_empty());
    }

    #[test]
    fn only_web_links_can_be_added() {
        let too_long = format!("https://{}", "a".repeat(wire::MAX_URL_LEN));
        for url in ["ftp://example.com", "file:///etc/hosts", "javascript:alert(1)", "example.com", &too_long] {
            let mut manifest = Manifest::default();
            let err = manifest.add_url(url.to_owned()).unwrap_err();
            assert!(matches!(err, SendError::BadUrl), "{err:?}");
            assert_eq!(
                err.to_string(),
                "only http and https links with a host, no control or format characters and at most 2048 bytes can be sent"
            );
            assert!(manifest.items().is_empty());
        }
    }

    #[test]
    fn text_goes_out_in_chunks_after_its_file_start_and_in_ask_order() {
        let scratch = Scratch::new("text-frames");
        let input = scratch.write("a.txt", b"abc");
        let text = "x".repeat(2 * CHUNK + 1);
        let mut manifest = expand(&[&input]).unwrap();
        manifest.add_url("https://example.com/".to_owned()).unwrap();
        manifest.add_text(text.clone()).unwrap();
        assert_eq!(manifest.total_size(), 3 + text.len() as u64);
        let ids: Vec<&str> = manifest.items().iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["1", "2", "3"]);

        let found = frames(&send_all(manifest));
        assert!(matches!(&found[0], Frame::Start(id, 3) if id == "1"));
        assert!(matches!(&found[2], Frame::Start(id, size) if id == "3" && *size == text.len() as u64));
        assert_eq!(data_lengths(&found), [3, CHUNK, CHUNK, 1]);
    }

    #[test]
    fn progress_counts_text_and_names_only_files() {
        let scratch = Scratch::new("text-progress");
        let input = scratch.write("a.txt", b"abc");
        let mut manifest = expand(&[&input]).unwrap();
        manifest.add_text("hello".to_owned()).unwrap();

        let now = Instant::now();
        let mut sender = Sender::new(manifest, now);
        let mut sink = Vec::new();
        let mut seen = Vec::new();
        while sender.step(&mut sink).unwrap() {
            let progress = sender.progress(now);
            seen.push((progress.bytes_done, progress.current_name.map(str::to_owned)));
        }
        let name = Some("a.txt".to_owned());
        assert_eq!(seen, [(0, name.clone()), (3, name), (3, None), (8, None)]);
    }

    #[test]
    fn an_image_goes_alone_after_its_file_start_and_arrives_in_memory() {
        let scratch = Scratch::new("image-receiver");
        let mut image = png::header_for_tests(800, 600);
        image.resize(CHUNK + 10, 0xAB);
        let mut manifest = Manifest::default();
        manifest.add_image(image.clone()).unwrap();
        assert!(manifest.has_image());
        let item = &manifest.items()[0];
        assert_eq!((item.kind.as_str(), item.size), ("image", Some(image.len() as u64)));
        assert_eq!((&item.path, &item.preview, &item.content, &item.mtime), (&None, &None, &None, &None));
        assert_eq!(manifest.total_size(), image.len() as u64);
        let (items, total) = (manifest.items().to_vec(), manifest.total_size());
        let stream = send_all(manifest);
        let found = frames(&stream);
        assert!(matches!(&found[0], Frame::Start(id, size) if id == "1" && *size == image.len() as u64));
        assert_eq!(data_lengths(&found), [CHUNK, 10]);

        let root = scratch.destination.clone();
        let delivered = deliver(&items, total, &root, &stream).unwrap();
        assert_eq!(delivered.image.as_deref(), Some(&image[..]));
        assert!(delivered.files.is_empty() && delivered.texts.is_empty());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0, "nothing on the disk, not even a temp folder");
    }

    #[test]
    fn an_image_takes_nothing_beside_it_and_must_be_a_png() {
        let png = || png::header_for_tests(4, 4);
        let mut text_first = with_text("a");
        assert!(matches!(text_first.add_image(png()), Err(SendError::ImageNotAlone)));
        let mut image_first = Manifest::default();
        image_first.add_image(png()).unwrap();
        assert!(matches!(image_first.add_text("a".to_owned()), Err(SendError::ImageNotAlone)));
        assert!(matches!(image_first.add_url("https://a.example/".to_owned()), Err(SendError::ImageNotAlone)));
        assert!(matches!(image_first.add_image(png()), Err(SendError::ImageNotAlone)));
        assert_eq!(image_first.items().len(), 1);
        let mut jpeg = png();
        jpeg[..3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
        let err = Manifest::default().add_image(jpeg).unwrap_err();
        assert!(matches!(err, SendError::BadImage(png::PngError::NotPng)), "{err:?}");
        assert_eq!(err.to_string(), "the image cannot be sent: the image is not a PNG");
        assert!(check_image(&png(), true).is_ok());
        assert!(matches!(check_image(&png(), false), Err(SendError::ImageNotAlone)));
    }

    #[test]
    fn a_receiver_refuses_image_bytes_that_are_no_png() {
        let scratch = Scratch::new("image-bad");
        let mut manifest = Manifest::default();
        manifest.add_text("x".repeat(100)).unwrap();
        let stream = send_all(manifest);
        // The same bytes declared as an image.
        let item = Item {
            id: "1".into(),
            kind: "image".into(),
            path: None,
            size: Some(100),
            content: None,
            preview: None,
            mtime: None,
        };
        let err = deliver(&[item], 100, &scratch.destination, &stream).unwrap_err();
        assert!(matches!(err, ReceiveError::BadImage(png::PngError::NotPng)), "{err:?}");
    }

    #[test]
    fn text_and_links_arrive_through_the_real_receiver_with_nothing_on_disk() {
        let scratch = Scratch::new("text-receiver");
        let text = "\u{1F600}".repeat(CHUNK);
        let mut manifest = Manifest::default();
        manifest.add_text(text.clone()).unwrap();
        manifest.add_url("http://example.com/".to_owned()).unwrap();
        let (items, total) = (manifest.items().to_vec(), manifest.total_size());

        let root = scratch.destination.clone();
        let delivered = deliver(&items, total, &root, &send_all(manifest)).unwrap();

        assert_eq!(delivered.texts, [text]);
        assert_eq!(delivered.urls, ["http://example.com/"]);
        assert!(delivered.files.is_empty());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn in_item_follows_a_text_frame_by_frame() {
        let manifest = with_text(&"x".repeat(CHUNK + 1));
        let mut sender = Sender::new(manifest, Instant::now());
        let mut sink = Vec::new();
        let mut states = Vec::new();
        while sender.step(&mut sink).unwrap() {
            states.push(sender.in_item());
        }
        assert_eq!(states, [true, true, false]);
    }

    #[test]
    fn in_item_survives_a_failed_step() {
        let scratch = Scratch::new("in-item-failure");
        let input = scratch.write("shrinks", &vec![1; 2 * CHUNK]);
        let mut sender = Sender::new(expand(&[&input]).unwrap(), Instant::now());
        let mut out = Vec::new();
        sender.step(&mut out).unwrap();
        sender.step(&mut out).unwrap();
        assert!(sender.in_item());

        File::options().write(true).open(&input).unwrap().set_len(CHUNK as u64).unwrap();
        let length = out.len();
        assert!(matches!(sender.step(&mut out), Err(SendError::SizeChanged { .. })));
        assert!(sender.in_item(), "the receiver still expects data");
        assert_eq!(out.len(), length, "the failed step wrote nothing");
    }
}
