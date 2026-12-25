//! Receiving on Windows, the twin of `ReceiveFlow.swift`, `IncomingModel` and the notification
//! rules of `SendCoordinator.swift` and `AskNotifier.swift` on macOS. Nothing here touches the
//! OS: `apps/windows` feeds it the engine's events, the clock and the clipboard's answer, and
//! acts on what it returns.
//!
//! Every path in an Ask is a peer's relative name, so nothing here reads the disk for one. Peer
//! text reaches the panel only as `PeerText`.

use std::path::{Path, PathBuf};

use crate::glyph::Glyph;
use crate::language::Language;
use crate::format::NumberStyle;
use crate::panel::{self, Device, DeviceKind, DeviceStatus, Direction, Face, Incoming, Outcome,
    Panel, Phase, Transfer};
use crate::peer::{PeerText, device_name};
use crate::send::{self, Kind};
use crate::table::Key;

/// How long an Ask must be on show before the panel takes a press for it. The next Ask has its
/// buttons in the same place, so the second click of a double click would answer an Ask nobody
/// read, and a sender can withdraw one to put another under a waiting cursor. A link waits as
/// long: a short transfer ends at once, with Open where Accept just was.
pub const READING_TIME_MS: u64 = 500;

/// The bytes `Manifest::add_text` leaves of a longer text: 256, less at most 3 for a character
/// it would split. A peer writes this field, so a shorter one, or one that draws nothing, says
/// nothing about the text and counts as no preview.
const PREVIEW_BYTES: usize = 253;

/// Enough for three lines of the widest text. A name cut at its tail loses its extension, which
/// may be all a person has to judge the file by.
const SHOWN_CHARACTERS: usize = 48;
const SHOWN_TAIL: usize = 16;

/// One item of an Ask, as `osprey_core::wire::Item` carries it. All of it is peer text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AskItem {
    pub kind: String,
    pub path: Option<String>,
    pub content: Option<String>,
    pub preview: Option<String>,
}

/// An Ask from the engine, with what the app knows besides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ask {
    pub id: u64,
    /// The fingerprint TLS verified.
    pub device_id: String,
    pub sender_name: String,
    /// The core's `trust` is `paired`. False for a peer in its 10-minute mode, which can take
    /// the name of a paired device.
    pub paired: bool,
    pub items: Vec<AskItem>,
    pub total_size: u64,
    /// The app holds a preview image it could read.
    pub preview: bool,
    /// The sender's device row's kind, when discovery lists it.
    pub kind: Option<DeviceKind>,
}

/// What the Incoming state and its toast show. Built once, with no disk access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingModel {
    pub id: u64,
    pub device_id: String,
    pub sender: PeerText,
    pub kind: DeviceKind,
    /// The kinds of the top-level entries, which the summary counts.
    pub kinds: Vec<Kind>,
    pub total_size: u64,
    pub paired: bool,
    pub preview: bool,
    /// 1 to 3.
    pub tiles: u8,
    /// The front tile's glyph when there is no preview.
    pub icon: Glyph,
    /// A text's start, a link or a single name, to judge the Ask by.
    pub line: Option<PeerText>,
    /// The Ask holds nothing readable of at least one text, and accepting puts text nobody saw
    /// on the clipboard (FR-17).
    pub unseen_text: bool,
    /// One entry, so the warning needs to say no more than that it is not on show.
    pub only_text: bool,
}

/// One top-level entry of an Ask.
struct Entry {
    kind: Kind,
    name: Option<String>,
}

impl IncomingModel {
    pub fn new(ask: &Ask) -> IncomingModel {
        let entries = top_level(&ask.items);
        let kinds: Vec<Kind> = entries.iter().map(|entry| entry.kind).collect();
        IncomingModel {
            id: ask.id,
            device_id: ask.device_id.clone(),
            sender: device_name([ask.sender_name.as_str()], &ask.device_id),
            kind: ask.kind.unwrap_or(DeviceKind::Laptop),
            total_size: ask.total_size,
            paired: ask.paired,
            preview: ask.preview,
            tiles: entries.len().clamp(1, 3) as u8,
            icon: match kinds.first() {
                Some(Kind::Folder) => Glyph::Folder,
                Some(Kind::Text) => Glyph::Text,
                Some(Kind::Link) => Glyph::Link,
                _ => Glyph::File,
            },
            line: line(&ask.items, &entries),
            unseen_text: ask
                .items
                .iter()
                .any(|item| item.kind == "text" && readable_start(item).is_none()),
            only_text: entries.len() == 1,
            kinds,
        }
    }

    pub fn summary(&self, language: Language, numbers: &NumberStyle) -> String {
        send::summary(&self.kinds, language, numbers)
    }

    /// The app's own warning, in the app's own voice, for the panel and the toast.
    pub fn warning(&self, language: Language) -> Option<String> {
        if !self.unseen_text {
            return None;
        }
        let key = if self.only_text { Key::IncomingTextUnseen } else { Key::IncomingSomeTextUnseen };
        Some(key.text(language).to_owned())
    }

    /// The line under the summary: the size, and whether the sender is paired.
    pub fn size_line(&self, language: Language, numbers: &NumberStyle) -> Option<String> {
        panel::size_line(self.total_size, self.paired, language, numbers)
    }

    pub fn panel(&self, language: Language, numbers: &NumberStyle) -> Incoming {
        Incoming {
            sender: self.sender.clone(),
            kind: self.kind,
            summary: self.summary(language, numbers),
            size: self.total_size,
            paired: self.paired,
            tiles: self.tiles,
            face: if self.preview { Face::Preview } else { Face::Kind(self.icon) },
            line: self.line.clone(),
            warning: self.warning(language),
        }
    }
}

/// An Ask lists a folder's contents one by one, so what a person sent is the distinct first
/// components. Kinds come from the name, since nothing is on this disk yet.
fn top_level(items: &[AskItem]) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut folders: Vec<&str> = Vec::new();
    for item in items {
        match item.kind.as_str() {
            "text" => entries.push(Entry { kind: Kind::Text, name: None }),
            "url" => entries.push(Entry { kind: Kind::Link, name: None }),
            "image" => entries.push(Entry { kind: Kind::Image, name: None }),
            kind => {
                let Some(path) = item.path.as_deref() else {
                    continue;
                };
                let mut parts = path.splitn(2, '/');
                let Some(first) = parts.next().filter(|first| !first.is_empty()) else {
                    continue;
                };
                if kind == "dir" || parts.next().is_some() {
                    if !folders.contains(&first) {
                        folders.push(first);
                        entries.push(Entry { kind: Kind::Folder, name: Some(first.to_owned()) });
                    }
                } else {
                    let kind = Kind::of(Path::new(path), false);
                    entries.push(Entry { kind, name: Some(path.to_owned()) });
                }
            }
        }
    }
    entries
}

/// The start of a longer text, when the Ask holds a readable one. A short text has an empty
/// preview, since a preview would hold all of it before the accept, so this tests the text,
/// not the field.
fn readable_start(item: &AskItem) -> Option<&str> {
    let preview = item.preview.as_deref()?;
    (preview.len() >= PREVIEW_BYTES && !PeerText::new(preview).is_empty()).then_some(preview)
}

/// A preview is the start of something longer, so it ends in an ellipsis wherever its lines end.
fn line(items: &[AskItem], entries: &[Entry]) -> Option<PeerText> {
    let start = items.iter().filter(|item| item.kind == "text").find_map(readable_start);
    if let Some(start) = start {
        return Some(PeerText::new(&format!("{start}\u{2026}")));
    }
    if let Some(link) = items.iter().find(|item| item.kind == "url").and_then(|item| item.content.as_deref()) {
        return Some(PeerText::left_to_right(&shown_link(link)));
    }
    let [Entry { name: Some(name), .. }] = entries else {
        return None;
    };
    let line = PeerText::left_to_right(&shown_name(name));
    (!line.is_empty()).then_some(line)
}

