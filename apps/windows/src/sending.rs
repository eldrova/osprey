//! Sending on Windows: one outgoing transfer, from a drop, a button, a row click or Send To to
//! its result. The rules are `osprey_ui::send`, tested on the Mac; this module only runs them on
//! the UI thread and feeds them from the engine, the preparation thread and the Send To pipe.
//!
//! The engine's events, a preparation's answer and paths from the pipe arrive on other
//! threads. Each is queued as an owned value, and `WM_SENDING` is posted to the flyout when the
//! queue was empty, as `discovery` does. The UI thread drains the queue. Nothing here is ever
//! dropped from the queue: an `ended` that went missing would leave a transfer on show for good.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc;

use osprey_core::engine::{Ended, Event};
use osprey_ui::format::NumberStyle;
use osprey_ui::panel::{Device, Idle, Panel};
use osprey_ui::send::{Cancel, Coordinator, Items, Kind, Refusal, Routed};
use osprey_ui::{Language, preview as rules};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::{discovery, preview, shell};

/// Posted to the flyout when the queue gets its first entry.
pub const WM_SENDING: u32 = WM_APP + 6;

/// Send To hands over at most this many batches before the UI thread drains them. More are
/// dropped: each is a person's choice, and a flood of them is not.
const PATH_BATCHES: usize = 16;

enum Message {
    Core(Event),
    /// `image` is the PNG of a clipboard picture, or None when there is none or it could not
    /// be made; `items.image` tells the two apart.
    Prepared { run: u64, kinds: Vec<Kind>, preview: Option<Vec<u8>>, image: Option<Vec<u8>> },
    Paths(Vec<PathBuf>),
    /// A received image's `ended`, its bytes gone, once the copy thread tried the clipboard.
    ImageCopied { ended: Box<Ended>, copied: bool },
}

static QUEUE: Mutex<VecDeque<Message>> = Mutex::new(VecDeque::new());
/// The flyout, which owns the message loop.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// A `WM_SENDING` is on its way. Cleared by `drain`, and by a post that failed.
static WAKE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static SEND: RefCell<Coordinator> = RefCell::new(Coordinator::default());
}

fn post(message: Message) {
    {
        let mut queue = QUEUE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(message, Message::Paths(_))
            && queue.iter().filter(|queued| matches!(queued, Message::Paths(_))).count() >= PATH_BATCHES
        {
            return;
        }
        queue.push_back(message);
    }
    if !WAKE.swap(true, Ordering::AcqRel) {
        let hwnd = HWND(WINDOW.load(Ordering::Acquire) as *mut c_void);
        // SAFETY: posting to a window handle is safe even if it is gone; the call then fails.
        if unsafe { PostMessageW(Some(hwnd), WM_SENDING, WPARAM(0), LPARAM(0)) }.is_err() {
            WAKE.store(false, Ordering::Release);
        }
    }
}

/// Where `WM_SENDING` goes. Before this, queued messages wait.
pub fn init(hwnd: HWND) {
    WINDOW.store(hwnd.0 as isize, Ordering::Release);
}

/// A transfer's event from the engine's thread: progress, `ended`, and an `ask` or
/// `auto_accepted`, which go to `receiving` in the same order, with a receive's progress.
pub fn post_core(event: Event) {
    post(Message::Core(event));
}

/// Paths from the Send To pipe's thread.
pub fn post_paths(paths: Vec<PathBuf>) {
    if !paths.is_empty() {
        post(Message::Paths(paths));
    }
}

/// What a drain changed.
#[derive(Default)]
pub struct Drained {
    /// What the panel shows for sending may have changed.
    pub changed: bool,
    /// Paths Send To handed over, for the caller to route with the devices on show.
    pub paths: Vec<Vec<PathBuf>>,
    /// Asks, receive progress and receive endings, in the order they came, for `receiving`.
    pub received: Vec<Event>,
    /// For each received image's ending in `received`, whether it reached the clipboard.
    pub images_copied: Vec<(u64, bool)>,
}

