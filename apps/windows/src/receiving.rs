//! Receiving on Windows: every Ask, running receive and result, from the engine's events to a
//! person's answer. The rules are `osprey_ui::receive`, tested on the Mac; this module holds its
//! state on the UI thread, decodes a peer's preview, and reads the receive folder setting.
//!
//! The engine's events reach it through the `sending` queue, which never drops one and keeps
//! their order, so an `ended` never comes before its `ask`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use osprey_core::engine::{Ended, IncomingAsk};
use osprey_core::wire::Trust;
use osprey_ui::preview::Pixels;
use osprey_ui::receive::{self, Ask, AskItem, Change, Ending, Flow, Folder, IncomingModel};
use osprey_ui::send::Coordinator;
use osprey_ui::{Language, NumberStyle};
use osprey_ui::panel::{DeviceKind, Panel};

use crate::preview;

/// The receive folder setting, in the data folder: the path on one line.
const FOLDER_SETTING: &str = "receive-folder";

#[derive(Default)]
struct State {
    flow: Flow,
    /// Each waiting Ask's preview, decoded once, for the tiles.
    previews: HashMap<u64, Rc<Pixels>>,
}

thread_local! {
    static RECEIVE: RefCell<State> = RefCell::new(State::default());
}

fn with<T>(action: impl FnOnce(&mut State) -> T) -> Option<T> {
    RECEIVE.with(|state| state.try_borrow_mut().ok().map(|mut state| action(&mut state)))
}

/// Where received files go: the folder chosen in settings while it is still a folder, else
/// Downloads, else `received` in the data folder. Read once at start, as on macOS. The folder
/// this exe sits in never receives (`Folder::choose`).
pub fn init(data_dir: &Path, downloads: Option<PathBuf>) -> Folder {
    let chosen = std::fs::read_to_string(data_dir.join(FOLDER_SETTING))
        .ok()
        .and_then(|text| receive::read_folder_setting(&text));
    let folder = choose(data_dir, chosen, downloads);
    with(|state| state.flow.folder = folder.clone());
    folder
}

/// A person chose a new receive folder. Asks from now on land in the folder this returns: the
/// chosen one, or what a start would take instead, as for the folder this exe sits in. Earlier
/// Asks keep theirs. The choice is saved as made, so the next start decides the same way.
pub fn set_folder(data_dir: &Path, path: PathBuf, downloads: Option<PathBuf>) -> Option<PathBuf> {
    let text = path.to_str()?;
    let _ = std::fs::create_dir_all(data_dir);
    std::fs::write(data_dir.join(FOLDER_SETTING), text).ok()?;
    let folder = choose(data_dir, Some(path), downloads);
    let path = folder.path.clone();
    with(|state| state.flow.folder = folder).map(|()| path)
}

fn choose(data_dir: &Path, chosen: Option<PathBuf>, downloads: Option<PathBuf>) -> Folder {
    let fallback = data_dir.join("received");
    let program = program_folder();
    let refused = |folder: &Path| match &program {
        Some(program) => receive::same_folder(&resolved(folder), program),
        // Nothing to compare with: only the data folder is sure to be another.
        None => true,
    };
    let folder = Folder::choose(chosen, downloads, fallback.clone(), Path::is_dir, refused);
    if folder.path == fallback {
        // A destination that is not there refuses every Ask.
        let _ = std::fs::create_dir_all(&fallback);
    }
    folder
}

/// The folder this exe sits in, with links and short names resolved.
fn program_folder() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    resolved(&exe).parent().map(Path::to_path_buf)
}

/// The path with links, junctions and short names resolved, or as it is when that fails.
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// What a person reads for the receive folder, for the settings view.
pub fn folder_name(language: Language) -> String {
    with(|state| state.flow.folder.name(language)).unwrap_or_default()
}

/// An `ask` or `auto_accepted` event. `kind` is the sender's row's kind, when it has one.
pub fn ask(ask: IncomingAsk, auto: bool, kind: Option<DeviceKind>, now: u64) -> Option<Change> {
    let pixels = ask
        .preview_jpeg
        .as_deref()
        .and_then(osprey_core::base64::decode)
        .and_then(|jpeg| preview::decode_incoming(&jpeg));
    let model = IncomingModel::new(&Ask {
        id: ask.id,
        device_id: ask.device_id,
        sender_name: ask.sender_name,
        paired: ask.trust == Trust::Paired,
        items: ask
            .items
            .into_iter()
            .map(|item| AskItem {
                kind: item.kind,
                path: item.path,
                content: item.content,
                preview: item.preview,
            })
            .collect(),
        total_size: ask.total_size,
        preview: pixels.is_some(),
        kind,
    });
    with(|state| {
        if auto {
            state.flow.auto_accepted(model)
        } else {
            if let Some(pixels) = pixels {
                state.previews.insert(ask.id, Rc::new(pixels));
            }
            state.flow.ask(model, now)
        }
    })
}

