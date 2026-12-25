//! The C boundary of the core, for the Swift app. `include/osprey.h` documents it, and this file
//! only turns pointers into values and errors into codes. What the calls do is in
//! `osprey_core::engine`.
//!
//! Every export runs inside `guard`, so a panic never unwinds into C. A test proves that for
//! each of them.

use std::ffi::{CStr, CString, c_char, c_void};
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::slice;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use osprey_core::engine::{Config, Engine, EngineError, Event, LookUpRequest, PairRequest, SendRequest};
use osprey_core::identity::ADVERTISED_ID_LEN;
use osprey_core::input::{self, Button, InputEvent};
use osprey_core::pairing::CODE_LEN;
use osprey_core::send::SendError;
use osprey_core::store::{SecretStore, StoreError};

pub const OSPREY_OK: i32 = 0;
pub const OSPREY_ERR_ARGUMENT: i32 = 1;
pub const OSPREY_ERR_UNKNOWN_ID: i32 = 2;
pub const OSPREY_ERR_SECRET: i32 = 3;
pub const OSPREY_ERR_START: i32 = 4;
pub const OSPREY_ERR_STOPPING: i32 = 5;
pub const OSPREY_ERR_IN_CALLBACK: i32 = 6;
pub const OSPREY_ERR_INTERNAL: i32 = 7;
pub const OSPREY_ERR_TEXT_TOO_LARGE: i32 = 8;
pub const OSPREY_ERR_STORE: i32 = 9;
pub const OSPREY_ERR_BUFFER_TOO_SMALL: i32 = 10;

pub const OSPREY_SECRET_FOUND: i32 = 0;
pub const OSPREY_SECRET_MISSING: i32 = 1;
pub const OSPREY_SECRET_MAX: usize = 4096;

pub const OSPREY_CODE_SIZE: usize = CODE_LEN + 1;
pub const OSPREY_DEVICE_ID_SIZE: usize = 65;
pub const OSPREY_ADVERTISED_ID_SIZE: usize = ADVERTISED_ID_LEN + 1;

pub const OSPREY_INPUT_MOVE: u8 = 1;
pub const OSPREY_INPUT_BUTTON: u8 = 2;
pub const OSPREY_INPUT_WHEEL: u8 = 3;
pub const OSPREY_INPUT_KEY: u8 = 4;

pub type EventFn = unsafe extern "C" fn(json: *const c_char, user_data: *mut c_void);
pub type InputFn = unsafe extern "C" fn(id: u64, input: *const OspreyInput, user_data: *mut c_void);

/// One input event of a control session, as `osprey.h` lays it out.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OspreyInput {
    pub kind: u8,
    pub button: u8,
    pub down: bool,
    pub usage: u16,
    pub dx: i32,
    pub dy: i32,
}

impl OspreyInput {
    /// None for a heartbeat, which never reaches the app.
    fn of(event: InputEvent) -> Option<OspreyInput> {
        let button_code = |button| match button {
            Button::Left => 0,
            Button::Right => 1,
            Button::Middle => 2,
            Button::Back => 3,
            Button::Forward => 4,
        };
        let input = match event {
            InputEvent::Move { dx, dy } => OspreyInput { kind: OSPREY_INPUT_MOVE, dx, dy, ..OspreyInput::default() },
            InputEvent::Button { button, down } => {
                OspreyInput { kind: OSPREY_INPUT_BUTTON, button: button_code(button), down, ..OspreyInput::default() }
            }
            InputEvent::Wheel { dx, dy } => OspreyInput { kind: OSPREY_INPUT_WHEEL, dx, dy, ..OspreyInput::default() },
            InputEvent::Key { usage, down } => OspreyInput { kind: OSPREY_INPUT_KEY, usage, down, ..OspreyInput::default() },
            InputEvent::Heartbeat => return None,
        };
        Some(input)
    }
}

/// The app's input function. `osprey.h` makes C promise `user_data` works from any thread.
struct InputTarget {
    call: InputFn,
    user_data: *mut c_void,
}

unsafe impl Send for InputTarget {}
unsafe impl Sync for InputTarget {}

impl InputTarget {
    fn deliver(&self, id: u64, event: InputEvent) {
        if let Some(input) = OspreyInput::of(event) {
            unsafe { (self.call)(id, &input, self.user_data) };
        }
    }
}
pub type SecretGetFn = unsafe extern "C" fn(
    name: *const c_char,
    buffer: *mut u8,
    capacity: usize,
    out_length: *mut usize,
    user_data: *mut c_void,
) -> i32;
pub type SecretSetFn = unsafe extern "C" fn(
    name: *const c_char,
    value: *const u8,
    length: usize,
    user_data: *mut c_void,
) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OspreyCallbacks {
    pub on_event: Option<EventFn>,
    pub secret_get: Option<SecretGetFn>,
    pub secret_set: Option<SecretSetFn>,
    pub user_data: *mut c_void,
}

#[repr(C)]
pub struct OspreyInfo {
    pub port: u16,
    pub device_id: [c_char; OSPREY_DEVICE_ID_SIZE],
    pub advertised_id: [c_char; OSPREY_ADVERTISED_ID_SIZE],
}

/// Opaque to C.
pub struct OspreyContext {
    engine: Engine,
    /// The image of the `ended` event the callback is handling now, for `osprey_take_image`.
    image: Arc<PendingImage>,
}

/// The bytes of a received image, held while the callback handles its `ended` event, and
/// dropped when it returns, taken or not.
#[derive(Default)]
struct PendingImage(Mutex<Option<(u64, Vec<u8>)>>);

