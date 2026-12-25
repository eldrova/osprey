//! Sending from the Windows panel: what a person chose, what the panel calls it, one outgoing
//! transfer from its start to its result, and where a drop, a button or Send To sends. The
//! Windows twin of `SendItems.swift`, `SendFlow.swift` and the routing in
//! `SendCoordinator.swift`. Nothing here touches the OS or the core: `apps/windows` reads the
//! files, calls the engine and passes its answers in.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::clip;
use crate::format::NumberStyle;
use crate::language::Language;
use crate::panel::{Device, DeviceStatus, Direction, Idle, Outcome, Panel, Phase, Transfer};
use crate::peer::PeerText;
use crate::strings::plural;
use crate::table::Key;

/// What a person chose to send.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Items {
    pub paths: Vec<PathBuf>,
    pub texts: Vec<String>,
    pub urls: Vec<String>,
    /// A picture from the clipboard. It goes on its own.
    pub image: Option<Picture>,
}

/// A picture from the clipboard, before it is the PNG the core sends: the clipboard's own PNG,
/// or a DIB's pixels, which the preparation encodes. Shared, since a retry sends it again.
#[derive(Clone, PartialEq, Eq)]
pub enum Picture {
    Png(Arc<[u8]>),
    Pixels(Arc<clip::Pixels>),
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Picture::Png(bytes) => write!(f, "Png({} bytes)", bytes.len()),
            Picture::Pixels(pixels) => write!(f, "{pixels:?}"),
        }
    }
}

impl Items {
    pub fn files(paths: Vec<PathBuf>) -> Items {
        Items {
            paths,
            ..Items::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.texts.is_empty() && self.urls.is_empty() && self.image.is_none()
    }

    /// What Send Clipboard sends, from the clipboard's file list, its text and its picture: the
    /// files when there are any, else a web link, else the text, else the picture. Excel and
    /// Word put text and a picture there, and the text is what a person means then; a
    /// screenshot tool puts only a picture. None when none is there. The order is macOS's
    /// `SendItems.clipboard`.
    pub fn clipboard(files: Vec<PathBuf>, text: Option<&str>, image: Option<Picture>) -> Option<Items> {
        if !files.is_empty() {
            return Some(Items::files(files));
        }
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return image.map(|image| Items { image: Some(image), ..Items::default() });
        };
        let trimmed = text.trim();
        Some(if looks_like_link(trimmed) {
            Items {
                urls: vec![trimmed.to_owned()],
                ..Items::default()
            }
        } else {
            Items {
                texts: vec![text.to_owned()],
                ..Items::default()
            }
        })
    }
}

/// The core's own check decides a link. This only keeps text that is plainly not one from
/// reaching it, and a link the core refuses goes as text.
pub fn looks_like_link(text: &str) -> bool {
    let lower = text.to_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && !text.chars().any(char::is_whitespace)
}

/// What one item is, for the words of a summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Photo,
    Video,
    File,
    Folder,
    Text,
    Link,
    /// A picture from the clipboard.
    Image,
}

/// Extensions of photos, by what Windows' photo viewer and WIC's codecs open. macOS asks the
/// file's type; Windows has only the name to go by without opening the file.
const PHOTO: [&str; 18] = [
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "dib", "tif", "tiff", "heic", "heif",
    "hif", "webp", "avif", "jxr", "wdp", "dng",
];
const VIDEO: [&str; 12] = [
    "mp4", "m4v", "mov", "avi", "wmv", "mkv", "webm", "3gp", "3g2", "mpg", "mpeg", "mts",
];

fn extension(path: &Path) -> Option<String> {
    Some(path.extension()?.to_str()?.to_ascii_lowercase())
}

impl Kind {
    /// A file's kind by its extension, or a folder. `is_dir` comes from the disk.
    pub fn of(path: &Path, is_dir: bool) -> Kind {
        if is_dir {
            return Kind::Folder;
        }
        match extension(path) {
            Some(ext) if PHOTO.contains(&ext.as_str()) => Kind::Photo,
            Some(ext) if VIDEO.contains(&ext.as_str()) => Kind::Video,
            _ => Kind::File,
        }
    }

    /// Every item's kind, in Ask order: files, then texts, then links, then a picture.
    pub fn all(items: &Items, is_dir: impl Fn(&Path) -> bool) -> Vec<Kind> {
        items
            .paths
            .iter()
            .map(|path| Kind::of(path, is_dir(path)))
            .chain(items.texts.iter().map(|_| Kind::Text))
            .chain(items.urls.iter().map(|_| Kind::Link))
            .chain(items.image.iter().map(|_| Kind::Image))
            .collect()
    }
}

