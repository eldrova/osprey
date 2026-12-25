//! Discovery through Windows' own DNS-SD calls in dnsapi.dll: `DnsServiceRegister`,
//! `DnsServiceBrowse` and `DnsServiceResolve`. Nothing else is installed, and Bonjour for Windows
//! is not needed.
//!
//! The rules live in `osprey_core::discovery`, tested on the Mac: the TXT record, the peer table,
//! the browse bookkeeping, the last known addresses and which look-ups to start. This module only
//! moves data between them and the OS.
//!
//! DNS callbacks run on system threads and the engine's events on its own thread, so neither
//! touches the UI thread's state. Each copies what it got into owned values, frees what the OS
//! handed over, queues it, and posts `WM_DISCOVERY` to the flyout when the queue was empty. The UI
//! thread drains the queue. A callback carries a number as its context, never a pointer, so one
//! that comes after a cancel finds nothing to use. Nothing polls and nothing runs on a timer: work
//! happens when the OS reports something, when the engine answers, and when the panel opens.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use osprey_core::discovery::{
    self, AdvertiseAction, Advertiser, Browse, Directory, KnownAddresses, ServiceRecord, Target,
    Visibility,
};
use osprey_core::engine::{
    Config, ControlRequest, Controller, Engine, EngineError, Event, PairRequest, SendRequest,
};
use osprey_core::send::SendError;
use osprey_ui::control::device_key;
use osprey_ui::pair::{self, PairCore, Paired};
use osprey_ui::panel::{Device, DeviceKind, PairedDevice};
use osprey_ui::send::{Items, Refusal};
use osprey_ui::peer::{self, Found};
use windows::Win32::Foundation::{DNS_REQUEST_PENDING, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::NetworkManagement::Dns::{
    DNS_QUERY_REQUEST_VERSION1, DNS_RECORDW, DNS_SERVICE_BROWSE_REQUEST,
    DNS_SERVICE_BROWSE_REQUEST_0, DNS_SERVICE_CANCEL, DNS_SERVICE_INSTANCE,
    DNS_SERVICE_REGISTER_REQUEST, DNS_SERVICE_RESOLVE_REQUEST, DNS_TYPE_PTR, DNS_TYPE_SRV,
    DNS_TYPE_TEXT, DnsFree, DnsFreeRecordList, DnsServiceBrowse, DnsServiceBrowseCancel,
    DnsServiceConstructInstance, DnsServiceDeRegister, DnsServiceFreeInstance, DnsServiceRegister,
    DnsServiceResolve, DnsServiceResolveCancel,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{PCWSTR, PWSTR, w};

/// Posted to the flyout when the queue gets its first entry.
pub const WM_DISCOVERY: u32 = WM_APP + 5;

/// Where the app keeps its peer list and last known addresses, under `%LOCALAPPDATA%`.
const DATA_FOLDER: &str = "Osprey";
const ADDRESS_FILE: &str = "addresses.json";

/// A resolve that has not answered by the next panel open is cancelled, so its instance can be
/// resolved again.
const RESOLVE_PATIENCE: Duration = Duration::from_secs(10);

/// Resolves in flight, cancelled ones included until their callback comes.
const RESOLVE_LIMIT: usize = 2 * discovery::INSTANCE_LIMIT;

/// Browse reports queued and not yet drained. More are dropped: a flood of records must not grow
/// memory without end. Everything else is queued always, since each answers a request this
/// module made and a lost one would leave that request waiting for good.
const QUEUE_LIMIT: usize = 4 * discovery::INSTANCE_LIMIT;

/// The most TXT keys read from one resolve.
const PROPERTY_LIMIT: u32 = 64;

/// A resolve's TXT pairs and where the service listens.
type Resolution = (Vec<(String, Option<String>)>, Target);

/// What the other threads hand to the UI thread.
enum Message {
    Browsed { browse: usize, instance: String, present: bool },
    BrowseEnded { browse: usize },
    Resolved { token: usize, found: Option<Resolution> },
    Registered { registration: usize, ok: bool },
    Core(Event),
}

static QUEUE: Mutex<VecDeque<Message>> = Mutex::new(VecDeque::new());
/// The flyout, which owns the message loop.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// A `WM_DISCOVERY` is on its way, so another push need not post one. Cleared by `drain`, and
/// by a post that failed, so the next push tries again.
static WAKE: AtomicBool = AtomicBool::new(false);

fn post(message: Message) {
    {
        let mut queue = QUEUE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.len() >= QUEUE_LIMIT && matches!(message, Message::Browsed { .. }) {
            return;
        }
        queue.push_back(message);
    }
    if !WAKE.swap(true, Ordering::AcqRel) {
        let hwnd = HWND(WINDOW.load(Ordering::Acquire) as *mut c_void);
        // SAFETY: posting to a window handle is safe even if it is gone; the call then fails.
        if unsafe { PostMessageW(Some(hwnd), WM_DISCOVERY, WPARAM(0), LPARAM(0)) }.is_err() {
            WAKE.store(false, Ordering::Release);
        }
    }
}

/// Everything discovery holds on the UI thread.
struct Discovery {
    engine: Engine,
    /// The record's `vis`, one registration request at a time.
    advertiser: Advertiser,
    /// Pairing results for the UI thread's pairing flow, taken by `drain`.
    pairing: Vec<pair::Event>,
    directory: Directory,
    browse: Browse,
    port: u16,
    advertised_id: String,
    /// Every registration request by number, kept until the process ends, since the OS reads
    /// one until its deregistration answers.
    registrations: HashMap<u64, Registration>,
    browser: Option<Browser>,
    browses: usize,
    /// Whether an ended browse was restarted at once since the panel last opened. A browse
    /// that keeps failing then waits for the next open instead of looping.
    restarted: bool,
    /// Requests the OS may still read, kept until the process ends.
    retired_browsers: Vec<Browser>,
    resolves: HashMap<usize, Resolve>,
    next_token: usize,
}

thread_local! {
    static DISCOVERY: RefCell<Option<Discovery>> = const { RefCell::new(None) };
}

/// Starts the engine, advertises this device and browses for others. Returns false without the
/// engine, as when the port cannot be opened or the sealed identity does not open: the panel
/// then runs with an empty list and says so.
pub fn start(hwnd: HWND, destination: PathBuf, heif: bool) -> bool {
    WINDOW.store(hwnd.0 as isize, Ordering::Release);
    let data_dir = data_dir();
    let config = Config {
        name: clipped(host_name().unwrap_or_default(), "Windows PC"),
        model: clipped(model().unwrap_or_default(), "PC"),
        destination,
        data_dir: data_dir.clone(),
        heif,
        image: true,
        listen: None,
    };
    // The key and certificate, sealed with DPAPI. A sealed file that does not open stops the
    // start, and is kept: a new identity would lose every pairing.
    let mut secrets = crate::secrets::store(&data_dir);
    let sink = |event: Event| match event {
        Event::LookedUp { .. }
        | Event::LookUpFailed { .. }
        | Event::Paired { .. }
        | Event::PairFailed { .. } => {
            post(Message::Core(event));
        }
        // This device's own control sessions. Nobody controls a Windows PC.
        Event::ControlStarted { .. } | Event::ControlEnded { .. } => crate::control::post_core(event),
        // Every progress, every ending and every Ask, through one queue that never drops
        // one and keeps their order. `sending` hands the receiving ones on.
        Event::Progress { .. } | Event::Ended(_) | Event::Ask(_) | Event::AutoAccepted(_) => {
            crate::sending::post_core(event);
        }
    };
    let Ok(engine) = Engine::start(config, &mut secrets, sink) else {
        return false;
    };
    // A broken file is never overwritten: the addresses then live in memory for this run.
    let known = KnownAddresses::open(data_dir.join(ADDRESS_FILE)).unwrap_or_default();
    let mut directory = Directory::new(engine.advertised_id(), known);
    if let Ok(peers) = engine.peers() {
        directory.set_paired(&peers);
    }
    let mut browse = Browse::default();
    browse.prefer(directory.paired_ids());
    let mut state = Discovery {
        port: engine.port(),
        advertised_id: engine.advertised_id().to_owned(),
        engine,
        advertiser: Advertiser::new(Visibility::Paired),
        pairing: Vec::new(),
        directory,
        browse,
        registrations: HashMap::new(),
        browser: None,
        browses: 0,
        restarted: false,
        retired_browsers: Vec::new(),
        resolves: HashMap::new(),
        next_token: 0,
    };
    let first = state.advertiser.start(crate::system::now_ms());
    state.advertise(first);
    state.start_browse();
    DISCOVERY.with(|discovery| discovery.replace(Some(state)));
    true
}

/// Takes the device off the network and stops the engine, which waits at most
/// `osprey_core::engine::STOP_WAIT`.
pub fn stop() {
    let Some(mut state) = DISCOVERY.with(|discovery| discovery.borrow_mut().take()) else {
        return;
    };
    if let Some(registration) =
        state.advertiser.current().and_then(|number| state.registrations.get(&number))
    {
        // SAFETY: the request this registration made, still alive.
        let _ = unsafe { DnsServiceDeRegister(&*registration.request, None) };
    }
    if let Some(browser) = &state.browser {
        // SAFETY: the cancel handle this browse filled.
        let _ = unsafe { DnsServiceBrowseCancel(&*browser.cancel) };
    }
    for resolve in state.resolves.values().filter(|resolve| !resolve.cancelled) {
        // SAFETY: the cancel handle this resolve filled.
        let _ = unsafe { DnsServiceResolveCancel(&*resolve.cancel) };
    }
    state.engine.stop();
    // The OS may still call back while the process ends, with the numbers it was given. The
    // buffers it reads stay alive until then.
    std::mem::forget(std::mem::take(&mut state.registrations));
    std::mem::forget(state.browser.take());
    std::mem::forget(std::mem::take(&mut state.resolves));
    std::mem::forget(std::mem::take(&mut state.retired_browsers));
}

/// What `drain` found: the new rows when they may have changed, and pairing results.
#[derive(Default)]
pub struct Drained {
    pub rows: Option<Vec<Device>>,
    pub pairing: Vec<pair::Event>,
}

/// Handles what the other threads queued.
pub fn drain() -> Drained {
    // Before the queue is taken, so a push after the take posts again.
    WAKE.store(false, Ordering::Release);
    let messages = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    with_state(|state| {
        let mut rows = false;
        for message in messages {
            rows |= state.handle(message);
        }
        Drained {
            rows: rows.then(|| state.rows()),
            pairing: std::mem::take(&mut state.pairing),
        }
    })
    .unwrap_or_default()
}

/// The rows as they are now.
pub fn rows() -> Vec<Device> {
    with_state(|state| state.rows()).unwrap_or_default()
}

/// The engine's side of pairing and visible mode, for `osprey_ui::pair`.
pub struct Core;

impl PairCore for Core {
    fn show_code(&mut self) -> Option<String> {
        with_state(|state| state.engine.show_code().ok()).flatten()
    }

    fn hide_code(&mut self) {
        with_state(|state| state.engine.hide_code());
    }

    /// Pairs with the device of the row with `key`, at the address and with the whole device
    /// id its look-up proved, so a code only pins the chosen device.
    fn pair(&mut self, code: &str, key: u64) -> Option<u64> {
        with_state(|state| {
            let seen = state
                .directory
                .devices()
                .into_iter()
                .find(|seen| device_key(&seen.id) == Some(key))?;
            let request = PairRequest {
                host: seen.target.host.clone(),
                port: seen.target.port,
                code: code.to_owned(),
                device_id: Some(seen.device_id.clone()),
            };
            state.engine.pair(request).ok()
        })
        .flatten()
    }

    fn cancel(&mut self, id: u64) {
        with_state(|state| {
            let _ = state.engine.cancel(id);
        });
    }

    /// The core's own visible mode, and the record's `vis`, which needs a new registration.
    fn set_visible(&mut self, on: bool) {
        with_state(|state| {
            state.engine.set_visible(on);
            let visibility = if on { Visibility::Everyone } else { Visibility::Paired };
            let action = state.advertiser.want(visibility, crate::system::now_ms());
            state.advertise(action);
        });
    }
}

/// The settings view's paired devices, or None when the list cannot be read.
pub fn paired() -> Option<Vec<PairedDevice>> {
    with_state(|state| {
        let peers = state.engine.peers().ok()?;
        Some(pair::paired_devices(peers.iter().map(|peer| Paired {
            device_id: &peer.device_id,
            name: &peer.name,
            custom_name: peer.custom_name.as_deref(),
            windows: peer.os == osprey_core::wire::Os::Windows,
            auto_accept: peer.auto_accept,
        })))
    })
    .flatten()
}

/// The device id of the paired device with `key`.
fn paired_id(state: &Discovery, key: u64) -> Option<String> {
    let peers = state.engine.peers().ok()?;
    peers
        .into_iter()
        .find(|peer| peer.device_id.get(..16).and_then(device_key) == Some(key))
        .map(|peer| peer.device_id)
}

/// Auto-accept for the paired device with `key`. False when the change did not go through.
pub fn set_auto_accept(key: u64, on: bool) -> bool {
    with_state(|state| {
        let Some(device_id) = paired_id(state, key) else {
            return false;
        };
        state.engine.set_auto_accept(&device_id, on).is_ok()
    })
    .unwrap_or(false)
}

/// Names the paired device with `key` on this PC only, or gives it its own name back with
/// `None`, and looks it up again, since its row takes the name from a look-up. False when the
/// engine refused the name or the change did not go through.
pub fn set_name(key: u64, name: Option<&str>) -> bool {
    with_state(|state| {
        let Some(device_id) = paired_id(state, key) else {
            return false;
        };
        if state.engine.set_peer_name(&device_id, name).is_err() {
            return false;
        }
        state.paired_changed(&device_id);
        true
    })
    .unwrap_or(false)
}

/// Removes the pairing with `key`, and looks the device up again, since its row's `paired` is
/// this device's record at the last look-up. False when the change did not go through.
pub fn forget(key: u64) -> bool {
    with_state(|state| {
        let Some(device_id) = paired_id(state, key) else {
            return false;
        };
        if state.engine.forget_peer(&device_id).is_err() {
            return false;
        }
        state.paired_changed(&device_id);
        true
    })
    .unwrap_or(false)
}

/// Removes every pairing, and looks each device up again. Their last known addresses go with
/// them. False when any removal did not go through; the ones before it stay removed.
pub fn forget_all() -> bool {
    with_state(|state| {
        let Ok(peers) = state.engine.peers() else {
            return false;
        };
        let mut worked = true;
        for peer in &peers {
            if state.engine.forget_peer(&peer.device_id).is_err() {
                worked = false;
                break;
            }
        }
        for peer in &peers {
            state.paired_changed(&peer.device_id);
        }
        worked
    })
    .unwrap_or(false)
}

/// The panel opened: retry what is broken, refresh the records, and try paired devices that no
/// browse found at their last known address, once each. Rows change later, as answers come.
pub fn panel_opened() {
    with_state(|state| {
        state.restarted = false;
        let action = state.advertiser.panel_opened(crate::system::now_ms());
        state.advertise(action);
        if state.browser.is_none() {
            state.start_browse();
        }
        state.give_up_slow_resolves();
        for instance in state.browse.refresh() {
            state.resolve(&instance);
        }
        state.directory.panel_opened(&mut state.engine);
    });
}

/// Sends `items` to the device whose row has `key`, at the address and with the device id its
/// look-up proved. None when there is no engine or no such device any more.
pub fn send(key: u64, items: &Items, preview_jpeg: Option<String>, image: Option<Vec<u8>>)
    -> Option<Result<u64, Refusal>> {
    with_state(|state| {
        let seen = state
            .directory
            .devices()
            .into_iter()
            .find(|seen| device_key(&seen.id) == Some(key))?;
        let request = SendRequest {
            host: seen.target.host.clone(),
            port: seen.target.port,
            device_id: Some(seen.device_id.clone()),
            paths: items.paths.clone(),
            texts: items.texts.clone(),
            urls: items.urls.clone(),
            preview_jpeg,
            image,
        };
        Some(state.engine.send(request).map_err(|err| match err {
            EngineError::Send(SendError::BadUrl) => Refusal::BadUrl,
            EngineError::Send(SendError::TextTooLarge(_) | SendError::AskTextTooLarge(_)) => {
                Refusal::TextTooLarge
            }
            EngineError::Send(SendError::BadImage(_)) => Refusal::ImageTooLarge,
            _ => Refusal::Other,
        }))
    })
    .flatten()
}

/// Answers Ask `id`. An Ask the engine no longer has, because it ran out, is no error here:
/// its `ended` is on its way.
pub fn respond(id: u64, accept: bool) {
    with_state(|state| {
        let _ = state.engine.respond(id, accept);
    });
}

/// The folder for Asks from now on.
pub fn set_destination(path: PathBuf) {
    with_state(|state| {
        let _ = state.engine.set_destination(path);
    });
}

/// The kind of the row whose look-up proved `device_id`, for an Ask's avatar.
pub fn kind_of(device_id: &str) -> Option<DeviceKind> {
    with_state(|state| {
        let seen = state.directory.devices().into_iter().find(|seen| seen.device_id == device_id)?;
        let key = device_key(&seen.id)?;
        state.rows().into_iter().find(|row| row.key == key).map(|row| row.kind)
    })
    .flatten()
}

/// The paired Mac Ctrl+F1 controls, and its name for a sentence.
pub struct ControlTarget {
    pub request: ControlRequest,
    pub name: String,
}

pub fn control_target() -> Option<ControlTarget> {
    with_state(|state| {
        let seen = osprey_core::discovery::control_target(state.directory.devices())?;
        let name = osprey_ui::peer::device_name([seen.name.as_str()], &seen.device_id).for_title().isolated();
        Some(ControlTarget {
            request: ControlRequest {
                host: seen.target.host.clone(),
                port: seen.target.port,
                device_id: seen.device_id.clone(),
            },
            name,
        })
    })
    .flatten()
}

/// Starts a control session. Its `control_started` and `control_ended` go to `control`.
pub fn control(request: ControlRequest) -> Option<(u64, Controller)> {
    with_state(|state| state.engine.control(request).ok()).flatten()
}

/// Asks the engine to stop a transfer. Its `ended` follows.
pub fn cancel(id: u64) {
    with_state(|state| {
        let _ = state.engine.cancel(id);
    });
}

fn with_state<T>(action: impl FnOnce(&mut Discovery) -> T) -> Option<T> {
    DISCOVERY.with(|discovery| {
        let mut discovery = discovery.try_borrow_mut().ok()?;
        discovery.as_mut().map(action)
    })
}

impl Discovery {
    fn handle(&mut self, message: Message) -> bool {
        match message {
            Message::Browsed { browse, instance, present } => {
                if browse != self.browses || self.browser.is_none() {
                    return false;
                }
                if present {
                    let found = self.browse.found(&instance);
                    if found.resolve {
                        self.resolve(&instance);
                    }
                    found.changed && self.services_changed()
                } else {
                    self.browse.lost(&instance) && self.services_changed()
                }
            }
            Message::BrowseEnded { browse } => {
                if browse != self.browses {
                    return false;
                }
                if let Some(browser) = self.browser.take() {
                    self.retired_browsers.push(browser);
                }
                let rows = self.browse.clear() && self.services_changed();
                if !self.restarted {
                    self.restarted = true;
                    self.start_browse();
                }
                rows
            }
            Message::Resolved { token, found } => {
                let Some(resolve) = self.resolves.remove(&token) else {
                    return false;
                };
                if resolve.cancelled {
                    return false;
                }
                match found {
                    Some((txt, target)) => {
                        self.browse.resolved(&resolve.instance, txt, target) && self.services_changed()
                    }
                    None => {
                        self.browse.resolve_failed(&resolve.instance);
                        false
                    }
                }
            }
            Message::Registered { registration, ok } => {
                let now = crate::system::now_ms();
                let action = self.advertiser.answered(registration as u64, ok, now);
                self.advertise(action);
                false
            }
            Message::Core(Event::Paired { id, device_id, name, .. }) => {
                self.pairing.push(pair::Event::paired(id, &name, &device_id));
                self.paired_changed(&device_id)
            }
            Message::Core(Event::PairFailed { id, reason, .. }) => {
                self.pairing.push(pair::Event::Failed { id, reason: reason.to_owned() });
                false
            }
            Message::Core(event) => self.directory.handle(&event, &mut self.engine),
        }
    }

    /// The paired list changed for `device_id`: read it again, prefer the paired devices in a
    /// full browse, and look the device up again so its row says what this device now holds.
    /// True when the rows may have changed.
    fn paired_changed(&mut self, device_id: &str) -> bool {
        let Ok(peers) = self.engine.peers() else {
            return false;
        };
        let rows = self.directory.set_paired(&peers);
        self.browse.prefer(self.directory.paired_ids());
        if let Some(id) = osprey_core::discovery::advertised_id(device_id) {
            self.directory.look_up_again(id, &mut self.engine);
        }
        rows
    }

    fn services_changed(&mut self) -> bool {
        let services = self.browse.services();
        self.directory.services(&services, &mut self.engine)
    }

    fn rows(&self) -> Vec<Device> {
        peer::rows(self.directory.devices().into_iter().map(|seen| Found {
            id: &seen.id,
            device_id: &seen.device_id,
            name: &seen.name,
            model: &seen.model,
            windows: seen.os == osprey_core::wire::Os::Windows,
            paired: seen.paired,
        }))
    }

    /// Carries out what the advertiser asks, and whatever a refusal leads to: registers
    /// `<id>._osprey._tcp.local` on the engine's port with `v`, `id` and `vis`, or takes a
    /// request off the network. A request stays among `registrations` until the process ends.
    fn advertise(&mut self, mut action: Option<AdvertiseAction>) {
        while let Some(next) = action.take() {
            let now = crate::system::now_ms();
            match next {
                AdvertiseAction::Register { number, visibility } => {
                    let record = ServiceRecord::new(&self.advertised_id, visibility);
                    match Registration::start(&record, self.port, number as usize) {
                        Some(registration) => {
                            self.registrations.insert(number, registration);
                        }
                        None => action = self.advertiser.refused(number, now),
                    }
                }
                AdvertiseAction::Deregister { number } => {
                    let taken = self.registrations.get(&number).is_some_and(|registration| {
                        // SAFETY: the request this registration made, still alive. Its answer
                        // comes through the same completion callback, with the same number.
                        let status = unsafe { DnsServiceDeRegister(&*registration.request, None) };
                        status == DNS_REQUEST_PENDING as u32
                    });
                    if !taken {
                        action = self.advertiser.refused(number, now);
                    }
                }
            }
        }
    }

    fn start_browse(&mut self) {
        self.browses += 1;
        self.browser = Browser::start(self.browses);
    }

    fn resolve(&mut self, instance: &str) {
        // Too many running says nothing about the instance, so it is no failure. An instance
        // the OS will not resolve at all counts as one, or it would hold its place for good.
        if self.resolves.len() >= RESOLVE_LIMIT {
            self.browse.resolve_skipped(instance);
            return;
        }
        self.next_token += 1;
        let token = self.next_token;
        match Resolve::start(instance, token) {
            Some(resolve) => {
                self.resolves.insert(token, resolve);
            }
            None => self.browse.resolve_failed(instance),
        }
    }

    /// Cancels resolves that took longer than `RESOLVE_PATIENCE`. Each stays in the map, with
    /// the buffers the OS may still read, until its callback comes.
    fn give_up_slow_resolves(&mut self) {
        let now = Instant::now();
        for resolve in self.resolves.values_mut() {
            if !resolve.cancelled && now.duration_since(resolve.started) > RESOLVE_PATIENCE {
                // SAFETY: the cancel handle this resolve filled.
                let _ = unsafe { DnsServiceResolveCancel(&*resolve.cancel) };
                resolve.cancelled = true;
                self.browse.resolve_failed(&resolve.instance);
            }
        }
    }
}

/// A registration's request and instance. Both stay alive until `DnsServiceDeRegister`, which
/// takes the same request.
struct Registration {
    request: Box<DNS_SERVICE_REGISTER_REQUEST>,
}

impl Registration {
    fn start(record: &ServiceRecord, port: u16, number: usize) -> Option<Registration> {
        let instance_name = wide(&discovery::instance_name(&record.id));
        // The same host as macOS's default: the computer's own `.local` name, which Windows
        // already answers for. The TXT record and the instance name carry no name (FR-3).
        let host = wide(&format!("{}.local", host_name()?));
        let pairs = record.pairs();
        let keys: Vec<Vec<u16>> = pairs.iter().map(|(key, _)| wide(key)).collect();
        let values: Vec<Vec<u16>> = pairs.iter().map(|(_, value)| wide(value)).collect();
        let key_pointers: Vec<PCWSTR> = keys.iter().map(|key| PCWSTR(key.as_ptr())).collect();
        let value_pointers: Vec<PCWSTR> =
            values.iter().map(|value| PCWSTR(value.as_ptr())).collect();
        // SAFETY: NUL-terminated strings and arrays of `pairs.len()` entries, all alive for the
        // call, which copies them into the instance it returns.
        let instance = unsafe {
            DnsServiceConstructInstance(
                PCWSTR(instance_name.as_ptr()),
                PCWSTR(host.as_ptr()),
                None,
                None,
                port,
                0,
                0,
                pairs.len() as u32,
                key_pointers.as_ptr(),
                value_pointers.as_ptr(),
            )
        };
        if instance.is_null() {
            return None;
        }
        let request = Box::new(DNS_SERVICE_REGISTER_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            pServiceInstance: instance,
            pRegisterCompletionCallback: Some(registered),
            pQueryContext: number as *mut c_void,
            hCredentials: HANDLE::default(),
            unicastEnabled: false.into(),
        });
        // SAFETY: the request and its instance stay alive in the returned value.
        let status = unsafe { DnsServiceRegister(&*request, None) };
        if status != DNS_REQUEST_PENDING as u32 {
            // SAFETY: the instance made above, which the OS did not take.
            unsafe { DnsServiceFreeInstance(instance) };
            return None;
        }
        Some(Registration { request })
    }
}

/// The instance the completion callback gets is not freed here: whether it is the request's own
/// instance is not documented clearly enough, and freeing that one would break the
/// deregistration. It is a few hundred bytes per registration.
unsafe extern "system" fn registered(
    status: u32,
    context: *const c_void,
    _instance: *const DNS_SERVICE_INSTANCE,
) {
    post(Message::Registered { registration: context as usize, ok: status == 0 });
}

struct Browser {
    _name: Vec<u16>,
    _request: Box<DNS_SERVICE_BROWSE_REQUEST>,
    cancel: Box<DNS_SERVICE_CANCEL>,
}

impl Browser {
    fn start(number: usize) -> Option<Browser> {
        let name = wide(&discovery::browse_name());
        let request = Box::new(DNS_SERVICE_BROWSE_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            QueryName: PCWSTR(name.as_ptr()),
            // Version 1 takes the record callback.
            Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 { pBrowseCallback: Some(browsed) },
            pQueryContext: number as *mut c_void,
        });
        let mut cancel = Box::new(DNS_SERVICE_CANCEL::default());
        // SAFETY: the name, request and cancel handle stay alive in the returned value.
        let status = unsafe { DnsServiceBrowse(&*request, &mut *cancel) };
        (status == DNS_REQUEST_PENDING).then_some(Browser { _name: name, _request: request, cancel })
    }
}