impl PendingImage {
    fn slot(&self) -> MutexGuard<'_, Option<(u64, Vec<u8>)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `osprey.h` lets C use one context from any thread.
const _: fn() = || {
    fn usable_from_any_thread<T: Send + Sync>() {}
    usable_from_any_thread::<OspreyContext>();
};

#[cfg(test)]
thread_local! {
    /// Makes `guard` panic inside its closure, so a test can reach each export's catch.
    static PANIC_IN_GUARD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs one export. The payload is forgotten, not dropped, because its destructor can panic
/// too, and nothing here would catch that.
fn guard(call: impl FnOnce() -> Result<(), i32>) -> i32 {
    let caught = panic::catch_unwind(AssertUnwindSafe(|| {
        #[cfg(test)]
        assert!(!PANIC_IN_GUARD.get(), "a panic for the guard test");
        call()
    }));
    match caught {
        Ok(Ok(())) => OSPREY_OK,
        Ok(Err(code)) => code,
        Err(payload) => {
            mem::forget(payload);
            OSPREY_ERR_INTERNAL
        }
    }
}

fn code_of(err: EngineError) -> i32 {
    match err {
        EngineError::Send(SendError::TextTooLarge(_) | SendError::AskTextTooLarge(_)) => {
            OSPREY_ERR_TEXT_TOO_LARGE
        }
        EngineError::Invalid(_) | EngineError::Send(_) => OSPREY_ERR_ARGUMENT,
        EngineError::UnknownId => OSPREY_ERR_UNKNOWN_ID,
        EngineError::Stopping => OSPREY_ERR_STOPPING,
        EngineError::Identity(_) => OSPREY_ERR_SECRET,
        EngineError::Store(_) => OSPREY_ERR_STORE,
        EngineError::Transport(_) | EngineError::Io(_) => OSPREY_ERR_START,
        EngineError::Pairing(_) => OSPREY_ERR_INTERNAL,
    }
}

/// # Safety
/// `text` is null or a NUL-terminated string that outlives `'a`.
unsafe fn text_arg<'a>(text: *const c_char) -> Result<&'a str, i32> {
    if text.is_null() {
        return Err(OSPREY_ERR_ARGUMENT);
    }
    unsafe { CStr::from_ptr(text) }.to_str().map_err(|_| OSPREY_ERR_ARGUMENT)
}

/// # Safety
/// `context` is null or came from `osprey_start` and was not stopped.
unsafe fn engine_arg<'a>(context: *const OspreyContext) -> Result<&'a Engine, i32> {
    unsafe { context.as_ref() }.map(|context| &context.engine).ok_or(OSPREY_ERR_ARGUMENT)
}

fn fill(target: &mut [c_char], text: &str) {
    let bytes = text.as_bytes();
    let len = bytes.len().min(target.len() - 1);
    for (slot, byte) in target.iter_mut().zip(&bytes[..len]) {
        *slot = *byte as c_char;
    }
    target[len] = 0;
}

/// A raw pointer is not `Send`, and C promised this one can be used from the event thread.
struct UserData(*mut c_void);

unsafe impl Send for UserData {}

impl UserData {
    fn get(&self) -> *mut c_void {
        self.0
    }
}

struct CallbackSecrets {
    get: SecretGetFn,
    set: SecretSetFn,
    user_data: *mut c_void,
}

fn secret_name(name: &str) -> Result<CString, StoreError> {
    CString::new(name).map_err(|_| StoreError::Platform("a secret name holds a NUL".to_owned()))
}

impl SecretStore for CallbackSecrets {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let name = secret_name(name)?;
        let mut value = vec![0; OSPREY_SECRET_MAX];
        let mut length = 0;
        let code = unsafe {
            (self.get)(name.as_ptr(), value.as_mut_ptr(), value.len(), &mut length, self.user_data)
        };
        match code {
            OSPREY_SECRET_MISSING => Ok(None),
            OSPREY_SECRET_FOUND if length <= OSPREY_SECRET_MAX => {
                value.truncate(length);
                Ok(Some(value))
            }
            OSPREY_SECRET_FOUND => Err(StoreError::Platform("a secret is over the limit".to_owned())),
            _ => Err(StoreError::Platform("reading a secret failed".to_owned())),
        }
    }

    fn set(&mut self, name: &str, value: &[u8]) -> Result<(), StoreError> {
        if value.len() > OSPREY_SECRET_MAX {
            return Err(StoreError::Platform("a secret is over the limit".to_owned()));
        }
        let name = secret_name(name)?;
        match unsafe { (self.set)(name.as_ptr(), value.as_ptr(), value.len(), self.user_data) } {
            0 => Ok(()),
            _ => Err(StoreError::Platform("saving a secret failed".to_owned())),
        }
    }
}

/// # Safety
/// See `osprey.h`. Pointers are null or valid, and `callbacks` meets what its fields document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_start(
    config_json: *const c_char,
    callbacks: *const OspreyCallbacks,
    out_info: *mut OspreyInfo,
    out_context: *mut *mut OspreyContext,
) -> i32 {
    guard(|| {
        let config = Config::from_json(unsafe { text_arg(config_json) }?).map_err(code_of)?;
        let callbacks = unsafe { callbacks.as_ref() }.ok_or(OSPREY_ERR_ARGUMENT)?;
        let on_event = callbacks.on_event.ok_or(OSPREY_ERR_ARGUMENT)?;
        let get = callbacks.secret_get.ok_or(OSPREY_ERR_ARGUMENT)?;
        let set = callbacks.secret_set.ok_or(OSPREY_ERR_ARGUMENT)?;
        if out_context.is_null() {
            return Err(OSPREY_ERR_ARGUMENT);
        }

        let mut secrets = CallbackSecrets { get, set, user_data: callbacks.user_data };
        let user_data = UserData(callbacks.user_data);
        let image = Arc::new(PendingImage::default());
        let pending = Arc::clone(&image);
        let sink = move |mut event: Event| {
            // `to_json` escapes control characters, so a NUL cannot be in it. It holds an
            // image's size only, so the bytes wait beside it, never locked during the call.
            let json = CString::new(event.to_json());
            if let Event::Ended(ended) = &mut event
                && let Some(bytes) = ended.image.take()
            {
                *pending.slot() = Some((ended.id, bytes));
            }
            if let Ok(json) = json {
                unsafe { on_event(json.as_ptr(), user_data.get()) };
            }
            pending.slot().take();
        };
        let engine = Engine::start(config, &mut secrets, sink).map_err(code_of)?;

        if let Some(info) = unsafe { out_info.as_mut() } {
            info.port = engine.port();
            fill(&mut info.device_id, engine.device_id());
            fill(&mut info.advertised_id, engine.advertised_id());
        }
        unsafe { out_context.write(Box::into_raw(Box::new(OspreyContext { engine, image }))) };
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `context` is null or live, and nothing else is using it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_stop(context: *mut OspreyContext) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        if engine.on_event_thread() {
            return Err(OSPREY_ERR_IN_CALLBACK);
        }
        // The event callback may still make calls on this context until `stop` joins its
        // thread, and only then is the `Box` the one reference left.
        engine.stop();
        drop(unsafe { Box::from_raw(context) });
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_set_visible(context: *mut OspreyContext, visible: bool) -> i32 {
    guard(|| {
        unsafe { engine_arg(context) }?.set_visible(visible);
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. Pointers are null or valid, and `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_send(
    context: *mut OspreyContext,
    request_json: *const c_char,
    out_id: *mut u64,
) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        let request = SendRequest::from_json(unsafe { text_arg(request_json) }?).map_err(code_of)?;
        if out_id.is_null() {
            return Err(OSPREY_ERR_ARGUMENT);
        }
        let id = engine.send(request).map_err(code_of)?;
        unsafe { out_id.write(id) };
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_respond_to_ask(context: *mut OspreyContext, id: u64, accept: bool) -> i32 {
    guard(|| unsafe { engine_arg(context) }?.respond(id, accept).map_err(code_of))
}

/// # Safety
/// See `osprey.h`. `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_cancel(context: *mut OspreyContext, id: u64) -> i32 {
    guard(|| unsafe { engine_arg(context) }?.cancel(id).map_err(code_of))
}

/// # Safety
/// See `osprey.h`. Pointers are null or valid, and `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_look_up(
    context: *mut OspreyContext,
    request_json: *const c_char,
    out_id: *mut u64,
) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        let request = LookUpRequest::from_json(unsafe { text_arg(request_json) }?).map_err(code_of)?;
        if out_id.is_null() {
            return Err(OSPREY_ERR_ARGUMENT);
        }
        let id = engine.look_up(request).map_err(code_of)?;
        unsafe { out_id.write(id) };
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. Pointers are null or valid, and `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_pair(
    context: *mut OspreyContext,
    request_json: *const c_char,
    out_id: *mut u64,
) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        let request = PairRequest::from_json(unsafe { text_arg(request_json) }?).map_err(code_of)?;
        if out_id.is_null() {
            return Err(OSPREY_ERR_ARGUMENT);
        }
        let id = engine.pair(request).map_err(code_of)?;
        unsafe { out_id.write(id) };
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `out_code` is null or holds `OSPREY_CODE_SIZE` bytes, and `context` is null or
/// live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_pair_show_code(context: *mut OspreyContext, out_code: *mut c_char) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        if out_code.is_null() {
            return Err(OSPREY_ERR_ARGUMENT);
        }
        let code = engine.show_code().map_err(code_of)?;
        let target = unsafe { slice::from_raw_parts_mut(out_code, OSPREY_CODE_SIZE) };
        fill(target, &code);
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_pair_hide_code(context: *mut OspreyContext) -> i32 {
    guard(|| {
        unsafe { engine_arg(context) }?.hide_code();
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `buffer` is null or holds `capacity` bytes, `out_length` is null or valid, and
/// `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_list_peers(
    context: *mut OspreyContext,
    buffer: *mut c_char,
    capacity: usize,
    out_length: *mut usize,
) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        if out_length.is_null() || (buffer.is_null() && capacity != 0) {
            return Err(OSPREY_ERR_ARGUMENT);
        }
        let json = engine.peers_json().map_err(code_of)?;
        unsafe { out_length.write(json.len()) };
        if json.len() >= capacity {
            return Err(OSPREY_ERR_BUFFER_TOO_SMALL);
        }
        fill(unsafe { slice::from_raw_parts_mut(buffer, capacity) }, &json);
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `buffer` is null or holds `capacity` bytes, `out_length` is null or valid, and
/// `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_take_image(
    context: *mut OspreyContext,
    id: u64,
    buffer: *mut u8,
    capacity: usize,
    out_length: *mut usize,
) -> i32 {
    guard(|| {
        let context = unsafe { context.as_ref() }.ok_or(OSPREY_ERR_ARGUMENT)?;
        if out_length.is_null() || (buffer.is_null() && capacity != 0) {
            return Err(OSPREY_ERR_ARGUMENT);
        }
        let mut slot = context.image.slot();
        let bytes = match slot.as_ref() {
            Some((held, bytes)) if *held == id => bytes,
            _ => return Err(OSPREY_ERR_UNKNOWN_ID),
        };
        unsafe { out_length.write(bytes.len()) };
        if bytes.len() > capacity {
            return Err(OSPREY_ERR_BUFFER_TOO_SMALL);
        }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len()) };
        slot.take();
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `device_id` is null or NUL-terminated, and `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_forget_peer(context: *mut OspreyContext, device_id: *const c_char) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        engine.forget_peer(unsafe { text_arg(device_id) }?).map_err(code_of)
    })
}

/// # Safety
/// See `osprey.h`. `device_id` is null or NUL-terminated, and `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_set_auto_accept(
    context: *mut OspreyContext,
    device_id: *const c_char,
    on: bool,
) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        engine.set_auto_accept(unsafe { text_arg(device_id) }?, on).map_err(code_of)
    })
}

/// # Safety
/// See `osprey.h`. `device_id` and `name` are null or NUL-terminated, and `context` is null or
/// live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_set_peer_name(
    context: *mut OspreyContext,
    device_id: *const c_char,
    name: *const c_char,
) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        let device_id = unsafe { text_arg(device_id) }?;
        let name = if name.is_null() { None } else { Some(unsafe { text_arg(name) }?) };
        engine.set_peer_name(device_id, name).map_err(code_of)
    })
}