/// One kind says its name, as in "3 photos", and a mix says "4 items".
pub fn summary(kinds: &[Kind], language: Language, numbers: &NumberStyle) -> String {
    let first = kinds.first().copied();
    let one_kind = first.filter(|first| kinds.iter().all(|kind| kind == first));
    let (one, other) = match one_kind {
        Some(Kind::Photo) => (Key::ItemsPhotoOne, Key::ItemsPhotoOther),
        Some(Kind::Video) => (Key::ItemsVideoOne, Key::ItemsVideoOther),
        Some(Kind::File) => (Key::ItemsFileOne, Key::ItemsFileOther),
        Some(Kind::Folder) => (Key::ItemsFolderOne, Key::ItemsFolderOther),
        Some(Kind::Text) => (Key::ItemsTextOne, Key::ItemsTextOther),
        Some(Kind::Link) => (Key::ItemsLinkOne, Key::ItemsLinkOther),
        Some(Kind::Image) => (Key::ItemsImageOne, Key::ItemsImageOther),
        None => (Key::ItemsItemOne, Key::ItemsItemOther),
    };
    plural(language, numbers, kinds.len() as u64, one, other)
}

/// Why the engine refused a send before it started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// A link failed the core's check. It goes again as text.
    BadUrl,
    /// A text, or the texts together, are over the core's limit.
    TextTooLarge,
    /// The picture is over the core's limits, in bytes or pixels.
    ImageTooLarge,
    /// Anything else. The same request would get the same answer.
    Other,
}

/// Where one outgoing transfer stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Preparing,
    /// The core has no event for an accept, so this lasts until the first progress.
    Waiting,
    Moving {
        done: u64,
        total: u64,
        /// The file in flight, when the core named one.
        file: Option<String>,
        seconds_left: Option<u64>,
    },
    Sent,
    Declined,
    TimedOut,
    /// The other side cancelled.
    Cancelled,
    Failed { reason: Key, can_retry: bool },
}

impl Status {
    /// True until a result is on show.
    pub fn is_active(&self) -> bool {
        matches!(self, Status::Preparing | Status::Waiting | Status::Moving { .. })
    }
}

/// What a person chose and where it goes. A retry sends it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub items: Items,
    pub device: Device,
}

/// What a press on Cancel asks the app to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cancel {
    /// Nothing runs.
    Nothing,
    /// The core had not taken it yet: the preparation's answer will be ignored.
    Dropped,
    /// Ask the core to cancel this transfer. Its `ended` closes it.
    Core(u64),
}

/// One outgoing transfer at a time, from a choice of items to its result. A drop during a
/// transfer is refused instead of queued, because the panel shows one.
#[derive(Clone, Debug, Default)]
pub struct Flow {
    attempt: Option<Attempt>,
    status: Option<Status>,
    /// The engine's id once it took the send.
    transfer: Option<u64>,
    kinds: Vec<Kind>,
    /// A person pressed Cancel, so a cancelled ending needs no message.
    cancelling: bool,
    /// Tells a finished preparation from one that a Cancel or a new send replaced.
    run: u64,
}