/// A browse reports PTR records naming instances. A TTL of 0 is a goodbye: the service left.
/// SRV and TXT records of an instance, as an announcement of a changed record brings, count as
/// a report of it, so it is resolved again.
unsafe extern "system" fn browsed(status: u32, context: *const c_void, records: *const DNS_RECORDW) {
    let browse = context as usize;
    if status == 0 {
        let mut record = records;
        while !record.is_null() {
            // SAFETY: a record of the list the OS handed over, alive until freed below.
            let entry = unsafe { &*record };
            let reported = if entry.wType == DNS_TYPE_PTR.0 {
                // SAFETY: a PTR record's data is the PTR variant.
                text(PCWSTR(unsafe { entry.Data.PTR.pNameHost }.0)).map(|name| (name, entry.dwTtl != 0))
            } else if entry.wType == DNS_TYPE_SRV.0 || entry.wType == DNS_TYPE_TEXT.0 {
                text(PCWSTR(entry.pName.0))
                    .filter(|name| discovery::is_instance_name(name) && entry.dwTtl != 0)
                    .map(|name| (name, true))
            } else {
                None
            };
            if let Some((instance, present)) = reported {
                post(Message::Browsed { browse, instance, present });
            }
            record = entry.pNext;
        }
    } else {
        post(Message::BrowseEnded { browse });
    }
    if !records.is_null() {
        // SAFETY: the list this callback owns, freed once.
        unsafe { DnsFree(Some(records.cast()), DnsFreeRecordList) };
    }
}

