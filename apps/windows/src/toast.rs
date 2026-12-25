//! Toasts for Asks, through WinRT's `ToastNotificationManager`. An app that is not packaged may
//! show one only under an app id that a Start menu shortcut carries (`shell::ensure_start_menu`),
//! so the process takes `APP_ID` before any window exists.
//!
//! The XML, the arguments and the rule of which Asks get a toast are `osprey_ui::receive`, tested
//! on the Mac. A press on a toast comes on a system thread: the handler reads only the values
//! it was given, never the UI thread's state, and posts `WM_TOAST` with numbers, as the DNS
//! callbacks do.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::ffi::c_void;
use std::hash::{BuildHasher, Hasher};

use osprey_ui::receive::{APP_ID, Activation, activation};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{HSTRING, IInspectable, Interface, Ref};

/// A press on a toast: wParam is `ACCEPT`, `DECLINE` or `OPEN`, lParam the Ask's id.
pub const WM_TOAST: u32 = WM_APP + 7;
pub const ACCEPT: usize = 1;
pub const DECLINE: usize = 2;
pub const OPEN: usize = 3;

struct Toasts {
    notifier: ToastNotifier,
    /// A value of this run, in every toast's arguments and as their group, since the engine
    /// numbers Asks from 1 on each run.
    launch: String,
    shown: HashMap<u64, ToastNotification>,
    window: isize,
}

thread_local! {
    static TOASTS: RefCell<Option<Toasts>> = const { RefCell::new(None) };
}

/// Takes the app id for this process. Before any window, as Windows asks.
pub fn set_app_id() {
    // SAFETY: a valid string for the call.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID)) };
}

/// Readies toasts for the flyout `hwnd`, and takes away any an earlier run left, whose
/// buttons would answer nothing. Without a notifier, Asks show in the panel only.
pub fn init(hwnd: HWND) {
    let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))
    else {
        return;
    };
    if let Ok(history) = ToastNotificationManager::History() {
        let _ = history.ClearWithId(&HSTRING::from(APP_ID));
    }
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(std::process::id().into());
    let launch = format!("{:016x}", hasher.finish());
    TOASTS.with(|toasts| {
        toasts.replace(Some(Toasts {
            notifier,
            launch,
            shown: HashMap::new(),
            window: hwnd.0 as isize,
        }))
    });
}

/// This run's value for `osprey_ui::receive::toast_xml`, None without toasts.
pub fn launch() -> Option<String> {
    TOASTS.with(|toasts| toasts.borrow().as_ref().map(|toasts| toasts.launch.clone()))
}

/// Keeps one toast for each Ask in `wanted`, and takes away the rest. `xml` gives a new
/// toast's document.
pub fn sync(wanted: &[u64], xml: impl Fn(u64) -> Option<String>) {
    TOASTS.with(|toasts| {
        let Ok(mut toasts) = toasts.try_borrow_mut() else {
            return;
        };
        let Some(toasts) = toasts.as_mut() else {
            return;
        };
        let gone: Vec<u64> = toasts.shown.keys().filter(|id| !wanted.contains(id)).copied().collect();
        for id in gone {
            if let Some(toast) = toasts.shown.remove(&id) {
                toasts.remove(id, &toast);
            }
        }
        for &id in wanted {
            if toasts.shown.contains_key(&id) {
                continue;
            }
            if let Some(toast) = xml(id).and_then(|xml| toasts.show(id, &xml).ok()) {
                toasts.shown.insert(id, toast);
            }
        }
    });
}

/// Takes every toast of this run away, as the app ends.
pub fn clear() {
    TOASTS.with(|toasts| {
        if let Ok(mut toasts) = toasts.try_borrow_mut()
            && let Some(toasts) = toasts.take()
            && let Ok(history) = ToastNotificationManager::History()
        {
            let _ = history.RemoveGroupWithId(&HSTRING::from(toasts.launch.as_str()),
                &HSTRING::from(APP_ID));
        }
    });
}

impl Toasts {
    fn show(&self, id: u64, xml: &str) -> windows::core::Result<ToastNotification> {
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(xml))?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        toast.SetTag(&HSTRING::from(id.to_string()))?;
        toast.SetGroup(&HSTRING::from(self.launch.as_str()))?;
        let (launch, window) = (self.launch.clone(), self.window);
        let handler = TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_, args: Ref<IInspectable>| {
                if let Ok(args) = args.ok()
                    && let Ok(args) = args.cast::<ToastActivatedEventArgs>()
                    && let Ok(arguments) = args.Arguments()
                    && let Some(pressed) = activation(&arguments.to_string_lossy(), &launch)
                {
                    let (action, id) = match pressed {
                        Activation::Answer { id, accept: true } => (ACCEPT, id),
                        Activation::Answer { id, accept: false } => (DECLINE, id),
                        Activation::Open => (OPEN, 0),
                    };
                    let hwnd = HWND(window as *mut c_void);
                    // SAFETY: posting to a window handle is safe even if it is gone.
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_TOAST, WPARAM(action),
                        LPARAM(id as isize)) };
                }
                Ok(())
            },
        );
        toast.Activated(&handler)?;
        self.notifier.Show(&toast)?;
        Ok(toast)
    }

    fn remove(&self, id: u64, toast: &ToastNotification) {
        let _ = self.notifier.Hide(toast);
        if let Ok(history) = ToastNotificationManager::History() {
            let _ = history.RemoveGroupedTagWithId(&HSTRING::from(id.to_string()),
                &HSTRING::from(self.launch.as_str()), &HSTRING::from(APP_ID));
        }
    }
}