impl Flow {
    pub fn is_active(&self) -> bool {
        self.status.as_ref().is_some_and(Status::is_active)
    }

    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }

    pub fn attempt(&self) -> Option<&Attempt> {
        self.attempt.as_ref()
    }

    /// The engine's id of the transfer on show, once it took it.
    pub fn transfer(&self) -> Option<u64> {
        self.transfer
    }

    /// Starts preparing `items` for `device`. Returns the run the preparation's answer must
    /// carry, or None while a transfer runs.
    pub fn start(&mut self, items: Items, device: Device) -> Option<u64> {
        if self.is_active() {
            return None;
        }
        self.attempt = Some(Attempt { items, device });
        self.run += 1;
        self.cancelling = false;
        self.transfer = None;
        self.kinds.clear();
        self.status = Some(Status::Preparing);
        Some(self.run)
    }

    /// The preparation of `run` read the items' kinds. Returns what to send, or None when that
    /// run was cancelled or replaced.
    pub fn prepared(&mut self, run: u64, kinds: Vec<Kind>) -> Option<&Attempt> {
        if run != self.run || self.status != Some(Status::Preparing) {
            return None;
        }
        self.kinds = kinds;
        self.attempt.as_ref()
    }

    /// The engine took the send as transfer `id`.
    pub fn sent(&mut self, id: u64) {
        if self.status == Some(Status::Preparing) {
            self.transfer = Some(id);
            self.status = Some(Status::Waiting);
        }
    }

    /// The engine refused the send. A refused link goes again as text, as on macOS, and this
    /// returns the items to send then.
    pub fn refused(&mut self, refusal: Refusal) -> Option<&Attempt> {
        if self.status != Some(Status::Preparing) {
            return None;
        }
        let attempt = self.attempt.as_mut()?;
        match refusal {
            Refusal::BadUrl if !attempt.items.urls.is_empty() => {
                let urls = std::mem::take(&mut attempt.items.urls);
                attempt.items.texts.extend(urls);
                // The files keep the kinds the preparation read; every link is text now.
                let files = self.kinds.iter().take(attempt.items.paths.len()).copied();
                let texts = attempt.items.texts.iter().map(|_| Kind::Text);
                self.kinds = files.chain(texts).collect();
                return self.attempt.as_ref();
            }
            Refusal::TextTooLarge => self.finish(Key::FailedTextTooLarge, false),
            Refusal::ImageTooLarge => self.finish(Key::FailedImageTooLarge, false),
            Refusal::BadUrl | Refusal::Other => self.finish(Key::FailedInternal, false),
        }
        None
    }

    /// The device left while this was preparing.
    pub fn device_gone(&mut self) {
        if self.status == Some(Status::Preparing) {
            self.finish(Key::FailedConnection, true);
        }
    }

    fn finish(&mut self, reason: Key, can_retry: bool) {
        self.status = Some(Status::Failed { reason, can_retry });
    }

    /// A progress event. Returns whether what shows changed.
    pub fn progress(
        &mut self,
        id: u64,
        done: u64,
        total: u64,
        file: Option<String>,
        seconds_left: Option<u64>,
    ) -> bool {
        if self.transfer != Some(id) || !self.is_active() {
            return false;
        }
        let next = Status::Moving {
            done,
            total,
            file,
            seconds_left,
        };
        let changed = self.status.as_ref() != Some(&next);
        self.status = Some(next);
        changed
    }

    /// An `ended` event, with the core's `state` and `reason`. Returns whether it was this
    /// transfer's.
    pub fn ended(&mut self, id: u64, state: &str, reason: Option<&str>) -> bool {
        if self.transfer != Some(id) {
            return false;
        }
        self.transfer = None;
        let version = reason == Some("version");
        self.status = if state == "cancelled" && !version && self.cancelling {
            self.attempt = None;
            None
        } else {
            Some(match state {
                "done" => Status::Sent,
                "declined" => Status::Declined,
                "timed_out" => Status::TimedOut,
                "cancelled" if version => Status::Failed {
                    reason: Key::FailedVersion,
                    can_retry: false,
                },
                "cancelled" => Status::Cancelled,
                _ => Status::Failed {
                    reason: reason_key(reason),
                    can_retry: true,
                },
            })
        };
        true
    }

    /// Stops what runs. Once the core has the transfer, its `ended` closes it.
    pub fn cancel(&mut self) -> Cancel {
        if !self.is_active() {
            return Cancel::Nothing;
        }
        match self.transfer {
            Some(id) => {
                self.cancelling = true;
                Cancel::Core(id)
            }
            None => {
                self.run += 1;
                self.attempt = None;
                self.status = None;
                Cancel::Dropped
            }
        }
    }

    /// Try Again on a failure that allows it: starts the same attempt again, and returns its run.
    pub fn retry(&mut self) -> Option<u64> {
        let Some(Status::Failed { can_retry: true, .. }) = self.status else {
            return None;
        };
        let attempt = self.attempt.take()?;
        self.status = None;
        self.start(attempt.items, attempt.device)
    }

    /// Close, or the panel going away, after a result. Returns whether anything went.
    pub fn dismiss(&mut self) -> bool {
        if self.is_active() || self.status.is_none() {
            return false;
        }
        self.attempt = None;
        self.status = None;
        true
    }

    /// The tray icon's ring, 0 to 1, or None when no ring should show.
    pub fn ring(&self) -> Option<f32> {
        match self.status.as_ref()? {
            Status::Preparing | Status::Waiting => Some(0.0),
            Status::Moving { done, total, .. } => Some(fraction(*done, *total)),
            _ => None,
        }
    }

    /// A result a person should see even with the panel closed: the send did not go.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self.status,
            Some(Status::Declined | Status::TimedOut | Status::Cancelled | Status::Failed { .. })
        )
    }

    /// What the panel shows for this transfer, None when nothing is on show.
    pub fn panel(&self, language: Language, numbers: &NumberStyle) -> Option<Panel> {
        let status = self.status.as_ref()?;
        let device = self.attempt.as_ref()?.device.clone();
        let summary = || summary(&self.kinds, language, numbers);
        let stopped = |key: Key, peer: bool| {
            let sentence = |name: &PeerText| {
                if peer {
                    key.filled(language, &[("peer", &name.isolated())])
                } else {
                    key.text(language).to_owned()
                }
            };
            Panel::Done(Outcome::Stopped {
                title: sentence(&device.name.for_title()),
                whole: sentence(&device.name),
                summary: summary(),
            })
        };
        Some(match status {
            Status::Preparing => transfer(&device, Phase::Preparing),
            Status::Waiting => transfer(&device, Phase::Waiting),
            Status::Moving {
                done,
                total,
                file,
                seconds_left,
            } => transfer(&device, Phase::Moving {
                direction: Direction::Send,
                item: file.clone().unwrap_or_else(summary),
                done: *done,
                total: *total,
                seconds_left: *seconds_left,
            }),
            Status::Sent => Panel::Done(Outcome::Sent {
                summary: summary(),
                peer: device.name.clone(),
            }),
            Status::Declined => stopped(Key::EndedDeclined, true),
            Status::TimedOut => stopped(Key::EndedTimedOut, true),
            Status::Cancelled => stopped(Key::EndedCancelled, false),
            Status::Failed { reason, can_retry } => Panel::Done(Outcome::Failed {
                reason: reason.text(language).to_owned(),
                can_retry: *can_retry,
            }),
        })
    }
}