struct Resolve {
    instance: String,
    started: Instant,
    cancelled: bool,
    _name: Vec<u16>,
    _request: Box<DNS_SERVICE_RESOLVE_REQUEST>,
    cancel: Box<DNS_SERVICE_CANCEL>,
}

impl Resolve {
    fn start(instance: &str, token: usize) -> Option<Resolve> {
        let mut name = wide(instance);
        let request = Box::new(DNS_SERVICE_RESOLVE_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            QueryName: PWSTR(name.as_mut_ptr()),
            pResolveCompletionCallback: Some(resolved),
            pQueryContext: token as *mut c_void,
        });
        let mut cancel = Box::new(DNS_SERVICE_CANCEL::default());
        // SAFETY: the name, request and cancel handle stay alive in the returned value until
        // the callback comes.
        let status = unsafe { DnsServiceResolve(&*request, &mut *cancel) };
        (status == DNS_REQUEST_PENDING).then(|| Resolve {
            instance: instance.to_owned(),
            started: Instant::now(),
            cancelled: false,
            _name: name,
            _request: request,
            cancel,
        })
    }
}

unsafe extern "system" fn resolved(
    status: u32,
    context: *const c_void,
    instance: *const DNS_SERVICE_INSTANCE,
) {
    let found = if status == 0 && !instance.is_null() {
        // SAFETY: the instance the OS handed over, alive until freed below.
        read_instance(unsafe { &*instance })
    } else {
        None
    };
    if !instance.is_null() {
        // SAFETY: the resolve's own instance, which this callback must free, once.
        unsafe { DnsServiceFreeInstance(instance) };
    }
    post(Message::Resolved { token: context as usize, found });
}