/// Handles what the other threads queued.
pub fn drain() -> Drained {
    WAKE.store(false, Ordering::Release);
    let messages = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    let mut drained = Drained::default();
    for message in messages {
        match message {
            // The engine's ids are one for each transfer in either direction, so a progress
            // that is not the send's is a receive's, and keeps its place among the receive's
            // events, after its `ask` and before its `ended`.
            Message::Core(event @ Event::Progress { id, .. })
                if with(|send| send.flow.transfer()).flatten() != Some(id) =>
            {
                drained.received.push(event);
            }
            Message::Core(Event::Progress {
                id,
                bytes_done,
                bytes_total,
                current_name,
                seconds_left,
            }) => {
                drained.changed |= with(|send| {
                    send.flow.progress(id, bytes_done, bytes_total, current_name, seconds_left)
                })
                .unwrap_or(false);
            }
            Message::Core(event @ (Event::Ask(_) | Event::AutoAccepted(_))) => {
                drained.received.push(event);
            }
            Message::Core(Event::Ended(ended)) if ended.direction == "receive" => {
                drained.received.push(Event::Ended(ended));
            }
            Message::Core(Event::Ended(ended)) => {
                // Asks refused before anyone was asked carry ids this flow never had, so it
                // ignores them.
                drained.changed |=
                    with(|send| send.flow.ended(ended.id, ended.state, ended.reason)).unwrap_or(false);
            }
            Message::Core(_) => {}
            Message::Prepared { run, kinds, preview, image } => {
                drained.changed |= prepared(run, kinds, preview, image);
            }
            Message::Paths(paths) => drained.paths.push(paths),
            Message::ImageCopied { ended, copied } => {
                drained.images_copied.push((ended.id, copied));
                drained.received.push(Event::Ended(*ended));
            }
        }
    }
    drained
}

/// The image copy: whether a thread runs, and the next image for it. The clipboard holds one
/// picture, so one copy runs at a time and a newer image replaces one still waiting, which
/// keeps at most two received images in memory past the engine's own limit.
struct Copying {
    running: bool,
    next: Option<Ended>,
}

static COPYING: Mutex<Copying> = Mutex::new(Copying { running: false, next: None });

fn copying() -> std::sync::MutexGuard<'static, Copying> {
    COPYING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Puts a received image on the clipboard on a thread of its own, since the PNG decodes first,
/// and hands its `ended` back through the queue with the answer. Nothing else of that receive
/// follows its `ended`, so it loses no order by waiting. An image a newer one replaces before
/// its turn comes back as not copied.
pub fn copy_image(ended: Ended) {
    {
        let mut copying = copying();
        if let Some(old) = copying.next.replace(ended) {
            post(Message::ImageCopied { ended: Box::new(old), copied: false });
        }
        if copying.running {
            return;
        }
        copying.running = true;
    }
    let window = WINDOW.load(Ordering::Acquire);
    let work = move || {
        loop {
            let Some(mut ended) = ({
                let mut copying = copying();
                let next = copying.next.take();
                copying.running = next.is_some();
                next
            }) else {
                return;
            };
            let copied = copy_one(&mut ended, HWND(window as *mut c_void));
            post(Message::ImageCopied { ended: Box::new(ended), copied });
        }
    };
    // The image waits in the slot, so if no thread starts, it still goes back, uncopied.
    if std::thread::Builder::new().name("osprey-copy-image".into()).spawn(work).is_err() {
        let mut copying = copying();
        copying.running = false;
        if let Some(ended) = copying.next.take() {
            post(Message::ImageCopied { ended: Box::new(ended), copied: false });
        }
    }
}

/// Decodes `ended`'s image, puts it on the clipboard and lets its bytes go.
fn copy_one(ended: &mut Ended, hwnd: HWND) -> bool {
    let Some(png) = ended.image.take() else {
        return false;
    };
    preview::decode_received(&png)
        .map(|pixels| osprey_ui::clip::to_dibv5(&pixels))
        .is_some_and(|dib| shell::write_picture(hwnd, &dib, &png))
}

fn with<T>(action: impl FnOnce(&mut Coordinator) -> T) -> Option<T> {
    SEND.with(|send| send.try_borrow_mut().ok().map(|mut send| action(&mut send)))
}

/// Routes chosen, dropped or passed items, and starts preparing a send that goes at once.
pub fn route(items: Items, devices: &[Device]) -> Routed {
    let routed = with(|send| send.route(items, devices)).unwrap_or(Routed::Refused);
    if let Routed::Started(run) = routed {
        prepare(run);
    }
    routed
}

/// A click on a device row: sends what waits for one.
pub fn pick(key: u64, devices: &[Device]) -> bool {
    match with(|send| send.pick(key, devices)).flatten() {
        Some(run) => {
            prepare(run);
            true
        }
        None => false,
    }
}

/// Try Again.
pub fn retry() -> bool {
    match with(|send| send.flow.retry()).flatten() {
        Some(run) => {
            prepare(run);
            true
        }
        None => false,
    }
}