/// A long name keeps its extension in view.
pub fn shown_name(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= SHOWN_CHARACTERS {
        return name.to_owned();
    }
    let front: String = chars[..SHOWN_CHARACTERS - SHOWN_TAIL - 1].iter().collect();
    let back: String = chars[chars.len() - SHOWN_TAIL..].iter().collect();
    format!("{front}\u{2026}{back}")
}

/// A long link keeps the end of its host, since that is where it goes. The host ends at the
/// characters `wire::is_valid_url` ends it at, and at a backslash, as in a browser.
pub fn shown_link(link: &str) -> String {
    let chars: Vec<char> = link.chars().collect();
    let Some(scheme_end) = link.find("://").map(|at| link[..at].chars().count() + 3) else {
        return link.to_owned();
    };
    if chars.len() <= SHOWN_CHARACTERS {
        return link.to_owned();
    }
    let rest = &chars[scheme_end..];
    let end = rest.iter().position(|c| "/\\?#".contains(*c)).unwrap_or(rest.len());
    let host_room = SHOWN_CHARACTERS - SHOWN_TAIL;
    let host: String = if end > host_room {
        let tail: String = rest[end - (host_room - 1)..end].iter().collect();
        format!("\u{2026}{tail}")
    } else {
        rest[..end].iter().collect()
    };
    let path = &rest[end..];
    let host_count = host.chars().count();
    let path_room = SHOWN_TAIL.max(SHOWN_CHARACTERS.saturating_sub(host_count + scheme_end));
    let tail: String = if path.len() > path_room {
        let kept: String = path[..path_room - 1].iter().collect();
        format!("{kept}\u{2026}")
    } else {
        path.iter().collect()
    };
    let scheme: String = chars[..scheme_end].iter().collect();
    format!("{scheme}{host}{tail}")
}

/// A link that arrived, on its way to a person's click (FR-17). The core already refuses these
/// links, and this holds without it: what is shown must name the host Open goes to. A backslash
/// reads as a slash in a browser, a `user@` part puts a host a person reads first in front of
/// the real one, and a non-ASCII authority can hold a lookalike slash or letter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceivedLink {
    pub url: String,
    pub shown: PeerText,
}

impl ReceivedLink {
    pub fn new(link: &str) -> Option<ReceivedLink> {
        let (scheme, rest) = link.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = if authority.starts_with('[') {
            authority.split_inclusive(']').next().unwrap_or("")
        } else {
            authority.split(':').next().unwrap_or("")
        };
        let ok = (scheme == "http" || scheme == "https")
            && !link.contains('\\')
            && authority.is_ascii()
            && !authority.contains('@')
            && !host.is_empty()
            && !link.chars().any(|c| c.is_whitespace() || c.is_control());
        ok.then(|| ReceivedLink {
            url: link.to_owned(),
            shown: PeerText::left_to_right(&shown_link(link)),
        })
    }
}

/// Where accepted files land.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    /// The Downloads known folder, whose name follows the panel's language.
    pub downloads: bool,
}

impl Folder {
    /// The folder a person chose in settings while it is still a folder, else Downloads, else
    /// `fallback`. A folder that is gone would refuse every Ask before anyone saw it.
    ///
    /// A folder `refused` names is passed over as a gone one is: the app refuses the folder its
    /// own exe sits in, since Windows loads a DLL from there before its own copy, so a peer could
    /// deliver `dwmapi.dll` beside the exe and run code in it at the next start, elevated in the
    /// copy that adds the firewall rule. An exe left in Downloads is the common case.
    pub fn choose(
        chosen: Option<PathBuf>,
        downloads: Option<PathBuf>,
        fallback: PathBuf,
        is_dir: impl Fn(&Path) -> bool,
        refused: impl Fn(&Path) -> bool,
    ) -> Folder {
        if let Some(chosen) = chosen.filter(|chosen| is_dir(chosen) && !refused(chosen)) {
            let downloads = downloads.as_deref() == Some(chosen.as_path());
            return Folder { path: chosen, downloads };
        }
        match downloads.filter(|downloads| !refused(downloads)) {
            Some(path) => Folder { path, downloads: true },
            None => Folder { path: fallback, downloads: false },
        }
    }

    /// What a person reads for it.
    pub fn name(&self, language: Language) -> String {
        if self.downloads {
            return Key::DoneDownloads.text(language).to_owned();
        }
        // Split by hand, so the Mac tests read a Windows path as Windows does.
        let whole = self.path.to_string_lossy();
        let trimmed = whole.trim_end_matches(['\\', '/']);
        match trimmed.rsplit(['\\', '/']).next() {
            Some(last) if !last.is_empty() => last.to_owned(),
            _ => whole.into_owned(),
        }
    }
}

/// Whether two Windows paths name the same folder, compared as text: without case, with either
/// slash, with or without trailing separators and the `\\?\` or `\\?\UNC\` long form. The app
/// resolves both first (`std::fs::canonicalize`), so links and short names are gone by then.
/// Folding with `to_uppercase` can match two names NTFS keeps apart, which only refuses more.
/// An empty path names no folder.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    fn plain(path: &Path) -> String {
        let path = path.to_string_lossy().replace('/', "\\");
        let path = match path.strip_prefix(r"\\?\UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
        };
        path.trim_end_matches('\\').chars().flat_map(char::to_uppercase).collect()
    }
    let (a, b) = (plain(a), plain(b));
    !a.is_empty() && a == b
}

/// The receive folder setting's file: the path on one line. None when it holds none.
pub fn read_folder_setting(text: &str) -> Option<PathBuf> {
    let line = text.lines().next()?.trim_end_matches('\r');
    (!line.trim().is_empty()).then(|| PathBuf::from(line))
}

/// What the panel should do about a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Something needs a person, so the panel opens by itself, without the focus.
    Attention,
    Quiet,
    /// An Ask or a transfer left and has nothing to say.
    Gone,
}

/// How a receive ended, from the engine's `ended` event.
#[derive(Clone, Copy, Debug)]
pub struct Ending<'a> {
    pub id: u64,
    /// `done`, `declined`, `timed_out`, `cancelled` or `failed`.
    pub state: &'a str,
    pub reason: Option<&'a str>,
    /// Files or folders reached the destination.
    pub files: bool,
    pub texts: &'a [String],
    pub urls: &'a [String],
    /// An image came: whether the app got it onto the clipboard. The app writes it before
    /// this, as it does a text, and off the UI thread, since it decodes the image first.
    pub image_copied: Option<bool>,
}

#[derive(Clone, Debug)]
struct Running {
    ask: IncomingModel,
    folder: Folder,
    cancelling: bool,
    /// None until the core's first progress, which comes after the accept.
    progress: Option<Progress>,
}

impl Running {
    fn new(ask: IncomingModel, folder: Folder) -> Running {
        Running { ask, folder, cancelling: false, progress: None }
    }
}