/// The TXT pairs and where to connect. The IPv4 address comes first, because the core listens
/// on IPv4 only; the host name is the fallback.
fn read_instance(instance: &DNS_SERVICE_INSTANCE) -> Option<Resolution> {
    let host = if instance.ip4Address.is_null() {
        let host = text(PCWSTR(instance.pszHostName.0))?;
        host.strip_suffix('.').map(str::to_owned).unwrap_or(host)
    } else {
        // SAFETY: a non-null pointer to the address, in network order.
        discovery::ipv4_text(unsafe { *instance.ip4Address })
    };
    let target = Target::new(&host, instance.wPort)?;
    let mut txt = Vec::new();
    if !instance.keys.is_null() {
        for index in 0..instance.dwPropertyCount.min(PROPERTY_LIMIT) as usize {
            // SAFETY: `keys` and `values` hold `dwPropertyCount` entries each.
            let (key, value) = unsafe {
                let key = *instance.keys.add(index);
                let value = if instance.values.is_null() {
                    PWSTR::null()
                } else {
                    *instance.values.add(index)
                };
                (key, value)
            };
            let Some(key) = text(PCWSTR(key.0)) else {
                continue;
            };
            txt.push((key, text(PCWSTR(value.0))));
        }
    }
    Some((txt, target))
}