fn transfer(device: &Device, phase: Phase) -> Panel {
    Panel::Transfer(Transfer {
        device: device.clone(),
        phase,
    })
}

pub(crate) fn fraction(done: u64, total: u64) -> f32 {
    if total == 0 { 0.0 } else { (done as f64 / total as f64).clamp(0.0, 1.0) as f32 }
}

/// The text for the reason of a failed `ended`. A code this build does not know says only that
/// something went wrong, because a peer can reach some of these.
pub fn reason_key(reason: Option<&str>) -> Key {
    match reason {
        Some("connection") => Key::FailedConnection,
        Some("tls") => Key::FailedTls,
        Some("protocol") => Key::FailedProtocol,
        Some("not_accepting") => Key::FailedNotAccepting,
        Some("no_images") => Key::FailedNoImages,
        // `failed.insufficient_storage` names a size, which this side is not told.
        Some("insufficient_storage") => Key::FailedPeerStorage,
        Some("not_allowed") => Key::FailedNotAllowed,
        Some("invalid_ask") => Key::FailedInvalidAsk,
        Some("busy") => Key::FailedBusy,
        Some("ask_too_large") => Key::FailedAskTooLarge,
        Some("send") => Key::FailedSend,
        Some("receive") => Key::FailedReceive,
        Some("store") => Key::FailedStore,
        Some("ack_failed") => Key::FailedAckFailed,
        _ => Key::FailedInternal,
    }
}

/// What became of items handed to `Coordinator::route`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Routed {
    /// A transfer runs, or there was nothing: nothing changed. Show the transfer.
    Refused,
    /// A send started preparing, with this run.
    Started(u64),
    /// The items wait for a click on a device.
    Pending,
}

/// What stands in for the drop hint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice {
    ChooseDevice,
    ClipboardEmpty,
}

/// Decides what a drop, a button, a row click or Send To sends, and to which device, and what
/// the panel shows for sending. The Windows panel has no selected row, so with several devices
/// items wait for a click on one.
#[derive(Clone, Debug, Default)]
pub struct Coordinator {
    pub flow: Flow,
    pending: Option<Items>,
    notice: Option<Notice>,
}

impl Coordinator {
    /// Takes chosen, dropped or passed items: a drop on the panel, Choose File, Send Clipboard,
    /// Send To or paths on a launch. They go straight out only to a lone paired device, as a drop
    /// on the macOS status icon does, and otherwise wait for a row click. A stranger in visible
    /// mode can take any name and model while the real device sleeps, so an unpaired device
    /// always needs a person to pick its row.
    pub fn route(&mut self, items: Items, devices: &[Device]) -> Routed {
        if self.flow.is_active() || items.is_empty() {
            return Routed::Refused;
        }
        self.flow.dismiss();
        let device = match devices {
            [device] if device.status == DeviceStatus::Paired => Some(device),
            _ => None,
        };
        match device {
            Some(device) => self.start(items, device.clone()),
            None => {
                self.pending = Some(items);
                self.notice = Some(Notice::ChooseDevice);
                Routed::Pending
            }
        }
    }

    fn start(&mut self, items: Items, device: Device) -> Routed {
        self.pending = None;
        self.notice = None;
        match self.flow.start(items, device) {
            Some(run) => Routed::Started(run),
            None => Routed::Refused,
        }
    }