/// The last progress of a running receive, as the core's `progress` event has it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Progress {
    done: u64,
    total: u64,
    /// The item in flight, cleaned and left to right. A peer chose it. The panel cuts it to
    /// fit, and reads it whole.
    item: Option<PeerText>,
    seconds_left: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Result_ {
    Received { files: bool, copied: bool },
    /// The sender cancelled.
    Stopped,
    Failed(Reason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Storage,
    Key(Key),
}

/// A result a person has not closed.
#[derive(Clone, Debug)]
struct Finished {
    id: u64,
    ask: IncomingModel,
    folder: Folder,
    result: Result_,
    /// One shows at a time, so a press opens the link a person can read.
    links: Vec<ReceivedLink>,
    /// The panel closed on this, so it no longer stands in the way of a person's next send.
    kept: bool,
}

/// Every incoming transfer, from its Ask to the result a person closes. A send can run beside
/// these, and the core runs up to 16 sessions, so this keeps lists. The panel shows one thing.
#[derive(Clone, Debug, Default)]
pub struct Flow {
    /// Where the next Ask lands. An earlier one keeps the folder it started with.
    pub folder: Folder,
    /// Oldest first, each with the folder the core had when it came. Each has its 60 s.
    asks: Vec<(IncomingModel, Folder)>,
    /// The Ask in front and since when it shows.
    front: Option<(u64, u64)>,
    running: Vec<Running>,
    results: Vec<Finished>,
    /// The link on show, by transfer and links left, and when it came up.
    link_on_show: Option<(u64, usize, u64)>,
    /// A kept link gave way to a send.
    link_behind: bool,
}

impl Flow {
    /// The Asks waiting for an answer, oldest first.
    pub fn asks(&self) -> impl Iterator<Item = &IncomingModel> {
        self.asks.iter().map(|(ask, _)| ask)
    }

    /// A receive with this id was accepted and runs, so what it brings may be copied.
    pub fn is_running(&self, id: u64) -> bool {
        self.running.iter().any(|running| running.ask.id == id)
    }

    pub fn has_result(&self) -> bool {
        !self.results.is_empty()
    }

    /// Anything to show: an Ask, a result or a running transfer.
    pub fn has_shown(&self) -> bool {
        !self.asks.is_empty() || !self.results.is_empty() || !self.running.is_empty()
    }

    /// The result on show has a link left, which only a person can open, so closing the panel
    /// must not lose it.
    pub fn shows_link(&self) -> bool {
        self.results.first().is_some_and(|result| !result.links.is_empty())
    }

    /// The result on show outlived a panel close for its link, and no Ask is in front of it.
    pub fn link_kept(&self) -> bool {
        self.asks.is_empty() && self.shows_link() && self.results[0].kept
    }

    /// The folder Open Folder shows.
    pub fn shown_folder(&self) -> &Folder {
        self.results.first().map_or(&self.folder, |result| &result.folder)
    }

    /// The tray ring for the receive the panel would show, 0 to 1, empty until its first
    /// progress, or None when nothing is being received.
    pub fn ring(&self) -> Option<f32> {
        let running = self.running.first()?;
        Some(running.progress.as_ref().map_or(0.0, |p| send::fraction(p.done, p.total)))
    }

    fn note_front(&mut self, now: u64) {
        let first = self.asks.first().map(|(ask, _)| ask.id);
        if first != self.front.map(|(id, _)| id) {
            self.front = first.map(|id| (id, now));
        }
        self.note_link(now);
    }

    fn note_link(&mut self, now: u64) {
        let link = match (self.asks.is_empty(), self.results.first()) {
            (true, Some(result)) if !result.links.is_empty() => Some((result.id, result.links.len())),
            _ => None,
        };
        match link {
            None => self.link_on_show = None,
            Some((id, left)) => {
                if self.link_on_show.map(|(shown, count, _)| (shown, count)) != Some((id, left)) {
                    self.link_on_show = Some((id, left, now));
                }
            }
        }
    }

    /// The core's `ask`.
    pub fn ask(&mut self, ask: IncomingModel, now: u64) -> Change {
        self.asks.push((ask, self.folder.clone()));
        self.note_front(now);
        Change::Attention
    }

    /// The core's `auto_accepted`: data follows and nobody is asked.
    pub fn auto_accepted(&mut self, ask: IncomingModel) -> Change {
        self.running.push(Running::new(ask, self.folder.clone()));
        Change::Quiet
    }

    /// The core's `progress` for a receive. Only a running receive takes one: an id no `ask` or
    /// `auto_accepted` gave, an Ask still waiting and a receive that ended are ignored, since
    /// any peer can cause events. Returns whether what the panel or the ring show changed, which
    /// only the receive in front can do.
    pub fn progress(
        &mut self,
        id: u64,
        done: u64,
        total: u64,
        current_name: Option<&str>,
        seconds_left: Option<u64>,
    ) -> bool {
        let Some(index) = self.running.iter().position(|running| running.ask.id == id) else {
            return false;
        };
        let item = current_name
            .map(PeerText::left_to_right)
            .filter(|item| !item.is_empty());
        let next = Some(Progress { done, total, item, seconds_left });
        let running = &mut self.running[index];
        let changed = running.progress != next;
        running.progress = next;
        changed && index == 0
    }

    /// A press on the panel. Returns what to tell the core and the change, or None for a
    /// press on an Ask that is not in front or came before the reading time.
    pub fn press(&mut self, id: u64, accept: bool, now: u64) -> Option<Change> {
        let (front, since) = self.front?;
        if front != id || now.saturating_sub(since) < READING_TIME_MS {
            return None;
        }
        self.answer(id, accept, now)
    }

    /// An answer from the panel or a toast. A toast stays until it is answered, so it needs no
    /// reading time. None for an Ask that is gone or already answered: the core is told nothing.
    pub fn answer(&mut self, id: u64, accept: bool, now: u64) -> Option<Change> {
        let index = self.asks.iter().position(|(ask, _)| ask.id == id)?;
        let (ask, folder) = self.asks.remove(index);
        if accept {
            self.running.push(Running::new(ask, folder));
        }
        self.note_front(now);
        Some(if accept { Change::Quiet } else { Change::Gone })
    }

    /// Cancel on the transfer on show. Returns the id to cancel; its `ended` closes it.
    pub fn cancel(&mut self) -> Option<u64> {
        if !self.asks.is_empty() || !self.results.is_empty() {
            return None;
        }
        let running = self.running.first_mut()?;
        running.cancelling = true;
        Some(running.ask.id)
    }

    /// A press on Open: gives up the link on show, for the caller to open. Too soon after the
    /// link came up, it gives nothing.
    pub fn open_link(&mut self, now: u64) -> Option<String> {
        let (_, _, since) = self.link_on_show?;
        if now.saturating_sub(since) < READING_TIME_MS {
            return None;
        }
        let link = self.results[0].links.remove(0);
        self.note_link(now);
        Some(link.url)
    }

    /// Close on the result on show.
    pub fn dismiss(&mut self, now: u64) {
        if !self.results.is_empty() {
            self.results.remove(0);
            self.note_link(now);
        }
    }

    /// The panel closed with no Ask on show. A link is the one thing a close must not lose, and
    /// closing never answers an Ask.
    pub fn panel_closed(&mut self, now: u64) {
        if !self.asks.is_empty() || self.results.is_empty() {
            return;
        }
        if self.shows_link() {
            self.results[0].kept = true;
        } else {
            self.dismiss(now);
        }
    }

    /// Whether the panel shows receiving rather than sending. A kept link can wait for days, so
    /// it gives way to what a person starts: a send and its result, or files waiting for a
    /// device. When it comes back, the wait for Open starts over, since a full-width Close was
    /// just under the cursor.
    pub fn shows_over(&mut self, send: &send::Coordinator, now: u64) -> bool {
        let behind = self.link_kept() && (send.flow.status().is_some() || send.has_pending());
        if self.link_behind && !behind {
            self.link_on_show = None;
            self.note_link(now);
        }
        self.link_behind = behind;
        self.has_shown() && !behind
    }

    /// The text `ended` would put on the clipboard: that of a running receive that finished,
    /// a line apart. The app writes it before `ended`, with no state of this held, since a
    /// clipboard call can wait on another program, and passes the answer through `copy`.
    pub fn copies(&self, end: &Ending) -> Option<String> {
        let running = self.running.iter().any(|running| running.ask.id == end.id);
        (running && end.state == "done" && !end.texts.is_empty()).then(|| end.texts.join("\n"))
    }

    /// The core's `ended` for a receive. An id that no `ask` or `auto_accepted` gave is an Ask
    /// refused before anyone was asked; any peer can cause those, so they reach no one. `copy`
    /// puts accepted text on the clipboard and says whether it got there.
    pub fn ended(&mut self, end: &Ending, now: u64, copy: impl FnOnce(&str) -> bool)
        -> Option<Change> {
        if let Some(index) = self.asks.iter().position(|(ask, _)| ask.id == end.id) {
            // The 60 s ran out, or the sender stopped asking.
            self.asks.remove(index);
            self.note_front(now);
            return Some(Change::Gone);
        }
        let index = self.running.iter().position(|running| running.ask.id == end.id)?;
        let running = self.running.remove(index);
        let done = end.state == "done";
        // Both apps send one text at a time. Text from another peer is kept whole, a line
        // apart, because a paste takes only the first item of a clipboard with several. An
        // image comes alone, and the app has already tried to copy it.
        let copied = done
            && match end.image_copied {
                Some(copied) => copied,
                None => !end.texts.is_empty() && copy(&end.texts.join("\n")),
            };
        let result = match end.state {
            "done" => Result_::Received { files: end.files, copied },
            "cancelled" if end.reason == Some("version") => {
                Result_::Failed(Reason::Key(Key::FailedVersion))
            }
            "cancelled" if running.cancelling => return Some(Change::Gone),
            "cancelled" => Result_::Stopped,
            "declined" | "timed_out" => return Some(Change::Gone),
            _ if end.reason == Some("insufficient_storage") => Result_::Failed(Reason::Storage),
            _ => Result_::Failed(Reason::Key(send::reason_key(end.reason))),
        };
        let links = if done { end.urls.iter().filter_map(|url| ReceivedLink::new(url)).collect() } else { Vec::new() };
        self.results.push(Finished {
            id: end.id,
            ask: running.ask,
            folder: running.folder,
            result,
            links,
            kept: false,
        });
        self.note_link(now);
        Some(Change::Attention)
    }

    /// The Asks a toast should stand for: each one while nobody can see the panel, because it
    /// is closed or the screen is locked, as macOS's `updateNotifications` has it.
    pub fn toasts(&self, panel_seen: bool) -> Vec<u64> {
        if panel_seen { Vec::new() } else { self.asks().map(|ask| ask.id).collect() }
    }

    /// An Ask comes first, because it runs out. A result comes before a running transfer, or it
    /// could be gone before anyone read it.
    pub fn panel(&self, language: Language, numbers: &NumberStyle) -> Option<Panel> {
        if let Some((ask, _)) = self.asks.first() {
            return Some(Panel::Incoming(ask.panel(language, numbers)));
        }
        if let Some(result) = self.results.first() {
            let summary = result.ask.summary(language, numbers);
            return Some(Panel::Done(match &result.result {
                Result_::Received { files, copied } => Outcome::Received {
                    summary,
                    folder: files.then(|| result.folder.name(language)),
                    copied: *copied,
                    link: result.links.first().map(|link| link.shown.clone()),
                    peer: result.ask.sender.clone(),
                },
                Result_::Stopped => {
                    let title = Key::EndedCancelled.text(language).to_owned();
                    Outcome::Stopped { whole: title.clone(), title, summary }
                }
                Result_::Failed(reason) => Outcome::Failed {
                    reason: match reason {
                        Reason::Storage => {
                            let size = crate::format::size(result.ask.total_size, language, numbers);
                            Key::FailedInsufficientStorage.filled(language, &[("size", &size)])
                        }
                        Reason::Key(key) => key.text(language).to_owned(),
                    },
                    // A receiver cannot start a transfer again.
                    can_retry: false,
                },
            }));
        }
        let running = self.running.first()?;
        let summary = running.ask.summary(language, numbers);
        let phase = match &running.progress {
            None => Phase::Receiving { summary },
            // The name sits in a left-to-right isolate inside the sentence, so a right-to-left
            // name cannot turn its extension round or move the words beside it.
            Some(progress) => Phase::Moving {
                direction: Direction::Receive,
                item: progress.item.as_ref().map_or(summary, PeerText::isolated),
                done: progress.done,
                total: progress.total,
                seconds_left: progress.seconds_left,
            },
        };
        Some(Panel::Transfer(Transfer {
            device: Device {
                key: 0,
                name: running.ask.sender.clone(),
                kind: running.ask.kind,
                status: DeviceStatus::Paired,
            },
            phase,
        }))
    }
}

/// The app id toasts go under, which the Start menu shortcut carries. The macOS bundle id.
pub const APP_ID: &str = "com.eldrova.osprey";

/// What a click on a toast means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    Answer { id: u64, accept: bool },
    /// The toast itself: open the panel.
    Open,
}