/// A NUL-terminated wide string the OS owns, copied. None for null or invalid UTF-16.
fn text(pointer: PCWSTR) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: a NUL-terminated string the caller vouches for.
    unsafe { pointer.to_string() }.ok()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The core takes 1 to 255 bytes for a name or a model.
fn clipped(mut text: String, fallback: &str) -> String {
    while text.len() > 255 {
        text.pop();
    }
    if text.trim().is_empty() { fallback.to_owned() } else { text }
}

/// The computer's DNS host name, which Settings shows as the device name.
fn host_name() -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut size = buffer.len() as u32;
    // SAFETY: the buffer and its length in characters.
    unsafe { GetComputerNameExW(ComputerNameDnsHostname, Some(PWSTR(buffer.as_mut_ptr())), &mut size) }
        .ok()?;
    let name = String::from_utf16(buffer.get(..size as usize)?).ok()?;
    (!name.is_empty()).then_some(name)
}

/// The PC's product name, such as `Surface Laptop 5`, which peers show when the name is blank.
fn model() -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the buffer and its size in bytes. RRF_RT_REG_SZ refuses any other type and
    // terminates the string.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("HARDWARE\\DESCRIPTION\\System\\BIOS"),
            w!("SystemProductName"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    String::from_utf16(&buffer[..length]).ok().map(|name| name.trim().to_owned())
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(DATA_FOLDER)
}

/// The Downloads known folder, wherever the person moved it.
pub fn downloads() -> Option<PathBuf> {
    // SAFETY: a documented folder id, default flags and the current user.
    let path = unsafe { SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) }.ok()?;
    let copied = text(PCWSTR(path.0)).map(PathBuf::from);
    // SAFETY: the string the call allocated, freed once.
    unsafe { CoTaskMemFree(Some(path.0.cast_const().cast())) };
    copied
}