/// # Safety
/// See `osprey.h`. `path` is null or NUL-terminated, and `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_set_destination(context: *mut OspreyContext, path: *const c_char) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        engine.set_destination(PathBuf::from(unsafe { text_arg(path) }?)).map_err(code_of)
    })
}

/// # Safety
/// See `osprey.h`. `context` is null or live, and `on_input` with `user_data` meets what it says.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_set_input(
    context: *mut OspreyContext,
    on_input: Option<InputFn>,
    user_data: *mut c_void,
) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        let sink = on_input.map(|call| {
            let target = InputTarget { call, user_data };
            Arc::new(move |id, event| target.deliver(id, event)) as osprey_core::engine::InputSink
        });
        engine.set_input_sink(sink);
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_set_controllable(context: *mut OspreyContext, on: bool) -> i32 {
    guard(|| {
        unsafe { engine_arg(context) }?.set_controllable(on);
        Ok(())
    })
}

/// # Safety
/// See `osprey.h`. `device_id` is null or NUL-terminated, and `context` is null or live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_set_allow_control(
    context: *mut OspreyContext,
    device_id: *const c_char,
    on: bool,
) -> i32 {
    guard(|| {
        let engine = unsafe { engine_arg(context) }?;
        engine.set_allow_control(unsafe { text_arg(device_id) }?, on).map_err(code_of)
    })
}