const ARGUMENTS_TAG: &str = "osprey";

/// A toast's arguments for `action` on Ask `id`. The engine numbers transfers from 1 on each
/// run, so `launch`, a value of this run, keeps a toast of an earlier run from answering
/// another Ask.
fn arguments(launch: &str, id: u64, action: &str) -> String {
    format!("{ARGUMENTS_TAG};{launch};{id};{action}")
}

/// The meaning of a toast's arguments, None for those of another run or another app.
pub fn activation(arguments: &str, launch: &str) -> Option<Activation> {
    let mut parts = arguments.split(';');
    let (tag, run, id, action) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || tag != ARGUMENTS_TAG || run != launch {
        return None;
    }
    let id: u64 = id.parse().ok()?;
    match action {
        "accept" => Some(Activation::Answer { id, accept: true }),
        "decline" => Some(Activation::Answer { id, accept: false }),
        "open" => Some(Activation::Open),
        _ => None,
    }
}

/// `text` made safe inside an XML attribute or element: the five special characters escaped,
/// and the characters XML 1.0 forbids dropped, so peer text can neither add an element nor make
/// the document fail to load.
pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(' '),
            c if c < ' ' || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

/// The toast for an Ask: the sender, what it wants to send, and its size line, or the warning
/// about unseen text with the size line under it as attribution, with Decline and Accept, as the panel's Incoming state. Both buttons bring the
/// app to the front, which on a locked PC needs it unlocked, as macOS's Accept needs.
pub fn toast_xml(ask: &IncomingModel, launch: &str, language: Language, numbers: &NumberStyle)
    -> String {
    let wants = Key::IncomingWantsToSend.filled(language, &[("summary", &ask.summary(language, numbers))]);
    let size = ask.size_line(language, numbers);
    let mut texts = format!("<text>{}</text><text>{}</text>", xml_escape(ask.sender.plain()),
        xml_escape(&wants));
    // ToastGeneric shows three plain lines and drops the rest, so with a warning the size line,
    // which says whether the sender is paired, goes in the attribution line under them.
    match (ask.warning(language), size) {
        (Some(warning), size) => {
            texts.push_str(&format!("<text>{}</text>", xml_escape(&warning)));
            if let Some(size) = size {
                texts.push_str(&format!("<text placement=\"attribution\">{}</text>",
                    xml_escape(&size)));
            }
        }
        (None, Some(size)) => texts.push_str(&format!("<text>{}</text>", xml_escape(&size))),
        (None, None) => {}
    }
    let action = |key: Key, name: &str| {
        format!("<action content=\"{}\" arguments=\"{}\" activationType=\"foreground\"/>",
            xml_escape(key.text(language)), xml_escape(&arguments(launch, ask.id, name)))
    };
    format!(
        "<toast launch=\"{}\" duration=\"long\"><visual><binding template=\"ToastGeneric\">{texts}\
         </binding></visual><actions>{}{}</actions></toast>",
        xml_escape(&arguments(launch, ask.id, "open")),
        action(Key::IncomingDecline, "decline"),
        action(Key::IncomingAccept, "accept"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> AskItem {
        AskItem { kind: "file".into(), path: Some(path.into()), ..AskItem::default() }
    }

    fn folder(path: &str) -> AskItem {
        AskItem { kind: "dir".into(), path: Some(path.into()), ..AskItem::default() }
    }

    fn text(preview: &str) -> AskItem {
        AskItem { kind: "text".into(), preview: Some(preview.into()), ..AskItem::default() }
    }

    fn link(url: &str) -> AskItem {
        AskItem { kind: "url".into(), content: Some(url.into()), ..AskItem::default() }
    }

    fn ask(id: u64, items: Vec<AskItem>) -> Ask {
        Ask {
            id,
            device_id: "ab".repeat(32),
            sender_name: "MacBook Air".into(),
            paired: true,
            items,
            total_size: 1_000,
            preview: false,
            kind: None,
        }
    }

    fn model(items: Vec<AskItem>) -> IncomingModel {
        IncomingModel::new(&ask(1, items))
    }

    fn en(model: &IncomingModel) -> String {
        model.summary(Language::En, &NumberStyle::default())
    }

    #[test]
    fn a_folders_files_count_as_one_folder() {
        let model = model(vec![folder("Photos"), file("Photos/a.jpg"), file("Photos/b/c.jpg")]);
        assert_eq!(en(&model), "1 folder");
        assert_eq!(model.icon, Glyph::Folder);
        // A folder with no entry of its own still counts once.
        let model = self::model(vec![file("Trip/a.jpg"), file("Trip/b.jpg")]);
        assert_eq!(en(&model), "1 folder");
    }

    #[test]
    fn kinds_come_from_the_name() {
        assert_eq!(en(&model(vec![file("a.JPG"), file("b.heic")])), "2 photos");
        assert_eq!(en(&model(vec![file("a.mov")])), "1 video");
        assert_eq!(en(&model(vec![file("a.pdf"), file("b.jpg")])), "2 items");
    }

    #[test]
    fn the_stack_stops_at_three() {
        let items = (0..7).map(|n| file(&format!("{n}.jpg"))).collect();
        assert_eq!(model(items).tiles, 3);
        assert_eq!(model(vec![file("a.jpg")]).tiles, 1);
    }

    /// The story's note: a short text's preview is an empty string, not a missing field.
    #[test]
    fn a_short_text_has_no_line_and_shows_kind_size_and_the_warning() {
        let model = model(vec![text("")]);
        assert_eq!(model.line, None);
        assert!(model.unseen_text);
        assert_eq!(en(&model), "1 text");
        assert_eq!(model.icon, Glyph::Text);
        assert_eq!(model.warning(Language::En).as_deref(), Some(Key::IncomingTextUnseen.text(Language::En)));
        let panel = model.panel(Language::En, &NumberStyle::default());
        assert_eq!(panel.face, Face::Kind(Glyph::Text));
        assert_eq!(panel.size, 1_000);
    }

    #[test]
    fn a_long_text_shows_its_start() {
        let start = "x".repeat(256);
        let model = model(vec![text(&start)]);
        assert_eq!(model.line.as_ref().unwrap().plain(), format!("{start}\u{2026}"));
        assert!(!model.unseen_text);
        assert_eq!(model.warning(Language::En), None);
    }

    #[test]
    fn a_preview_that_says_nothing_counts_as_none() {
        for preview in ["short", &" ".repeat(256), &"\u{200B}".repeat(90)] {
            let model = model(vec![text(preview)]);
            assert_eq!(model.line, None, "{preview:?}");
            assert!(model.unseen_text);
        }
    }

    #[test]
    fn one_previewed_text_does_not_hide_an_unseen_one_beside_it() {
        let model = model(vec![text(&"x".repeat(256)), text("")]);
        assert!(model.unseen_text);
        assert_eq!(model.warning(Language::En).as_deref(),
            Some(Key::IncomingSomeTextUnseen.text(Language::En)));
    }

    #[test]
    fn a_link_shows_left_to_right_and_one_file_its_name() {
        let model = model(vec![link("https://example.com/a")]);
        assert_eq!(model.line.as_ref().unwrap().isolated(), "\u{2066}https://example.com/a\u{2069}");
        let model = self::model(vec![file("\u{05D0}report.exe")]);
        assert_eq!(model.line.as_ref().unwrap().isolated(), "\u{2066}\u{05D0}report.exe\u{2069}");
        assert_eq!(self::model(vec![file("a"), file("b")]).line, None);
    }

    #[test]
    fn a_long_name_keeps_its_real_extension_in_view() {
        let name = format!("{}.pdf.exe", "a".repeat(60));
        let shown = shown_name(&name);
        assert_eq!(shown.chars().count(), SHOWN_CHARACTERS);
        assert!(shown.ends_with(".pdf.exe"), "{shown}");
    }

    #[test]
    fn a_long_link_keeps_the_end_of_its_host() {
        let host = format!("{}.evil.example", "good.com.".repeat(6));
        let shown = shown_link(&format!("https://{host}/path"));
        assert!(shown.starts_with("https://\u{2026}"), "{shown}");
        assert!(shown.contains("evil.example/path"), "{shown}");
        let short = "https://example.com/a?b=c";
        assert_eq!(shown_link(short), short);
        let long_path = shown_link("https://example.com/a/rather/long/path/to/something?with=a&query=string");
        assert!(long_path.starts_with("https://example.com/"), "{long_path}");
        assert!(long_path.ends_with('\u{2026}'), "{long_path}");
    }

    #[test]
    fn a_blank_sender_falls_back_to_the_id() {
        let mut blank = ask(1, vec![file("a")]);
        blank.sender_name = "\u{202E} \u{200B}".into();
        assert_eq!(IncomingModel::new(&blank).sender.plain(), "abababab");
    }

    #[test]
    fn a_link_with_no_size_says_only_when_unpaired() {
        let mut links = ask(1, vec![link("https://example.com")]);
        links.total_size = 0;
        let numbers = NumberStyle::default();
        assert_eq!(IncomingModel::new(&links).size_line(Language::En, &numbers), None);
        links.paired = false;
        assert_eq!(IncomingModel::new(&links).size_line(Language::En, &numbers).as_deref(),
            Some(Key::IncomingNotPaired.text(Language::En)));
    }

    #[test]
    fn only_a_web_link_gets_an_open_button() {
        for bad in ["javascript:alert(1)", "file:///C:/Windows", "https://good.com@evil.com/",
            "https://evil.com\\@good.com/", "http:///path", "https://exa mple.com",
            "https://ex\u{0430}mple.com/", "ftp://example.com"]
        {
            assert_eq!(ReceivedLink::new(bad), None, "{bad}");
        }
        for good in ["https://example.com", "HTTP://Example.com:8080/a?b#c", "https://[::1]/",
            "https://example.com/\u{0448}"]
        {
            assert!(ReceivedLink::new(good).is_some(), "{good}");
        }
    }

    #[test]
    fn a_chosen_folder_takes_over_and_a_gone_one_falls_back() {
        let downloads = PathBuf::from(r"C:\Users\a\Downloads");
        let chosen = PathBuf::from(r"D:\In");
        let none = |_: &Path| false;
        let folder =
            Folder::choose(Some(chosen.clone()), Some(downloads.clone()), "x".into(), |_| true, none);
        assert_eq!(folder, Folder { path: chosen.clone(), downloads: false });
        assert_eq!(folder.name(Language::En), "In");
        assert_eq!(Folder { path: r"\\nas\share\".into(), downloads: false }.name(Language::En), "share");
        let folder = Folder::choose(Some(chosen), Some(downloads.clone()), "x".into(), |_| false, none);
        assert_eq!(folder, Folder { path: downloads.clone(), downloads: true });
        assert_eq!(folder.name(Language::Tr), Key::DoneDownloads.text(Language::Tr));
        let folder = Folder::choose(None, None, "fallback".into(), |_| true, none);
        assert_eq!(folder.path, PathBuf::from("fallback"));
        assert_eq!(read_folder_setting("D:\\In\r\n"), Some(PathBuf::from("D:\\In")));
        assert_eq!(read_folder_setting("  \n"), None);
        assert_eq!(read_folder_setting(""), None);
    }

    #[test]
    fn the_exe_folder_never_receives() {
        let downloads = PathBuf::from(r"C:\Users\a\Downloads");
        let fallback = PathBuf::from(r"C:\Users\a\AppData\Local\Osprey\received");
        // The exe left in Downloads, as canonicalize gives it back, and Downloads as the shell
        // names it.
        let exe = Path::new(r"\\?\C:\Users\a\downloads");
        let refused = |folder: &Path| same_folder(folder, exe);
        let folder = Folder::choose(None, Some(downloads.clone()), fallback.clone(), |_| true, refused);
        assert_eq!(folder, Folder { path: fallback.clone(), downloads: false });
        assert_eq!(folder.name(Language::En), "received");
        // Picked in settings: passed over as a gone folder is, and Downloads too.
        let folder = Folder::choose(
            Some(r"c:/users/A/Downloads/".into()), Some(downloads.clone()), fallback.clone(),
            |_| true, refused);
        assert_eq!(folder.path, fallback);
        // An exe elsewhere refuses its own folder only, and Downloads takes over.
        let exe = Path::new(r"D:\Tools");
        let refused = |folder: &Path| same_folder(folder, exe);
        let folder = Folder::choose(
            Some(r"D:\TOOLS\".into()), Some(downloads.clone()), fallback.clone(), |_| true, refused);
        assert_eq!(folder, Folder { path: downloads.clone(), downloads: true });
        for other in [r"D:\Tools\In", r"D:\", r"D:\Tools2"] {
            let folder = Folder::choose(
                Some(other.into()), Some(downloads.clone()), fallback.clone(), |_| true, refused);
            assert_eq!(folder.path, PathBuf::from(other), "{other}");
        }
    }

    #[test]
    fn folders_compare_as_windows_paths() {
        let same = |a: &str, b: &str| same_folder(Path::new(a), Path::new(b));
        assert!(same(r"C:\Users\a\Downloads", r"\\?\C:\Users\a\Downloads"));
        assert!(same(r"C:\Users\a\Downloads", r"c:\users\A\DOWNLOADS"));
        assert!(same(r"C:\Users\a\Downloads\\", "C:/Users/a/Downloads"));
        assert!(same(r"\\?\UNC\nas\share\in", r"\\NAS\share\in\"));
        assert!(same(r"C:\Kullanıcılar\Şule", r"c:\KULLANICILAR\şule"));
        assert!(same(r"C:\", r"\\?\C:\"));
        assert!(!same(r"C:\Users\a\Downloads", r"C:\Users\a\Downloads\In"));
        assert!(!same(r"C:\Users\a\Downloads\In", r"C:\Users\a\Downloads"));
        assert!(!same(r"C:\Users\a\Downloads", r"D:\Users\a\Downloads"));
        assert!(!same("", ""));
        assert!(!same(r"\", r"\"));
    }

    // The flow.

    fn end<'a>(id: u64, state: &'a str, reason: Option<&'a str>) -> Ending<'a> {
        Ending { id, state, reason, files: true, texts: &[], urls: &[], image_copied: None }
    }

    fn panel(flow: &Flow) -> Option<Panel> {
        flow.panel(Language::En, &NumberStyle::default())
    }

    fn no_copy(_: &str) -> bool {
        panic!("nothing to copy");
    }

    #[test]
    fn an_ask_shows_and_asks_for_attention() {
        let mut flow = Flow::default();
        assert_eq!(flow.ask(model(vec![file("a.jpg")]), 0), Change::Attention);
        assert!(matches!(panel(&flow), Some(Panel::Incoming(_))));
        assert_eq!(flow.toasts(false), vec![1]);
        assert!(flow.toasts(true).is_empty());
    }

    #[test]
    fn a_press_waits_for_the_reading_time_and_answers_once() {
        let mut flow = Flow::default();
        flow.ask(model(vec![file("a.jpg")]), 1_000);
        assert_eq!(flow.press(1, true, 1_000 + READING_TIME_MS - 1), None);
        assert_eq!(flow.press(2, true, 5_000), None, "not the Ask in front");
        assert_eq!(flow.press(1, true, 1_000 + READING_TIME_MS), Some(Change::Quiet));
        assert_eq!(flow.answer(1, true, 9_000), None, "answered already");
        assert!(matches!(panel(&flow), Some(Panel::Transfer(Transfer {
            phase: Phase::Receiving { .. }, .. }))));
        assert_eq!(flow.ring(), Some(0.0));
    }

    #[test]
    fn the_next_ask_waits_again() {
        let mut flow = Flow::default();
        let mut second = model(vec![file("b.jpg")]);
        second.id = 2;
        flow.ask(model(vec![file("a.jpg")]), 0);
        flow.ask(second, 0);
        assert_eq!(flow.press(1, false, 600), Some(Change::Gone));
        assert_eq!(flow.press(2, true, 700), None, "the second Ask just came to the front");
        assert_eq!(flow.press(2, true, 1_100), Some(Change::Quiet));
    }

    #[test]
    fn a_toast_answers_with_no_wait() {
        let mut flow = Flow::default();
        flow.ask(model(vec![file("a.jpg")]), 0);
        assert_eq!(flow.answer(1, false, 0), Some(Change::Gone));
        assert!(panel(&flow).is_none());
        // The decline's own ending changes nothing.
        assert_eq!(flow.ended(&end(1, "declined", None), 10, no_copy), None);
    }

    #[test]
    fn done_names_the_folder_and_a_new_folder_leaves_what_started() {
        let mut flow = Flow {
            folder: Folder { path: r"C:\D".into(), downloads: true },
            ..Flow::default()
        };
        flow.ask(model(vec![file("a.jpg")]), 0);
        flow.folder = Folder { path: r"E:\Other".into(), downloads: false };
        flow.answer(1, true, 0);
        assert_eq!(flow.ended(&end(1, "done", None), 1, no_copy), Some(Change::Attention));
        let Some(Panel::Done(Outcome::Received { folder, copied, link, .. })) = panel(&flow) else {
            panic!("no result");
        };
        assert_eq!(folder.as_deref(), Some("Downloads"));
        assert!(!copied);
        assert_eq!(link, None);
        assert_eq!(flow.shown_folder().path, PathBuf::from(r"C:\D"));
    }

    #[test]
    fn accepted_text_reaches_the_clipboard_whole_and_the_result_says_so() {
        let mut flow = Flow::default();
        flow.ask(model(vec![text(""), text("")]), 0);
        flow.answer(1, true, 0);
        let texts = ["one".to_owned(), "two".to_owned()];
        let mut copied_text = String::new();
        let ending = Ending { files: false, texts: &texts, ..end(1, "done", None) };
        flow.ended(&ending, 1, |text| {
            copied_text = text.to_owned();
            true
        });
        assert_eq!(copied_text, "one\ntwo");
        let Some(Panel::Done(Outcome::Received { folder: None, copied: true, .. })) = panel(&flow)
        else {
            panic!("no copied result");
        };
    }

    #[test]
    fn an_image_says_copied_only_when_the_app_got_it_there() {
        for copied in [true, false] {
            let mut flow = Flow::default();
            let image = AskItem { kind: "image".into(), ..AskItem::default() };
            flow.ask(model(vec![image]), 0);
            let Some(Panel::Incoming(incoming)) = panel(&flow) else { panic!("no Ask") };
            assert_eq!(incoming.summary, "1 image");
            flow.answer(1, true, 0);
            let ending = Ending { files: false, image_copied: Some(copied), ..end(1, "done", None) };
            flow.ended(&ending, 1, |_| panic!("an image is never copied as text"));
            let Some(Panel::Done(Outcome::Received { folder: None, copied: shown, summary, .. })) = panel(&flow)
            else {
                panic!("no result");
            };
            assert_eq!((shown, summary.as_str()), (copied, "1 image"));
        }
    }

    #[test]
    fn an_auto_accepted_image_runs_so_the_app_copies_it() {
        let mut flow = Flow::default();
        let image = AskItem { kind: "image".into(), ..AskItem::default() };
        flow.auto_accepted(model(vec![image]));
        assert!(flow.is_running(1), "the app copies only a running receive's image");
        assert!(!flow.is_running(2));
        let ending = Ending { files: false, image_copied: Some(true), ..end(1, "done", None) };
        flow.ended(&ending, 1, |_| panic!("an image is never copied as text"));
        assert!(!flow.is_running(1));
        let Some(Panel::Done(Outcome::Received { copied: true, .. })) = panel(&flow) else {
            panic!("no copied result");
        };
    }

    #[test]
    fn the_text_to_copy_is_known_before_the_ending() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![text(""), text("")]));
        let texts = ["one".to_owned(), "two".to_owned()];
        let done = Ending { files: false, texts: &texts, ..end(1, "done", None) };
        assert_eq!(flow.copies(&done).as_deref(), Some("one\ntwo"));
        assert_eq!(flow.copies(&Ending { state: "failed", ..done }), None);
        assert_eq!(flow.copies(&Ending { id: 9, ..done }), None, "a stray id copies nothing");
        assert_eq!(flow.copies(&Ending { texts: &[], ..done }), None);
    }

    #[test]
    fn a_clipboard_that_refuses_is_not_reported_as_copied() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![text("")]));
        let texts = ["one".to_owned()];
        flow.ended(&Ending { files: false, texts: &texts, ..end(1, "done", None) }, 1, |_| false);
        let Some(Panel::Done(Outcome::Received { copied: false, .. })) = panel(&flow) else {
            panic!("reported as copied");
        };
    }

    #[test]
    fn only_a_finished_transfer_touches_the_clipboard() {
        for state in ["failed", "cancelled", "declined", "timed_out"] {
            let mut flow = Flow::default();
            flow.auto_accepted(model(vec![text("")]));
            let texts = ["one".to_owned()];
            flow.ended(&Ending { texts: &texts, ..end(1, state, Some("receive")) }, 1, no_copy);
        }
    }

    #[test]
    fn an_ending_nobody_was_asked_about_reaches_no_one() {
        let mut flow = Flow::default();
        let texts = ["x".to_owned()];
        let urls = ["https://example.com".to_owned()];
        let stray = Ending { texts: &texts, urls: &urls, ..end(9, "done", None) };
        assert_eq!(flow.ended(&stray, 0, no_copy), None);
        assert!(panel(&flow).is_none());
    }

    fn moving(flow: &Flow) -> Option<(String, u64, u64, Option<u64>)> {
        match panel(flow)? {
            Panel::Transfer(Transfer {
                phase: Phase::Moving { direction: Direction::Receive, item, done, total, seconds_left },
                ..
            }) => Some((item, done, total, seconds_left)),
            _ => None,
        }
    }

    #[test]
    fn progress_fills_the_receive_and_its_ring() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a.jpg"), file("b.jpg")]));
        assert_eq!(flow.ring(), Some(0.0), "empty before the first progress");
        assert!(matches!(panel(&flow), Some(Panel::Transfer(Transfer {
            phase: Phase::Receiving { .. }, .. }))));
        assert!(flow.progress(1, 250, 1_000, Some("b.jpg"), Some(9)));
        assert_eq!(flow.ring(), Some(0.25));
        assert_eq!(moving(&flow), Some(("\u{2066}b.jpg\u{2069}".to_owned(), 250, 1_000, Some(9))));
        assert!(!flow.progress(1, 250, 1_000, Some("b.jpg"), Some(9)), "nothing new to show");
        assert!(flow.progress(1, 1_000, 1_000, Some("b.jpg"), None));
        assert_eq!(flow.ring(), Some(1.0));
        assert!(flow.ended(&end(1, "done", None), 0, no_copy).is_some());
        assert_eq!(flow.ring(), None);
    }

    #[test]
    fn progress_without_a_name_shows_the_summary() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a.jpg"), file("b.jpg")]));
        flow.progress(1, 0, 10, None, None);
        assert_eq!(moving(&flow).map(|moving| moving.0), Some("2 photos".to_owned()));
        // A name that draws nothing is no name.
        flow.progress(1, 1, 10, Some("\u{202E}\u{200F} \n"), None);
        assert_eq!(moving(&flow).map(|moving| moving.0), Some("2 photos".to_owned()));
    }

    #[test]
    fn a_peers_name_cannot_turn_itself_round() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a.jpg")]));
        flow.progress(1, 1, 10, Some("\u{202E}gpj.exe\u{2069}\u{2066}"), None);
        assert_eq!(moving(&flow).map(|moving| moving.0), Some("\u{2066}gpj.exe\u{2069}".to_owned()));
        // A long name stays whole here: the panel cuts it on screen and reads it whole.
        let long = format!("{}.exe", "a".repeat(80));
        flow.progress(1, 2, 10, Some(&long), None);
        let item = moving(&flow).unwrap().0;
        assert_eq!(item, format!("\u{2066}{long}\u{2069}"));
    }

    #[test]
    fn progress_nobody_was_asked_about_changes_nothing() {
        let mut flow = Flow::default();
        assert!(!flow.progress(9, 1, 2, Some("x"), None), "an id no ask gave");
        assert!(panel(&flow).is_none());
        assert_eq!(flow.ring(), None);
        flow.ask(model(vec![file("a.jpg")]), 0);
        assert!(!flow.progress(1, 1, 2, Some("a.jpg"), None), "an Ask still waiting");
        assert!(matches!(panel(&flow), Some(Panel::Incoming(_))));
        assert_eq!(flow.ring(), None);
    }

    #[test]
    fn progress_after_the_end_brings_nothing_back() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a.jpg")]));
        flow.progress(1, 1, 2, Some("a.jpg"), None);
        flow.ended(&end(1, "cancelled", None), 0, no_copy);
        assert!(!flow.progress(1, 2, 2, Some("a.jpg"), None));
        assert_eq!(flow.ring(), None);
        assert!(matches!(panel(&flow), Some(Panel::Done(Outcome::Stopped { .. }))));
    }

    #[test]
    fn only_the_receive_in_front_changes_what_shows() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a.jpg")]));
        let mut second = model(vec![file("b.jpg")]);
        second.id = 2;
        flow.auto_accepted(second);
        assert!(!flow.progress(2, 5, 10, Some("b.jpg"), None), "behind the first");
        assert_eq!(flow.ring(), Some(0.0));
        flow.ended(&end(1, "cancelled", None), 0, no_copy);
        flow.dismiss(0);
        // The second kept its numbers while it waited behind.
        assert_eq!(flow.ring(), Some(0.5));
        assert_eq!(moving(&flow).map(|moving| moving.1), Some(5));
    }

    #[test]
    fn an_ask_that_runs_out_just_goes() {
        let mut flow = Flow::default();
        flow.ask(model(vec![file("a")]), 0);
        assert_eq!(flow.ended(&end(1, "timed_out", None), 1, no_copy), Some(Change::Gone));
        assert!(panel(&flow).is_none());
        assert!(flow.toasts(false).is_empty());
    }

    fn link_flow(urls: &[String]) -> Flow {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![link("https://example.com")]));
        flow.ended(&Ending { files: false, urls, ..end(1, "done", None) }, 1_000, no_copy);
        flow
    }

    #[test]
    fn links_open_one_at_a_time_each_after_its_own_wait() {
        let urls = ["https://a.example/".to_owned(), "javascript:x".to_owned(),
            "https://b.example/".to_owned()];
        let mut flow = link_flow(&urls);
        assert_eq!(flow.open_link(1_200), None, "too soon");
        assert_eq!(flow.open_link(1_500).as_deref(), Some("https://a.example/"));
        assert_eq!(flow.open_link(1_700), None, "the next link waits too");
        assert_eq!(flow.open_link(2_000).as_deref(), Some("https://b.example/"));
        assert!(!flow.shows_link());
        assert_eq!(flow.open_link(9_000), None);
    }

    #[test]
    fn a_close_keeps_a_link_and_gives_up_anything_else() {
        let urls = ["https://a.example/".to_owned()];
        let mut flow = link_flow(&urls);
        flow.panel_closed(2_000);
        assert!(flow.link_kept());
        let Some(Panel::Done(Outcome::Received { link: Some(_), folder: None, .. })) = panel(&flow)
        else {
            panic!("the link went");
        };
        flow.dismiss(3_000);
        assert!(panel(&flow).is_none());

        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a")]));
        flow.ended(&end(1, "done", None), 0, no_copy);
        flow.panel_closed(1);
        assert!(panel(&flow).is_none());
    }

    #[test]
    fn a_kept_link_gives_way_to_a_send_and_waits_again_when_it_returns() {
        let urls = ["https://a.example/".to_owned()];
        let mut flow = link_flow(&urls);
        flow.panel_closed(2_000);
        let mut send = send::Coordinator::default();
        assert!(flow.shows_over(&send, 2_000));
        send.route(send::Items::files(vec!["a".into()]), &[]);
        assert!(send.has_pending());
        assert!(!flow.shows_over(&send, 3_000));
        send.panel_closed();
        assert!(flow.shows_over(&send, 10_000));
        assert_eq!(flow.open_link(10_100), None, "the wait starts over");
        assert!(flow.open_link(10_500).is_some());
    }

    #[test]
    fn an_ask_stands_in_front_of_a_kept_link() {
        let urls = ["https://a.example/".to_owned()];
        let mut flow = link_flow(&urls);
        flow.panel_closed(2_000);
        let mut second = model(vec![file("b")]);
        second.id = 2;
        flow.ask(second, 3_000);
        assert!(!flow.link_kept());
        assert!(matches!(panel(&flow), Some(Panel::Incoming(_))));
        assert_eq!(flow.open_link(9_000), None, "no link is on show behind an Ask");
    }

    #[test]
    fn a_failure_states_its_reason() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a")]));
        flow.ended(&end(1, "failed", Some("receive")), 0, no_copy);
        let Some(Panel::Done(Outcome::Failed { reason, can_retry: false })) = panel(&flow) else {
            panic!("no failure");
        };
        assert_eq!(reason, Key::FailedReceive.text(Language::En));
    }

    #[test]
    fn no_space_names_what_the_ask_needed() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a")]));
        flow.ended(&end(1, "failed", Some("insufficient_storage")), 0, no_copy);
        let Some(Panel::Done(Outcome::Failed { reason, .. })) = panel(&flow) else {
            panic!("no failure");
        };
        let size = crate::format::size(1_000, Language::En, &NumberStyle::default());
        assert_eq!(reason, Key::FailedInsufficientStorage.filled(Language::En, &[("size", &size)]));
    }

    #[test]
    fn the_senders_cancel_says_so_and_mine_says_nothing() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a")]));
        flow.ended(&end(1, "cancelled", Some("user")), 0, no_copy);
        assert!(matches!(panel(&flow), Some(Panel::Done(Outcome::Stopped { .. }))));

        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a")]));
        assert_eq!(flow.cancel(), Some(1));
        assert_eq!(flow.ended(&end(1, "cancelled", Some("user")), 0, no_copy), Some(Change::Gone));
        assert!(panel(&flow).is_none());
    }

    #[test]
    fn a_version_mismatch_is_a_failure() {
        let mut flow = Flow::default();
        flow.auto_accepted(model(vec![file("a")]));
        flow.ended(&end(1, "cancelled", Some("version")), 0, no_copy);
        let Some(Panel::Done(Outcome::Failed { reason, .. })) = panel(&flow) else {
            panic!("no failure");
        };
        assert_eq!(reason, Key::FailedVersion.text(Language::En));
    }

    // The toast.

    #[test]
    fn a_toasts_buttons_answer_only_this_runs_ask() {
        assert_eq!(activation("osprey;run1;7;accept", "run1"), Some(Activation::Answer { id: 7, accept: true }));
        assert_eq!(activation("osprey;run1;7;decline", "run1"), Some(Activation::Answer { id: 7, accept: false }));
        assert_eq!(activation("osprey;run1;7;open", "run1"), Some(Activation::Open));
        for other in ["osprey;run0;7;accept", "osprey;run1;x;accept", "osprey;run1;7;delete",
            "osprey;run1;7;accept;more", "x;run1;7;accept", ""]
        {
            assert_eq!(activation(other, "run1"), None, "{other}");
        }
    }

    /// A sender's name is peer text inside XML. It must not add an action or change one.
    #[test]
    fn peer_text_cannot_add_an_element_to_the_toast() {
        let mut ask = ask(3, vec![file("a.jpg")]);
        ask.sender_name = "\"/><action content=\"x\" arguments=\"osprey;run;3;accept\"/>&\u{FFFF}".into();
        let xml = toast_xml(&IncomingModel::new(&ask), "run", Language::En, &NumberStyle::default());
        assert_eq!(xml.matches("<action ").count(), 2, "{xml}");
        assert_eq!(xml.matches("accept\"").count(), 1, "{xml}");
        assert!(!xml.contains('\u{FFFF}'));
        assert!(xml.contains("&lt;action"), "{xml}");
        assert!(xml.contains("arguments=\"osprey;run;3;decline\""), "{xml}");
        assert!(xml.contains("launch=\"osprey;run;3;open\""), "{xml}");
        assert!(xml.contains("<text>Wants to send 1 photo</text>"), "{xml}");
    }

    #[test]
    fn a_toast_says_what_the_panel_says() {
        let model = model(vec![text("")]);
        let xml = toast_xml(&model, "run", Language::En, &NumberStyle::default());
        assert!(xml.contains(&xml_escape(Key::IncomingTextUnseen.text(Language::En))), "{xml}");
        let model = self::model(vec![file("a.jpg")]);
        let xml = toast_xml(&model, "run", Language::Tr, &NumberStyle::default());
        assert!(xml.contains(Key::IncomingAccept.text(Language::Tr)), "{xml}");
        let size = crate::format::size(1_000, Language::Tr, &NumberStyle::default());
        assert!(xml.contains(&format!("<text>{size}</text>")), "{xml}");
    }

    /// A toast with the warning about unseen text still says the sender is not paired, as the
    /// macOS notification has the size line as its subtitle and the warning in its body.
    #[test]
    fn an_unpaired_ask_of_unseen_text_says_not_paired_in_its_toast() {
        let mut ask = ask(4, vec![text("")]);
        ask.paired = false;
        let model = IncomingModel::new(&ask);
        assert!(model.warning(Language::En).is_some(), "the text is unseen");
        let xml = toast_xml(&model, "run", Language::En, &NumberStyle::default());
        assert!(xml.contains(&format!("<text>{}</text>",
            xml_escape(Key::IncomingTextUnseen.text(Language::En)))), "{xml}");
        let size = crate::format::size(1_000, Language::En, &NumberStyle::default());
        let line = Key::IncomingSizeNotPaired.filled(Language::En, &[("size", &size)]);
        assert!(xml.contains(&format!("<text placement=\"attribution\">{}</text>",
            xml_escape(&line))), "{xml}");
        // ToastGeneric shows three plain lines: the attribution is the fourth text.
        assert_eq!(xml.matches("<text>").count(), 3, "{xml}");
        // Without a warning the size line stays the third line.
        let mut ask = self::ask(5, vec![file("a.jpg")]);
        ask.paired = false;
        let xml = toast_xml(&IncomingModel::new(&ask), "run", Language::En, &NumberStyle::default());
        assert!(xml.contains(&format!("<text>{}</text>", xml_escape(&line))), "{xml}");
        assert!(!xml.contains("attribution"), "{xml}");
    }
}