/// Cancel on a transfer on show. Returns whether what shows changed at once.
pub fn cancel() -> bool {
    match with(|send| send.flow.cancel()).unwrap_or(Cancel::Nothing) {
        Cancel::Core(id) => {
            discovery::cancel(id);
            false
        }
        Cancel::Dropped => true,
        Cancel::Nothing => false,
    }
}

pub fn clipboard_empty() {
    with(Coordinator::clipboard_empty);
}

pub fn panel_closed() {
    with(Coordinator::panel_closed);
}

/// The panel closed on receiving: only items waiting for a device go.
pub fn panel_closed_behind() {
    with(Coordinator::panel_closed_behind);
}

/// A send, its result or items waiting for a device are on show when receiving is not.
pub fn has_shown() -> bool {
    with(|send| send.has_shown()).unwrap_or(false)
}

/// Runs `read` on the send coordinator, for receiving's choice of what shows.
pub fn with_coordinator<T>(read: impl FnOnce(&Coordinator) -> T) -> Option<T> {
    SEND.with(|send| send.try_borrow().ok().map(|send| read(&send)))
}

/// Whether a drop could start a send now.
pub fn accepts_drop() -> bool {
    with(|send| !send.flow.is_active()).unwrap_or(false)
}

/// The send's result asks for a person's attention.
pub fn needs_attention() -> bool {
    with(|send| send.flow.needs_attention()).unwrap_or(false)
}

/// The tray ring, 0 to 1, or None when no transfer runs.
pub fn ring() -> Option<f32> {
    with(|send| send.flow.ring()).flatten()
}

/// What the panel shows: the transfer, or `idle` with any notice.
pub fn panel(idle: &Idle, language: Language, numbers: &NumberStyle) -> Panel {
    with(|send| send.panel(idle, language, numbers)).unwrap_or_else(|| Panel::Idle(idle.clone()))
}

/// Reads the kinds and the preview of run `run`'s items on a thread of its own, since both
/// read the disk, which can be a slow network share, and posts the answer. A clipboard picture
/// is encoded as PNG there too, with its preview, and no time limit, since it is in memory.
fn prepare(run: u64) {
    let Some(items) = with(|send| send.flow.attempt().map(|attempt| attempt.items.clone())).flatten()
    else {
        return;
    };
    let work = move || {
        let kinds = Kind::all(&items, is_dir);
        let (preview, image) = match &items.image {
            Some(picture) => match preview::picture(picture) {
                Some(made) => (made.preview, Some(made.png)),
                None => (None, None),
            },
            None => (limited_preview(&items.paths), None),
        };
        post(Message::Prepared { run, kinds, preview, image });
    };
    if std::thread::Builder::new().name("osprey-prepare".into()).spawn(work).is_err() {
        // No thread: send without a preview, with kinds by name.
        let kinds = with(|send| {
            send.flow.attempt().map(|attempt| Kind::all(&attempt.items, |_| false))
        })
        .flatten()
        .unwrap_or_default();
        post(Message::Prepared { run, kinds, preview: None, image: None });
    }
}

fn is_dir(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// The preview of the first image, or None after `rules::TIME_LIMIT`: a slow file must not hold
/// up the send. The thread making it then ends on its own, and its answer goes nowhere.
fn limited_preview(paths: &[PathBuf]) -> Option<Vec<u8>> {
    let path = rules::first_image(paths)?.clone();
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("osprey-preview".into())
        .spawn(move || {
            let _ = sender.send(preview::make(&path));
        })
        .ok()?;
    receiver.recv_timeout(rules::TIME_LIMIT).ok().flatten()
}

/// A preparation's answer: send, unless that run was cancelled or replaced. A picture whose PNG
/// could not be made is over the core's limits, or nothing WIC reads.
fn prepared(run: u64, kinds: Vec<Kind>, preview: Option<Vec<u8>>, image: Option<Vec<u8>>) -> bool {
    let Some(mut attempt) = with(|send| send.flow.prepared(run, kinds).cloned()).flatten() else {
        return false;
    };
    if attempt.items.image.is_some() && image.is_none() {
        with(|send| {
            send.flow.refused(Refusal::ImageTooLarge);
        });
        return true;
    }
    let preview = preview.map(|jpeg| osprey_core::base64::encode(&jpeg));
    loop {
        match discovery::send(attempt.device.key, &attempt.items, preview.clone(), image.clone()) {
            None => {
                with(|send| send.flow.device_gone());
            }
            Some(Ok(id)) => {
                with(|send| send.flow.sent(id));
            }
            Some(Err(refusal)) => {
                if let Some(again) = with(|send| send.flow.refused(refusal).cloned()).flatten() {
                    attempt = again;
                    continue;
                }
            }
        }
        return true;
    }
}