/// # Safety
/// See `osprey.h`. `out_code` is null or valid for a write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn osprey_mac_key_code(usage: u16, iso: bool, out_code: *mut u16) -> i32 {
    guard(|| {
        let out = unsafe { out_code.as_mut() }.ok_or(OSPREY_ERR_ARGUMENT)?;
        *out = input::mac_key_code(usage, iso).ok_or(OSPREY_ERR_UNKNOWN_ID)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI32, AtomicPtr, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    fn null_context() -> *mut OspreyContext {
        ptr::null_mut()
    }

    const HEADER: &str = include_str!("../include/osprey.h");
    const SOURCE: &str = include_str!("lib.rs");

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let path = env::temp_dir().join(format!("osprey-ffi-{}-{test}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.join("destination")).expect("scratch");
            Scratch(path)
        }

        fn config(&self) -> CString {
            // Forward slashes: a Windows temp path's backslashes would be JSON escapes.
            let path = self.0.to_str().expect("utf-8").replace('\\', "/");
            CString::new(format!(
                r#"{{"name":"device","model":"Test","data_dir":"{path}/data",
                    "destination":"{path}/destination","listen":"127.0.0.1:0"}}"#
            ))
            .expect("no NUL")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// What `user_data` points at in these tests.
    struct Harness {
        secrets: Mutex<BTreeMap<String, Vec<u8>>>,
        fail_get: bool,
        fail_set: bool,
        oversize_get: bool,
        events: Mutex<mpsc::Sender<String>>,
        /// Set for the test that stops from inside the callback.
        stop_target: AtomicPtr<OspreyContext>,
        stop_code: AtomicI32,
        /// Set for the test that takes an image from inside the callback: what it got, and
        /// what a second take said.
        take_target: AtomicPtr<OspreyContext>,
        taken: Mutex<Option<(Vec<u8>, i32)>>,
    }

    fn harness() -> (Box<Harness>, mpsc::Receiver<String>) {
        let (tx, rx) = mpsc::channel();
        let harness = Harness {
            secrets: Mutex::default(),
            fail_get: false,
            fail_set: false,
            oversize_get: false,
            events: Mutex::new(tx),
            stop_target: AtomicPtr::new(ptr::null_mut()),
            stop_code: AtomicI32::new(-1),
            take_target: AtomicPtr::new(ptr::null_mut()),
            taken: Mutex::default(),
        };
        (Box::new(harness), rx)
    }

    unsafe extern "C" fn on_event(json: *const c_char, user_data: *mut c_void) {
        let harness = unsafe { &*(user_data as *const Harness) };
        let target = harness.stop_target.load(Ordering::SeqCst);
        if !target.is_null() {
            harness.stop_code.store(unsafe { osprey_stop(target) }, Ordering::SeqCst);
        }
        let json = unsafe { CStr::from_ptr(json) }.to_str().expect("utf-8").to_owned();
        let taker = harness.take_target.load(Ordering::SeqCst);
        let event: serde_json::Value = serde_json::from_str(&json).expect("JSON");
        if !taker.is_null() && event["event"] == "ended" && event["image"].is_u64() {
            let id = event["id"].as_u64().expect("id");
            let mut length = 0;
            let short = unsafe { osprey_take_image(taker, id, ptr::null_mut(), 0, &mut length) };
            assert_eq!(short, OSPREY_ERR_BUFFER_TOO_SMALL);
            assert_eq!(Some(length as u64), event["image"].as_u64());
            let mut bytes = vec![0; length];
            let wrong = unsafe { osprey_take_image(taker, id + 1, bytes.as_mut_ptr(), length, &mut length) };
            assert_eq!(wrong, OSPREY_ERR_UNKNOWN_ID);
            let code = unsafe { osprey_take_image(taker, id, bytes.as_mut_ptr(), length, &mut length) };
            assert_eq!(code, OSPREY_OK);
            let again = unsafe { osprey_take_image(taker, id, bytes.as_mut_ptr(), length, &mut length) };
            *harness.taken.lock().expect("taken") = Some((bytes, again));
        }
        let _ = harness.events.lock().expect("events").send(json);
    }

    unsafe extern "C" fn secret_get(
        name: *const c_char,
        buffer: *mut u8,
        capacity: usize,
        out_length: *mut usize,
        user_data: *mut c_void,
    ) -> i32 {
        let harness = unsafe { &*(user_data as *const Harness) };
        if harness.fail_get {
            return 9;
        }
        if harness.oversize_get {
            unsafe { out_length.write(capacity + 1) };
            return OSPREY_SECRET_FOUND;
        }
        let name = unsafe { CStr::from_ptr(name) }.to_str().expect("utf-8");
        match harness.secrets.lock().expect("secrets").get(name) {
            Some(value) => {
                assert!(value.len() <= capacity);
                unsafe {
                    ptr::copy_nonoverlapping(value.as_ptr(), buffer, value.len());
                    out_length.write(value.len());
                }
                OSPREY_SECRET_FOUND
            }
            None => OSPREY_SECRET_MISSING,
        }
    }

    unsafe extern "C" fn secret_set(
        name: *const c_char,
        value: *const u8,
        length: usize,
        user_data: *mut c_void,
    ) -> i32 {
        let harness = unsafe { &*(user_data as *const Harness) };
        if harness.fail_set {
            return 9;
        }
        let name = unsafe { CStr::from_ptr(name) }.to_str().expect("utf-8").to_owned();
        let value = unsafe { slice::from_raw_parts(value, length) }.to_vec();
        harness.secrets.lock().expect("secrets").insert(name, value);
        0
    }

    fn callbacks(harness: &Harness) -> OspreyCallbacks {
        OspreyCallbacks {
            on_event: Some(on_event),
            secret_get: Some(secret_get),
            secret_set: Some(secret_set),
            user_data: harness as *const Harness as *mut c_void,
        }
    }

    fn start(config: &CStr, harness: &Harness) -> Result<(*mut OspreyContext, OspreyInfo), i32> {
        let callbacks = callbacks(harness);
        let mut info = OspreyInfo { port: 0, device_id: [1; 65], advertised_id: [1; 17] };
        let mut context = null_context();
        let code = unsafe { osprey_start(config.as_ptr(), &callbacks, &mut info, &mut context) };
        if code == OSPREY_OK { Ok((context, info)) } else { Err(code) }
    }

    fn text_of(field: &[c_char]) -> String {
        unsafe { CStr::from_ptr(field.as_ptr()) }.to_str().expect("utf-8").to_owned()
    }

    #[test]
    fn start_reports_who_this_is_and_stop_frees_it() {
        let scratch = Scratch::new("start");
        let (harness, events) = harness();
        let (context, info) = start(&scratch.config(), &harness).expect("start");
        assert_ne!(info.port, 0);
        assert_eq!(text_of(&info.device_id).len(), 64);
        assert!(text_of(&info.device_id).starts_with(&text_of(&info.advertised_id)));
        assert_eq!(text_of(&info.advertised_id).len(), 16);
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
        assert!(events.try_recv().is_err());

        // The same secrets give the same device.
        let (context, again) = start(&scratch.config(), &harness).expect("start");
        assert_eq!(text_of(&again.device_id), text_of(&info.device_id));
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
    }

    #[test]
    fn info_is_optional() {
        let scratch = Scratch::new("info");
        let (harness, _events) = harness();
        let callbacks = callbacks(&harness);
        let mut context = null_context();
        let config = scratch.config();
        let code = unsafe { osprey_start(config.as_ptr(), &callbacks, ptr::null_mut(), &mut context) };
        assert_eq!(code, OSPREY_OK);
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
    }

    #[test]
    fn a_secret_failure_stops_the_start() {
        let scratch = Scratch::new("secrets");
        for (fail_get, fail_set, oversize_get) in
            [(true, false, false), (false, true, false), (false, false, true)]
        {
            let (mut harness, _events) = harness();
            harness.fail_get = fail_get;
            harness.fail_set = fail_set;
            harness.oversize_get = oversize_get;
            assert_eq!(start(&scratch.config(), &harness).err(), Some(OSPREY_ERR_SECRET));
        }
    }

    #[test]
    fn a_length_past_the_buffer_is_not_believed() {
        let (mut harness, _events) = harness();
        harness.oversize_get = true;
        let user_data = &*harness as *const Harness as *mut c_void;
        let secrets = CallbackSecrets { get: secret_get, set: secret_set, user_data };
        assert!(matches!(secrets.get("name"), Err(StoreError::Platform(_))));
    }

    #[test]
    fn a_start_that_cannot_run_says_so_and_leaves_the_context_alone() {
        let scratch = Scratch::new("start-failure");
        let (harness, _events) = harness();
        let callbacks = callbacks(&harness);
        let mut info = OspreyInfo { port: 0, device_id: [0; 65], advertised_id: [0; 17] };
        let mut context = null_context();
        let config = scratch.config();
        let bad = |json: &str| {
            let json = CString::new(json).expect("no NUL");
            let mut context = null_context();
            let code = unsafe { osprey_start(json.as_ptr(), &callbacks, ptr::null_mut(), &mut context) };
            assert!(context.is_null());
            code
        };
        assert_eq!(bad("{"), OSPREY_ERR_ARGUMENT);
        assert_eq!(bad(r#"{"name":"a"}"#), OSPREY_ERR_ARGUMENT);

        let invalid = [0xff_u8, 0];
        let code = unsafe { osprey_start(invalid.as_ptr().cast(), &callbacks, &mut info, &mut context) };
        assert_eq!(code, OSPREY_ERR_ARGUMENT);
        let code = unsafe { osprey_start(ptr::null(), &callbacks, &mut info, &mut context) };
        assert_eq!(code, OSPREY_ERR_ARGUMENT);
        let code = unsafe { osprey_start(config.as_ptr(), ptr::null(), &mut info, &mut context) };
        assert_eq!(code, OSPREY_ERR_ARGUMENT);
        let code = unsafe { osprey_start(config.as_ptr(), &callbacks, &mut info, ptr::null_mut()) };
        assert_eq!(code, OSPREY_ERR_ARGUMENT);
        for missing in 0..3 {
            let mut partial = callbacks;
            match missing {
                0 => partial.on_event = None,
                1 => partial.secret_get = None,
                _ => partial.secret_set = None,
            }
            let code = unsafe { osprey_start(config.as_ptr(), &partial, &mut info, &mut context) };
            assert_eq!(code, OSPREY_ERR_ARGUMENT);
        }
        assert!(context.is_null());

        // A file where the data folder should go.
        fs::write(scratch.0.join("data"), b"").expect("file");
        let code = unsafe { osprey_start(config.as_ptr(), &callbacks, &mut info, &mut context) };
        assert_eq!(code, OSPREY_ERR_START);
        assert!(context.is_null());
    }

    #[test]
    fn every_call_refuses_a_null_context_and_null_pointers() {
        let scratch = Scratch::new("nulls");
        let (harness, _events) = harness();
        let (context, _) = start(&scratch.config(), &harness).expect("start");
        let request = CString::new(r#"{"host":"h","port":1,"paths":["a"]}"#).expect("no NUL");
        let pair = CString::new(r#"{"host":"h","port":1,"code":"123456"}"#).expect("no NUL");
        let look_up =
            CString::new(format!(r#"{{"host":"h","port":1,"advertised_id":"{}"}}"#, "0".repeat(16)))
                .expect("no NUL");
        let none = null_context();
        let mut id = 0;
        let mut code = [0; OSPREY_CODE_SIZE];
        unsafe {
            assert_eq!(osprey_stop(none), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_set_visible(none, true), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_send(none, request.as_ptr(), &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_send(context, ptr::null(), &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_send(context, request.as_ptr(), ptr::null_mut()), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_respond_to_ask(none, 1, true), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_cancel(none, 1), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_look_up(none, look_up.as_ptr(), &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_look_up(context, ptr::null(), &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_look_up(context, look_up.as_ptr(), ptr::null_mut()), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_pair(none, pair.as_ptr(), &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_pair(context, ptr::null(), &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_pair(context, pair.as_ptr(), ptr::null_mut()), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_pair_show_code(none, code.as_mut_ptr()), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_pair_show_code(context, ptr::null_mut()), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_pair_hide_code(none), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_stop(context), OSPREY_OK);
        }
    }

    #[test]
    fn bad_requests_and_ids_get_their_codes() {
        let scratch = Scratch::new("codes");
        let (harness, _events) = harness();
        let (context, _) = start(&scratch.config(), &harness).expect("start");
        let mut id = 0;
        let invalid = [b'{', 0xff, 0];
        let code = |json: &str, id: &mut u64| {
            let json = CString::new(json).expect("no NUL");
            unsafe { osprey_send(context, json.as_ptr(), id) }
        };
        unsafe {
            assert_eq!(osprey_send(context, invalid.as_ptr().cast(), &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(code("[]", &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(code(r#"{"host":"h","port":1}"#, &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(code(r#"{"host":"h","port":1,"paths":[],"extra":1}"#, &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(code(r#"{"host":"h","port":1,"urls":["ftp://a.b"]}"#, &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(code(r#"{"host":"h","port":1,"texts":[""]}"#, &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_respond_to_ask(context, 5, true), OSPREY_ERR_UNKNOWN_ID);
            assert_eq!(osprey_cancel(context, 5), OSPREY_ERR_UNKNOWN_ID);
            assert_eq!(osprey_stop(context), OSPREY_OK);
        }
    }

    #[test]
    fn a_code_is_six_digits_and_a_nul() {
        let scratch = Scratch::new("code");
        let (harness, _events) = harness();
        let (context, _) = start(&scratch.config(), &harness).expect("start");
        let mut code = [1; OSPREY_CODE_SIZE];
        unsafe {
            assert_eq!(osprey_pair_show_code(context, code.as_mut_ptr()), OSPREY_OK);
            assert_eq!(code[6], 0);
            assert!(text_of(&code).bytes().all(|byte| byte.is_ascii_digit()));
            assert_eq!(text_of(&code).len(), 6);
            assert_eq!(osprey_pair_hide_code(context), OSPREY_OK);
            assert_eq!(osprey_stop(context), OSPREY_OK);
        }
    }

    #[test]
    fn a_look_up_reports_the_device_it_found() {
        let scratch = Scratch::new("look-up");
        let (harness, events) = harness();
        let (context, info) = start(&scratch.config(), &harness).expect("start");
        let request = format!(
            r#"{{"host":"127.0.0.1","port":{},"advertised_id":"{}"}}"#,
            info.port,
            text_of(&info.advertised_id),
        );
        let request = CString::new(request).expect("no NUL");
        let bad = CString::new(r#"{"host":"h","port":1,"advertised_id":"x"}"#).expect("no NUL");
        let mut id = 0;
        unsafe {
            assert_eq!(osprey_look_up(context, bad.as_ptr(), &mut id), OSPREY_ERR_ARGUMENT);
            assert_eq!(osprey_look_up(context, request.as_ptr(), &mut id), OSPREY_OK);
        }
        let json = events.recv_timeout(Duration::from_secs(20)).expect("event");
        assert!(json.contains(r#""event":"looked_up""#), "{json}");
        assert!(json.contains(&text_of(&info.device_id)), "{json}");
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
    }

    #[test]
    fn a_stop_from_inside_the_callback_is_refused() {
        let scratch = Scratch::new("stop-in-callback");
        let (harness, events) = harness();
        let (context, _) = start(&scratch.config(), &harness).expect("start");
        harness.stop_target.store(context, Ordering::SeqCst);
        let request = CString::new(r#"{"host":"127.0.0.1","port":1,"code":"123456"}"#).expect("no NUL");
        let mut id = 0;
        assert_eq!(unsafe { osprey_pair(context, request.as_ptr(), &mut id) }, OSPREY_OK);

        let json = events.recv_timeout(Duration::from_secs(20)).expect("event");
        assert!(json.contains(r#""event":"pair_failed""#), "{json}");
        assert_eq!(harness.stop_code.load(Ordering::SeqCst), OSPREY_ERR_IN_CALLBACK);
        harness.stop_target.store(ptr::null_mut(), Ordering::SeqCst);
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
    }

    fn panicking<T>(call: impl FnOnce() -> T) -> T {
        PANIC_IN_GUARD.set(true);
        let result = call();
        PANIC_IN_GUARD.set(false);
        result
    }

    /// The header and this list are compared in `the_header_matches_the_exports`, so a new
    /// export cannot miss this test.
    #[test]
    fn no_export_lets_a_panic_through() {
        let scratch = Scratch::new("panic");
        let (harness, _events) = harness();
        let (context, _) = start(&scratch.config(), &harness).expect("start");
        let request = CString::new(r#"{"host":"h","port":1,"paths":["a"]}"#).expect("no NUL");
        let config = scratch.config();
        let table = callbacks(&harness);
        let mut id = 0;
        let mut info = OspreyInfo { port: 0, device_id: [0; 65], advertised_id: [0; 17] };
        let mut out = null_context();
        let mut code = [0; OSPREY_CODE_SIZE];
        let mut list = [0; 16];
        let mut length = 0;
        let device = CString::new("a").expect("no NUL");
        let mut key = 0;

        let results = panicking(|| unsafe {
            [
                ("osprey_start", osprey_start(config.as_ptr(), &table, &mut info, &mut out)),
                ("osprey_stop", osprey_stop(context)),
                ("osprey_set_visible", osprey_set_visible(context, true)),
                ("osprey_send", osprey_send(context, request.as_ptr(), &mut id)),
                ("osprey_respond_to_ask", osprey_respond_to_ask(context, 1, true)),
                ("osprey_cancel", osprey_cancel(context, 1)),
                ("osprey_look_up", osprey_look_up(context, request.as_ptr(), &mut id)),
                ("osprey_pair", osprey_pair(context, request.as_ptr(), &mut id)),
                ("osprey_pair_show_code", osprey_pair_show_code(context, code.as_mut_ptr())),
                ("osprey_pair_hide_code", osprey_pair_hide_code(context)),
                ("osprey_list_peers", osprey_list_peers(context, list.as_mut_ptr(), list.len(), &mut length)),
                ("osprey_take_image", osprey_take_image(context, 1, ptr::null_mut(), 0, &mut length)),
                ("osprey_forget_peer", osprey_forget_peer(context, device.as_ptr())),
                ("osprey_set_auto_accept", osprey_set_auto_accept(context, device.as_ptr(), true)),
                ("osprey_set_peer_name", osprey_set_peer_name(context, device.as_ptr(), ptr::null())),
                ("osprey_set_destination", osprey_set_destination(context, device.as_ptr())),
                ("osprey_set_input", osprey_set_input(context, None, ptr::null_mut())),
                ("osprey_set_controllable", osprey_set_controllable(context, true)),
                ("osprey_set_allow_control", osprey_set_allow_control(context, device.as_ptr(), true)),
                ("osprey_mac_key_code", osprey_mac_key_code(4, false, &mut key)),
            ]
        });
        for (name, result) in results {
            assert_eq!(result, OSPREY_ERR_INTERNAL, "{name}");
        }
        let tested: BTreeSet<_> = results.iter().map(|(name, _)| name.to_string()).collect();
        assert_eq!(tested, declared_functions());
        assert!(out.is_null());
        // The panic came before any work, so the context is untouched and still stops.
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
    }

    fn peer_list(context: *mut OspreyContext) -> String {
        let mut needed = 0;
        let code = unsafe { osprey_list_peers(context, ptr::null_mut(), 0, &mut needed) };
        assert_eq!(code, OSPREY_ERR_BUFFER_TOO_SMALL);
        // The length leaves out the NUL, so this much is one short.
        let mut short = vec![0; needed];
        let code = unsafe { osprey_list_peers(context, short.as_mut_ptr(), short.len(), &mut needed) };
        assert_eq!(code, OSPREY_ERR_BUFFER_TOO_SMALL);
        let mut buffer = vec![0; needed + 1];
        let mut length = 0;
        let code = unsafe { osprey_list_peers(context, buffer.as_mut_ptr(), buffer.len(), &mut length) };
        assert_eq!(code, OSPREY_OK);
        assert_eq!(length, needed);
        text_of(&buffer)
    }

    /// The peer list is a file of the same shape as the engine writes, so no pairing runs here.
    #[test]
    fn peers_can_be_listed_changed_and_forgotten() {
        let scratch = Scratch::new("peers");
        let id = "a".repeat(64);
        fs::create_dir_all(scratch.0.join("data")).expect("scratch");
        fs::write(
            scratch.0.join("data/peers.json"),
            format!(r#"{{"version":1,"peers":[{{"device_id":"{id}","name":"PC","os":"windows"}}]}}"#),
        )
        .expect("peer file");
        let (harness, _events) = harness();
        let (context, _) = start(&scratch.config(), &harness).expect("start");
        let device = CString::new(id.as_str()).expect("no NUL");

        let entry = |auto_accept: bool, allow_control: bool| {
            format!(
                r#"[{{"device_id":"{id}","name":"PC","os":"windows","auto_accept":{auto_accept},"allow_control":{allow_control}}}]"#
            )
        };
        assert_eq!(peer_list(context), entry(false, false));

        assert_eq!(unsafe { osprey_set_auto_accept(context, device.as_ptr(), true) }, OSPREY_OK);
        assert_eq!(peer_list(context), entry(true, false));
        assert_eq!(unsafe { osprey_set_allow_control(context, device.as_ptr(), true) }, OSPREY_OK);
        assert_eq!(peer_list(context), entry(true, true));

        let office = CString::new("Office").expect("no NUL");
        assert_eq!(unsafe { osprey_set_peer_name(context, device.as_ptr(), office.as_ptr()) }, OSPREY_OK);
        assert!(peer_list(context).ends_with(r#""allow_control":true,"custom_name":"Office"}]"#));
        let bell = CString::new("a\x07").expect("no NUL");
        assert_eq!(unsafe { osprey_set_peer_name(context, device.as_ptr(), bell.as_ptr()) },
            OSPREY_ERR_ARGUMENT);
        assert_eq!(unsafe { osprey_set_peer_name(context, device.as_ptr(), ptr::null()) }, OSPREY_OK);
        assert_eq!(peer_list(context), entry(true, true));
        assert_eq!(unsafe { osprey_set_peer_name(context, ptr::null(), office.as_ptr()) },
            OSPREY_ERR_ARGUMENT);

        let unknown = CString::new("b".repeat(64)).expect("no NUL");
        assert_eq!(unsafe { osprey_set_auto_accept(context, unknown.as_ptr(), true) }, OSPREY_ERR_UNKNOWN_ID);
        assert_eq!(unsafe { osprey_set_allow_control(context, unknown.as_ptr(), true) }, OSPREY_ERR_UNKNOWN_ID);
        assert_eq!(unsafe { osprey_set_peer_name(context, unknown.as_ptr(), office.as_ptr()) },
            OSPREY_ERR_UNKNOWN_ID);
        assert_eq!(unsafe { osprey_set_allow_control(context, ptr::null(), true) }, OSPREY_ERR_ARGUMENT);
        assert_eq!(unsafe { osprey_set_auto_accept(context, ptr::null(), true) }, OSPREY_ERR_ARGUMENT);

        assert_eq!(unsafe { osprey_forget_peer(context, device.as_ptr()) }, OSPREY_OK);
        assert_eq!(peer_list(context), "[]");
        assert_eq!(unsafe { osprey_forget_peer(context, ptr::null()) }, OSPREY_ERR_ARGUMENT);

        let mut length = 0;
        let code = unsafe { osprey_list_peers(context, ptr::null_mut(), 8, &mut length) };
        assert_eq!(code, OSPREY_ERR_ARGUMENT);
        let mut buffer = [0; 8];
        let code = unsafe {
            osprey_list_peers(context, buffer.as_mut_ptr(), buffer.len(), ptr::null_mut())
        };
        assert_eq!(code, OSPREY_ERR_ARGUMENT);
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
    }

    #[test]
    fn input_reaches_c_in_the_header_layout_and_heartbeats_stay_out() {
        assert_eq!(mem::size_of::<OspreyInput>(), 16);
        assert_eq!(OspreyInput::of(InputEvent::Heartbeat), None);
        let key = OspreyInput::of(InputEvent::Key { usage: 0x04, down: true }).expect("key");
        assert_eq!((key.kind, key.usage, key.down), (OSPREY_INPUT_KEY, 0x04, true));
        let button = OspreyInput::of(InputEvent::Button { button: Button::Forward, down: false }).expect("button");
        assert_eq!((button.kind, button.button, button.down), (OSPREY_INPUT_BUTTON, 4, false));
        let wheel = OspreyInput::of(InputEvent::Wheel { dx: -1, dy: 120 }).expect("wheel");
        assert_eq!((wheel.kind, wheel.dx, wheel.dy), (OSPREY_INPUT_WHEEL, -1, 120));
        let step = OspreyInput::of(InputEvent::Move { dx: 5, dy: -7 }).expect("move");
        assert_eq!((step.kind, step.dx, step.dy), (OSPREY_INPUT_MOVE, 5, -7));
    }

    #[test]
    fn mac_key_codes_follow_the_keyboard_type() {
        let code = |usage, iso| {
            let mut out = u16::MAX;
            let result = unsafe { osprey_mac_key_code(usage, iso, &mut out) };
            (result, out)
        };
        // A is kVK_ANSI_A on every keyboard.
        assert_eq!(code(0x04, false), (OSPREY_OK, 0x00));
        assert_eq!(code(0x04, true), (OSPREY_OK, 0x00));
        // The key left of 1 swaps with the ISO key on an ISO keyboard.
        assert_ne!(code(0x35, false), code(0x35, true));
        // Print Screen has no Mac key.
        assert_eq!(code(0x46, false).0, OSPREY_ERR_UNKNOWN_ID);
        assert_eq!(unsafe { osprey_mac_key_code(0x04, false, ptr::null_mut()) }, OSPREY_ERR_ARGUMENT);
    }

    #[test]
    fn input_and_controllable_take_a_live_context() {
        let scratch = Scratch::new("input");
        let (harness, _events) = harness();
        let (context, _) = start(&scratch.config(), &harness).expect("start");
        unsafe extern "C" fn ignore(_: u64, _: *const OspreyInput, _: *mut c_void) {}
        assert_eq!(unsafe { osprey_set_input(context, Some(ignore), ptr::null_mut()) }, OSPREY_OK);
        assert_eq!(unsafe { osprey_set_controllable(context, true) }, OSPREY_OK);
        assert_eq!(unsafe { osprey_set_input(context, None, ptr::null_mut()) }, OSPREY_OK);
        assert_eq!(unsafe { osprey_set_input(ptr::null_mut(), None, ptr::null_mut()) }, OSPREY_ERR_ARGUMENT);
        assert_eq!(unsafe { osprey_set_controllable(ptr::null_mut(), true) }, OSPREY_ERR_ARGUMENT);
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
    }

    #[test]
    fn a_destination_needs_a_path() {
        let scratch = Scratch::new("destination");
        let (harness, _events) = harness();
        let (context, _) = start(&scratch.config(), &harness).expect("start");
        let path = CString::new(scratch.0.join("destination").to_str().expect("utf-8")).expect("no NUL");
        assert_eq!(unsafe { osprey_set_destination(context, path.as_ptr()) }, OSPREY_OK);
        let empty = CString::new("").expect("no NUL");
        assert_eq!(unsafe { osprey_set_destination(context, empty.as_ptr()) }, OSPREY_ERR_ARGUMENT);
        assert_eq!(unsafe { osprey_set_destination(context, ptr::null()) }, OSPREY_ERR_ARGUMENT);
        assert_eq!(unsafe { osprey_stop(context) }, OSPREY_OK);
    }

    #[test]
    fn a_store_failure_has_its_own_code() {
        let err = StoreError::Platform("no".to_owned());
        assert_eq!(code_of(EngineError::Store(err)), OSPREY_ERR_STORE);
    }

    #[test]
    fn a_panic_inside_a_call_comes_back_as_a_code() {
        assert_eq!(guard(|| panic!("a real panic")), OSPREY_ERR_INTERNAL);
        assert_eq!(guard(|| Err(OSPREY_ERR_UNKNOWN_ID)), OSPREY_ERR_UNKNOWN_ID);
        assert_eq!(guard(|| Ok(())), OSPREY_OK);
    }

    fn name_before_paren(text: &str) -> Option<&str> {
        let start = text.find("osprey_")?;
        let rest = &text[start..];
        let end = rest.find('(')?;
        Some(&rest[..end])
    }

    fn declared_functions() -> BTreeSet<String> {
        HEADER
            .lines()
            .filter(|line| line.starts_with("int32_t osprey_"))
            .filter_map(name_before_paren)
            .map(str::to_owned)
            .collect()
    }

    /// The header is by hand, so a test holds it to the code.
    #[test]
    fn a_text_over_either_limit_has_its_own_code() {
        let too_large = |err| code_of(EngineError::Send(err));
        assert_eq!(too_large(SendError::TextTooLarge(1)), OSPREY_ERR_TEXT_TOO_LARGE);
        assert_eq!(too_large(SendError::AskTextTooLarge(1)), OSPREY_ERR_TEXT_TOO_LARGE);
        assert_eq!(too_large(SendError::BadUrl), OSPREY_ERR_ARGUMENT);
        assert_eq!(too_large(SendError::NothingToSend), OSPREY_ERR_ARGUMENT);
    }

    /// Waits for the first event named `name`.
    fn wait_for(events: &mpsc::Receiver<String>, name: &str) -> serde_json::Value {
        loop {
            let json = events.recv_timeout(Duration::from_secs(20)).expect("event");
            let event: serde_json::Value = serde_json::from_str(&json).expect("JSON");
            if event["event"] == name {
                return event;
            }
        }
    }

    #[test]
    fn an_image_is_taken_during_its_ended_call_and_gone_after() {
        let (sender_scratch, receiver_scratch) = (Scratch::new("image-sender"), Scratch::new("image-receiver"));
        let (sender_harness, sender_events) = harness();
        let (receiver_harness, receiver_events) = harness();
        let (sender, _) = start(&sender_scratch.config(), &sender_harness).expect("sender");
        let config = receiver_scratch.config().into_string().expect("utf-8").replace('}', r#","image":true}"#);
        let (receiver, info) = start(&CString::new(config).expect("no NUL"), &receiver_harness).expect("receiver");
        receiver_harness.take_target.store(receiver, Ordering::SeqCst);
        assert_eq!(unsafe { osprey_set_visible(receiver, true) }, OSPREY_OK);

        let mut image = osprey_core::png::header_for_tests(64, 64);
        image.resize(70_000, 3);
        let request = format!(
            r#"{{"host":"127.0.0.1","port":{},"image":"{}"}}"#,
            info.port,
            osprey_core::base64::encode(&image)
        );
        let request = CString::new(request).expect("no NUL");
        let mut id = 0;
        assert_eq!(unsafe { osprey_send(sender, request.as_ptr(), &mut id) }, OSPREY_OK);
        let ask = wait_for(&receiver_events, "ask");
        assert_eq!(ask["items"][0]["kind"], "image");
        let ask_id = ask["id"].as_u64().expect("id");
        assert_eq!(unsafe { osprey_respond_to_ask(receiver, ask_id, true) }, OSPREY_OK);
        let ended = wait_for(&receiver_events, "ended");
        assert_eq!((&ended["state"], &ended["image"]), (&serde_json::json!("done"), &serde_json::json!(70_000)));
        let (taken, again) = receiver_harness.taken.lock().expect("taken").take().expect("taken in the call");
        assert_eq!(taken, image);
        assert_eq!(again, OSPREY_ERR_UNKNOWN_ID, "a take empties the slot");
        let mut length = 0;
        let after = unsafe { osprey_take_image(receiver, ask_id, ptr::null_mut(), 0, &mut length) };
        assert_eq!(after, OSPREY_ERR_UNKNOWN_ID, "nothing is left once the call returned");
        assert_eq!(wait_for(&sender_events, "ended")["state"], "done");
        unsafe {
            assert_eq!(osprey_stop(sender), OSPREY_OK);
            assert_eq!(osprey_stop(receiver), OSPREY_OK);
        }
    }

    #[test]
    fn the_header_matches_the_exports() {
        let exported: BTreeSet<String> = SOURCE
            .lines()
            .filter_map(|line| line.strip_prefix("pub unsafe extern \"C\" fn "))
            .filter_map(name_before_paren)
            .map(str::to_owned)
            .collect();
        assert_eq!(exported.len(), 20);
        assert_eq!(exported, declared_functions());

        let defined: BTreeMap<&str, i64> = HEADER
            .lines()
            .filter_map(|line| line.strip_prefix("#define OSPREY_"))
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(name, value)| Some((name, value.trim().parse().ok()?)))
            .collect();
        let expected = [
            ("OK", i64::from(OSPREY_OK)),
            ("ERR_ARGUMENT", i64::from(OSPREY_ERR_ARGUMENT)),
            ("ERR_UNKNOWN_ID", i64::from(OSPREY_ERR_UNKNOWN_ID)),
            ("ERR_SECRET", i64::from(OSPREY_ERR_SECRET)),
            ("ERR_START", i64::from(OSPREY_ERR_START)),
            ("ERR_STOPPING", i64::from(OSPREY_ERR_STOPPING)),
            ("ERR_IN_CALLBACK", i64::from(OSPREY_ERR_IN_CALLBACK)),
            ("ERR_INTERNAL", i64::from(OSPREY_ERR_INTERNAL)),
            ("ERR_TEXT_TOO_LARGE", i64::from(OSPREY_ERR_TEXT_TOO_LARGE)),
            ("ERR_STORE", i64::from(OSPREY_ERR_STORE)),
            ("ERR_BUFFER_TOO_SMALL", i64::from(OSPREY_ERR_BUFFER_TOO_SMALL)),
            ("SECRET_FOUND", i64::from(OSPREY_SECRET_FOUND)),
            ("SECRET_MISSING", i64::from(OSPREY_SECRET_MISSING)),
            ("SECRET_MAX", OSPREY_SECRET_MAX as i64),
            ("CODE_SIZE", OSPREY_CODE_SIZE as i64),
            ("DEVICE_ID_SIZE", OSPREY_DEVICE_ID_SIZE as i64),
            ("ADVERTISED_ID_SIZE", OSPREY_ADVERTISED_ID_SIZE as i64),
            ("INPUT_MOVE", i64::from(OSPREY_INPUT_MOVE)),
            ("INPUT_BUTTON", i64::from(OSPREY_INPUT_BUTTON)),
            ("INPUT_WHEEL", i64::from(OSPREY_INPUT_WHEEL)),
            ("INPUT_KEY", i64::from(OSPREY_INPUT_KEY)),
        ];
        assert_eq!(defined, BTreeMap::from(expected));
    }
}