    /// A click on a device row. Sends what waits there, and returns the run.
    pub fn pick(&mut self, key: u64, devices: &[Device]) -> Option<u64> {
        let device = devices.iter().find(|device| device.key == key)?;
        let items = self.pending.take()?;
        match self.start(items, device.clone()) {
            Routed::Started(run) => Some(run),
            _ => None,
        }
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Send Clipboard found nothing to send.
    pub fn clipboard_empty(&mut self) {
        self.notice = Some(Notice::ClipboardEmpty);
    }

    /// Something is on show for sending: a transfer, its result, or items waiting for a device.
    pub fn has_shown(&self) -> bool {
        self.flow.status().is_some() || self.pending.is_some()
    }

    /// The panel closed while receiving was on show: items waiting for a device go, and the
    /// notice, but a send's result behind it stays for the next opening.
    pub fn panel_closed_behind(&mut self) {
        self.pending = None;
        self.notice = None;
    }

    /// The panel closed: items waiting for a device go, and so does a result on show. A
    /// running transfer stays, with its ring.
    pub fn panel_closed(&mut self) {
        self.pending = None;
        self.notice = None;
        self.flow.dismiss();
    }

    /// What the panel shows: the transfer, or the idle view with any notice in place of the
    /// drop hint.
    pub fn panel(&self, idle: &Idle, language: Language, numbers: &NumberStyle) -> Panel {
        if let Some(panel) = self.flow.panel(language, numbers) {
            return panel;
        }
        let notice = self.notice.map(|notice| match notice {
            Notice::ChooseDevice => Key::IdleChooseDevice,
            Notice::ClipboardEmpty => Key::IdleClipboardEmpty,
        });
        Panel::Idle(Idle {
            notice: notice.map(|key| key.text(language).to_owned()),
            ..idle.clone()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::DeviceKind;

    fn device(key: u64, status: DeviceStatus) -> Device {
        Device {
            key,
            name: PeerText::new("MacBook Air"),
            kind: DeviceKind::Laptop,
            status,
        }
    }

    fn mac() -> Device {
        device(1, DeviceStatus::Paired)
    }

    fn files(names: &[&str]) -> Items {
        Items::files(names.iter().map(PathBuf::from).collect())
    }

    fn en(flow: &Flow) -> Option<Panel> {
        flow.panel(Language::En, &NumberStyle::default())
    }

    /// A flow that sent `items` and is waiting for an accept, as transfer 7.
    fn waiting(items: Items) -> Flow {
        let mut flow = Flow::default();
        let run = flow.start(items.clone(), mac()).unwrap();
        let kinds = Kind::all(&items, |_| false);
        assert_eq!(flow.prepared(run, kinds).unwrap().items, items);
        flow.sent(7);
        flow
    }

    #[test]
    fn clipboard_prefers_files_then_a_link_then_text() {
        let paths = vec![PathBuf::from("C:\\a.txt")];
        let png = || Some(Picture::Png(Arc::from(&b"png"[..])));
        assert_eq!(Items::clipboard(paths.clone(), Some("hello"), png()), Some(Items::files(paths)));
        let link = Items::clipboard(Vec::new(), Some("  https://example.com/x \n"), png()).unwrap();
        assert_eq!(link.urls, ["https://example.com/x"]);
        assert!(link.texts.is_empty() && link.image.is_none());
        let text = Items::clipboard(Vec::new(), Some(" two words "), png()).unwrap();
        assert_eq!(text.texts, [" two words "], "text goes as it was copied, and beats a picture");
        assert!(text.image.is_none());
        assert_eq!(Items::clipboard(Vec::new(), Some("https://a.com/ b"), None).unwrap().urls.len(), 0);
        assert_eq!(Items::clipboard(Vec::new(), Some(""), None), None);
        assert_eq!(Items::clipboard(Vec::new(), None, None), None);
        let picture = Items::clipboard(Vec::new(), Some(""), png()).unwrap();
        assert_eq!(picture, Items { image: png(), ..Items::default() });
        assert!(!picture.is_empty());
        assert_eq!(format!("{:?}", picture.image.unwrap()), "Png(3 bytes)");
    }

    #[test]
    fn links_need_a_web_scheme_and_no_spaces() {
        assert!(looks_like_link("HTTPS://Example.com"));
        assert!(looks_like_link("http://x"));
        assert!(!looks_like_link("ftp://x"));
        assert!(!looks_like_link("https://a b"));
        assert!(!looks_like_link("see https://x"));
    }

    #[test]
    fn kinds_come_from_extensions_and_folders() {
        assert_eq!(Kind::of(Path::new("C:\\p\\IMG_1.JPG"), false), Kind::Photo);
        assert_eq!(Kind::of(Path::new("clip.MOV"), false), Kind::Video);
        assert_eq!(Kind::of(Path::new("notes.txt"), false), Kind::File);
        assert_eq!(Kind::of(Path::new("noext"), false), Kind::File);
        assert_eq!(Kind::of(Path::new("Photos.jpg"), true), Kind::Folder);
        let items = Items {
            paths: vec!["a.png".into()],
            texts: vec!["t".into()],
            urls: vec!["https://x".into()],
            image: None,
        };
        assert_eq!(Kind::all(&items, |_| false), [Kind::Photo, Kind::Text, Kind::Link]);
        let pixels = clip::Pixels { width: 1, height: 1, bgra: vec![0; 4], opaque: true };
        let picture = Items { image: Some(Picture::Pixels(Arc::new(pixels))), ..Items::default() };
        assert_eq!(Kind::all(&picture, |_| false), [Kind::Image]);
    }

    #[test]
    fn a_summary_names_one_kind_or_counts_items() {
        let numbers = NumberStyle::default();
        let say = |kinds: &[Kind]| summary(kinds, Language::En, &numbers);
        assert_eq!(say(&[Kind::Photo; 3]), "3 photos");
        assert_eq!(say(&[Kind::Folder]), "1 folder");
        assert_eq!(say(&[Kind::Photo, Kind::Video]), "2 items");
        assert_eq!(say(&[Kind::Link]), "1 link");
        assert_eq!(say(&[Kind::Image]), "1 image");
        assert_eq!(summary(&[Kind::File; 2], Language::Tr, &numbers), "2 dosya");
    }

    #[test]
    fn a_send_waits_then_moves_then_is_sent() {
        let mut flow = Flow::default();
        let run = flow.start(files(&["a.jpg", "b.jpg"]), mac()).unwrap();
        assert_eq!(flow.status(), Some(&Status::Preparing));
        assert_eq!(flow.ring(), Some(0.0));
        assert!(matches!(en(&flow), Some(Panel::Transfer(Transfer { phase: Phase::Preparing, .. }))));
        assert!(flow.prepared(run, vec![Kind::Photo, Kind::Photo]).is_some());
        flow.sent(7);
        assert!(matches!(en(&flow), Some(Panel::Transfer(Transfer { phase: Phase::Waiting, .. }))));
        assert!(!flow.progress(8, 1, 2, None, None), "another transfer's progress");
        assert!(flow.progress(7, 50, 200, Some("a.jpg".into()), Some(3)));
        assert_eq!(flow.ring(), Some(0.25));
        let Some(Panel::Transfer(Transfer { phase, .. })) = en(&flow) else { panic!() };
        assert_eq!(phase, Phase::Moving {
            direction: Direction::Send,
            item: "a.jpg".into(),
            done: 50,
            total: 200,
            seconds_left: Some(3),
        });
        assert!(!flow.ended(8, "done", None));
        assert!(flow.ended(7, "done", None));
        assert!(!flow.is_active());
        assert_eq!(flow.ring(), None);
        assert_eq!(en(&flow), Some(Panel::Done(Outcome::Sent {
            summary: "2 photos".into(),
            peer: PeerText::new("MacBook Air"),
        })));
        assert!(!flow.needs_attention());
        assert!(flow.dismiss());
        assert_eq!(en(&flow), None);
    }

    #[test]
    fn progress_without_a_name_shows_the_summary() {
        let mut flow = waiting(files(&["a", "b"]));
        flow.progress(7, 0, 10, None, None);
        let Some(Panel::Transfer(Transfer { phase: Phase::Moving { item, .. }, .. })) = en(&flow)
        else {
            panic!()
        };
        assert_eq!(item, "2 files");
    }

    #[test]
    fn declined_and_unanswered_sends_stop_with_the_peer_named() {
        for (state, sentence) in [("declined", "Declined by"), ("timed_out", "No answer from")] {
            let mut flow = waiting(files(&["a.jpg"]));
            flow.ended(7, state, None);
            assert!(flow.needs_attention());
            let Some(Panel::Done(Outcome::Stopped { title, whole, summary })) = en(&flow) else {
                panic!("{state}")
            };
            assert_eq!(whole, format!("{sentence} \u{2068}MacBook Air\u{2069}"));
            assert_eq!(title, whole, "a short name is not cut");
            assert_eq!(summary, "1 photo");
        }
        let mut flow = waiting(files(&["a.jpg"]));
        flow.ended(7, "cancelled", None);
        let Some(Panel::Done(Outcome::Stopped { title, .. })) = en(&flow) else { panic!() };
        assert_eq!(title, "Transfer cancelled");
    }

    #[test]
    fn a_long_peer_name_is_cut_in_the_title_and_read_whole() {
        let long = "A device name that goes on and on";
        let mut flow = Flow::default();
        let items = files(&["a"]);
        let run = flow.start(items, Device { name: PeerText::new(long), ..mac() }).unwrap();
        flow.prepared(run, vec![Kind::File]);
        flow.sent(1);
        flow.ended(1, "declined", None);
        let Some(Panel::Done(Outcome::Stopped { title, whole, .. })) = en(&flow) else { panic!() };
        assert!(whole.contains(long));
        assert!(title.contains('\u{2026}') && title.len() < whole.len(), "{title}");
    }

    #[test]
    fn own_cancel_goes_back_to_idle_but_a_version_cancel_fails() {
        let mut flow = waiting(files(&["a"]));
        assert_eq!(flow.cancel(), Cancel::Core(7));
        assert!(flow.is_active(), "until the core reports");
        flow.ended(7, "cancelled", Some("user"));
        assert_eq!(en(&flow), None);
        assert!(flow.attempt().is_none());

        let mut flow = waiting(files(&["a"]));
        flow.cancel();
        flow.ended(7, "cancelled", Some("version"));
        assert_eq!(flow.status(), Some(&Status::Failed {
            reason: Key::FailedVersion,
            can_retry: false
        }));
    }

    #[test]
    fn a_cancel_while_preparing_drops_the_preparation() {
        let mut flow = Flow::default();
        let run = flow.start(files(&["a"]), mac()).unwrap();
        assert_eq!(flow.cancel(), Cancel::Dropped);
        assert_eq!(en(&flow), None);
        assert!(flow.prepared(run, vec![Kind::File]).is_none(), "its answer comes too late");
        assert_eq!(flow.cancel(), Cancel::Nothing);
    }

    #[test]
    fn a_new_send_ignores_an_old_preparation() {
        let mut flow = Flow::default();
        let old = flow.start(files(&["a"]), mac()).unwrap();
        flow.cancel();
        let new = flow.start(files(&["b"]), mac()).unwrap();
        assert!(flow.prepared(old, vec![Kind::File]).is_none());
        assert_eq!(flow.prepared(new, vec![Kind::File]).unwrap().items, files(&["b"]));
    }

    #[test]
    fn failures_map_reasons_and_retry_starts_again() {
        let mut flow = waiting(files(&["a"]));
        flow.ended(7, "failed", Some("connection"));
        assert_eq!(flow.status(), Some(&Status::Failed {
            reason: Key::FailedConnection,
            can_retry: true
        }));
        assert_eq!(flow.ring(), None);
        let run = flow.retry().unwrap();
        assert_eq!(flow.status(), Some(&Status::Preparing));
        assert_eq!(flow.prepared(run, vec![Kind::File]).unwrap().items, files(&["a"]));
        assert_eq!(reason_key(Some("something new")), Key::FailedInternal);
        assert_eq!(reason_key(Some("insufficient_storage")), Key::FailedPeerStorage);
        assert_eq!(reason_key(Some("no_images")), Key::FailedNoImages);
        assert_eq!(reason_key(None), Key::FailedInternal);
    }

    #[test]
    fn a_refused_link_goes_again_as_text() {
        let items = Items {
            texts: vec!["note".into()],
            urls: vec!["https://bad".into()],
            ..Items::default()
        };
        let mut flow = Flow::default();
        let run = flow.start(items.clone(), mac()).unwrap();
        flow.prepared(run, Kind::all(&items, |_| false));
        let again = flow.refused(Refusal::BadUrl).unwrap();
        assert_eq!(again.items.texts, ["note", "https://bad"]);
        assert!(again.items.urls.is_empty());
        flow.sent(3);
        flow.ended(3, "done", None);
        let Some(Panel::Done(Outcome::Sent { summary, .. })) = en(&flow) else { panic!() };
        assert_eq!(summary, "2 texts");
    }

    #[test]
    fn other_refusals_fail_with_no_retry() {
        for (refusal, reason) in [
            (Refusal::TextTooLarge, Key::FailedTextTooLarge),
            (Refusal::ImageTooLarge, Key::FailedImageTooLarge),
            (Refusal::Other, Key::FailedInternal),
            (Refusal::BadUrl, Key::FailedInternal),
        ] {
            let mut flow = Flow::default();
            let run = flow.start(files(&["a"]), mac()).unwrap();
            flow.prepared(run, vec![Kind::File]);
            assert!(flow.refused(refusal).is_none());
            assert_eq!(flow.status(), Some(&Status::Failed { reason, can_retry: false }));
            assert!(flow.retry().is_none());
        }
        let mut flow = Flow::default();
        flow.start(files(&["a"]), mac());
        flow.device_gone();
        assert_eq!(flow.status(), Some(&Status::Failed {
            reason: Key::FailedConnection,
            can_retry: true
        }));
    }

    #[test]
    fn nothing_starts_while_a_transfer_runs() {
        let mut flow = waiting(files(&["a"]));
        assert_eq!(flow.start(files(&["b"]), mac()), None);
        assert_eq!(flow.attempt().unwrap().items, files(&["a"]));
        assert!(!flow.dismiss(), "a running transfer cannot be closed");
    }

    #[test]
    fn a_lone_stranger_waits_for_a_row_click() {
        let visible = [device(2, DeviceStatus::Visible)];
        let mut coordinator = Coordinator::default();
        assert_eq!(coordinator.route(files(&["a"]), &visible), Routed::Pending);
        assert!(coordinator.flow.attempt().is_none(), "nothing went to the stranger");
        let Panel::Idle(idle) = coordinator.panel(&Idle::default(), Language::En, &NumberStyle::default())
        else {
            panic!()
        };
        assert_eq!(idle.notice.as_deref(), Some("Choose a device to send to"));
        assert!(coordinator.pick(2, &visible).is_some(), "a click on its row sends");
        assert_eq!(coordinator.flow.attempt().unwrap().device.key, 2);
    }

    #[test]
    fn items_go_straight_out_only_to_a_lone_paired_device() {
        let mut coordinator = Coordinator::default();
        assert!(matches!(coordinator.route(files(&["a"]), &[mac()]), Routed::Started(_)));

        for devices in [vec![device(2, DeviceStatus::Visible)], vec![mac(), device(2, DeviceStatus::Paired)], vec![]] {
            let mut coordinator = Coordinator::default();
            assert_eq!(coordinator.route(files(&["a"]), &devices), Routed::Pending);
            assert!(coordinator.has_pending());
            let idle = coordinator.panel(&Idle::default(), Language::En, &NumberStyle::default());
            let Panel::Idle(idle) = idle else { panic!() };
            assert_eq!(idle.notice.as_deref(), Some("Choose a device to send to"));
        }
    }

    #[test]
    fn a_row_click_sends_what_waits() {
        let devices = [mac(), device(2, DeviceStatus::Visible)];
        let mut coordinator = Coordinator::default();
        assert_eq!(coordinator.route(files(&["a"]), &devices), Routed::Pending);
        assert_eq!(coordinator.pick(9, &devices), None, "no such device");
        assert!(coordinator.has_pending());
        assert!(coordinator.pick(2, &devices).is_some());
        assert!(!coordinator.has_pending());
        assert_eq!(coordinator.flow.attempt().unwrap().device.key, 2);
        let panel = coordinator.panel(&Idle::default(), Language::En, &NumberStyle::default());
        assert!(matches!(panel, Panel::Transfer(_)));
        assert_eq!(coordinator.pick(2, &devices), None, "nothing waits now");
    }

    #[test]
    fn routing_refuses_during_a_transfer_and_for_nothing() {
        let mut coordinator = Coordinator::default();
        assert_eq!(coordinator.route(Items::default(), &[mac()]), Routed::Refused);
        coordinator.route(files(&["a"]), &[mac()]);
        assert_eq!(coordinator.route(files(&["b"]), &[mac()]), Routed::Refused);
        assert_eq!(coordinator.flow.attempt().unwrap().items, files(&["a"]));
    }

    #[test]
    fn a_new_choice_replaces_a_result_on_show() {
        let mut coordinator = Coordinator::default();
        let Routed::Started(run) = coordinator.route(files(&["a"]), &[mac()]) else {
            panic!()
        };
        coordinator.flow.prepared(run, vec![Kind::File]);
        coordinator.flow.sent(1);
        coordinator.flow.ended(1, "declined", None);
        assert!(matches!(coordinator.route(files(&["b"]), &[mac()]), Routed::Started(_)));
        assert_eq!(coordinator.flow.status(), Some(&Status::Preparing));
    }

    #[test]
    fn closing_the_panel_drops_what_waits_and_a_result_but_not_a_transfer() {
        let devices = [mac(), device(2, DeviceStatus::Paired)];
        let mut coordinator = Coordinator::default();
        coordinator.route(files(&["a"]), &devices);
        coordinator.panel_closed();
        assert!(!coordinator.has_pending());
        let Panel::Idle(idle) = coordinator.panel(&Idle::default(), Language::En, &NumberStyle::default())
        else {
            panic!()
        };
        assert_eq!(idle.notice, None);

        coordinator.route(files(&["a"]), &[mac()]);
        coordinator.panel_closed();
        assert!(coordinator.flow.is_active(), "a send runs on with its ring");
    }

    #[test]
    fn an_empty_clipboard_says_so_until_the_panel_closes() {
        let mut coordinator = Coordinator::default();
        coordinator.clipboard_empty();
        let notice = |coordinator: &Coordinator| match coordinator.panel(&Idle::default(), Language::En, &NumberStyle::default()) {
            Panel::Idle(idle) => idle.notice,
            _ => panic!(),
        };
        assert_eq!(notice(&coordinator).as_deref(), Some("Nothing to send on the clipboard"));
        coordinator.panel_closed();
        assert_eq!(notice(&coordinator), None);
    }
}