/// A `progress` event that was not the send's. Returns whether what the panel or the ring
/// show changed; an id no running receive has changes nothing.
pub fn progress(
    id: u64,
    done: u64,
    total: u64,
    current_name: Option<&str>,
    seconds_left: Option<u64>,
) -> bool {
    with(|state| state.flow.progress(id, done, total, current_name, seconds_left)).unwrap_or(false)
}

/// An `ended` event of a receive. `copy` puts accepted text on the clipboard, and
/// `image_copied` says whether an image that came got there.
pub fn ended(ended: &Ended, now: u64, image_copied: Option<bool>, copy: impl FnOnce(&str) -> bool)
    -> Option<Change> {
    let ending = Ending {
        id: ended.id,
        state: ended.state,
        reason: ended.reason,
        files: !ended.files.is_empty(),
        texts: &ended.texts,
        urls: &ended.urls,
        image_copied,
    };
    // The clipboard call can wait on another program, and messages sent meanwhile run here, so
    // no state of this module is borrowed across it.
    let text = with(|state| state.flow.copies(&ending)).flatten();
    let copied = text.is_some_and(|text| copy(&text));
    with(|state| {
        let change = state.flow.ended(&ending, now, |_| copied);
        forget_previews(state);
        change
    })
    .flatten()
}

/// Only a waiting Ask shows its preview.
fn forget_previews(state: &mut State) {
    let waiting: Vec<u64> = state.flow.asks().map(|ask| ask.id).collect();
    state.previews.retain(|id, _| waiting.contains(id));
}

/// Accept or Decline on the panel, for the Ask in front. Returns the id to answer and the change.
pub fn press(accept: bool, now: u64) -> Option<(u64, Change)> {
    with(|state| {
        let id = state.flow.asks().next()?.id;
        let change = state.flow.press(id, accept, now)?;
        forget_previews(state);
        Some((id, change))
    })
    .flatten()
}

/// Accept or Decline on a toast.
pub fn answer(id: u64, accept: bool, now: u64) -> Option<Change> {
    with(|state| {
        let change = state.flow.answer(id, accept, now);
        forget_previews(state);
        change
    })
    .flatten()
}

/// Cancel on a running receive on show: the id to cancel.
pub fn cancel() -> Option<u64> {
    with(|state| state.flow.cancel()).flatten()
}

/// Open on a link on show, after its reading time.
pub fn open_link(now: u64) -> Option<String> {
    with(|state| state.flow.open_link(now)).flatten()
}

pub fn dismiss(now: u64) {
    with(|state| state.flow.dismiss(now));
}

pub fn panel_closed(now: u64) {
    with(|state| state.flow.panel_closed(now));
}

/// A receive with this id runs. Only such a receive's image reaches the clipboard.
pub fn is_running(id: u64) -> bool {
    with(|state| state.flow.is_running(id)).unwrap_or(false)
}

pub fn has_result() -> bool {
    with(|state| state.flow.has_result()).unwrap_or(false)
}

pub fn has_asks() -> bool {
    with(|state| state.flow.asks().next().is_some()).unwrap_or(false)
}

pub fn has_shown() -> bool {
    with(|state| state.flow.has_shown()).unwrap_or(false)
}

pub fn shows_link() -> bool {
    with(|state| state.flow.shows_link()).unwrap_or(false)
}

/// The folder Open Folder shows.
pub fn shown_folder() -> PathBuf {
    with(|state| state.flow.shown_folder().path.clone()).unwrap_or_default()
}

/// The tray ring while a receive runs, filling with its progress.
pub fn ring() -> Option<f32> {
    with(|state| state.flow.ring()).flatten()
}

/// Whether receiving is on show rather than `send`, and what the panel shows for it then.
pub fn panel(send: &Coordinator, language: Language, numbers: &NumberStyle, now: u64)
    -> Option<Panel> {
    with(|state| {
        if !state.flow.shows_over(send, now) {
            return None;
        }
        state.flow.panel(language, numbers)
    })
    .flatten()
}

/// The preview of the Ask on show, for the renderer.
pub fn shown_preview() -> Option<Rc<Pixels>> {
    with(|state| {
        let id = state.flow.asks().next()?.id;
        state.previews.get(&id).cloned()
    })
    .flatten()
}

/// The Asks a toast should stand for, and each one's document. `panel_seen` is false while the
/// panel is closed or the screen is locked.
pub fn toasts(panel_seen: bool, launch: &str, language: Language, numbers: &NumberStyle)
    -> Vec<(u64, String)> {
    with(|state| {
        let wanted = state.flow.toasts(panel_seen);
        state
            .flow
            .asks()
            .filter(|ask| wanted.contains(&ask.id))
            .map(|ask| (ask.id, receive::toast_xml(ask, launch, language, numbers)))
            .collect()
    })
    .unwrap_or_default()
}
