//! Windows Firewall through `INetFwPolicy2`. Reading needs no elevation: which network profiles
//! are in use, each profile's settings, and the rules for this program. That runs on a worker
//! thread, since a PC can hold hundreds of rules, and posts what `osprey_ui::network::warning` makes
//! of it as a number. Adding the app's rule needs elevation: `elevate` starts a copy of this
//! program with `network::ADD_RULE_ARG` through the `runas` verb, so Windows asks the person, and
//! that copy runs `add_rule` and exits. `ShellExecuteExW` waits for the consent prompt, so it runs
//! on a worker thread too. The decisions are `osprey_ui::network`'s.

use std::sync::atomic::{AtomicBool, Ordering};

use osprey_ui::network::{
    self, Firewall, PROFILE_DOMAIN, PROFILE_PRIVATE, PROFILE_PUBLIC, PROTOCOL_TCP, ProfileState,
    Profiles, REMOTE_ADDRESSES, RULE_NAME, Rule, Warning,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, HWND, LPARAM, VARIANT_FALSE, VARIANT_TRUE, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, NET_FW_ACTION_ALLOW, NET_FW_PROFILE_TYPE2, NET_FW_RULE_DIR_IN,
    NetFwPolicy2, NetFwRule,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED,
    CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch,
};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH, VariantClear};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_HIDE, WM_APP};
use windows::core::{BSTR, Interface, PCWSTR, w};

/// Posted to the flyout with what a check found or how an elevation ended.
pub const WM_FIREWALL: u32 = WM_APP + 9;
/// wParam of a check: lParam is `NO_WARNING`, `PUBLIC` or `BLOCKED`.
pub const CHECKED: usize = 1;
/// wParam of an elevation: lParam is `ADDED`, `FAILED` or `REFUSED`.
pub const ELEVATED: usize = 2;
pub const NO_WARNING: isize = 0;
pub const PUBLIC: isize = 1;
pub const BLOCKED: isize = 2;
pub const ADDED: isize = 0;
pub const FAILED: isize = 1;
pub const REFUSED: isize = 2;

/// The file in the data folder that says the first run's explanation was answered.
const EXPLAINED_FILE: &str = "firewall-explained";
/// The longest an elevated copy may take once the person consented. A copy still running after
/// it reports as failed; the next check reads what it did.
const ADD_RULE_WAIT_MS: u32 = 60_000;
/// Rules read at most, so a firewall with a flood of rules cannot hold the worker for long.
const RULE_LIMIT: usize = 20_000;

static CHECKING: AtomicBool = AtomicBool::new(false);
static ELEVATING: AtomicBool = AtomicBool::new(false);

/// Whether an earlier run answered the explanation.
pub fn explained(data_dir: &std::path::Path) -> bool {
    data_dir.join(EXPLAINED_FILE).exists()
}

/// Notes that the explanation was answered, so it never shows again. A write that fails shows it
/// on the next run, which is the safe side.
pub fn mark_explained(data_dir: &std::path::Path) {
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(data_dir.join(EXPLAINED_FILE), b"");
}

fn program() -> Option<String> {
    std::env::current_exe().ok().and_then(|path| path.into_os_string().into_string().ok())
}

fn post(hwnd: isize, kind: usize, value: isize) {
    let hwnd = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: posting numbers to a window handle; a gone window makes it fail.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_FIREWALL, WPARAM(kind), LPARAM(value)) };
}

/// COM for one worker thread, left again when dropped.
struct Apartment;

impl Apartment {
    fn enter(model: windows::Win32::System::Com::COINIT) -> Option<Apartment> {
        // SAFETY: a thread of this module's own, which leaves the apartment on drop.
        unsafe { CoInitializeEx(None, model) }.ok().ok().map(|()| Apartment)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: pairs with the successful CoInitializeEx in `enter`.
        unsafe { CoUninitialize() };
    }
}

fn policy() -> windows::core::Result<INetFwPolicy2> {
    // SAFETY: a documented class id, in this process.
    unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }
}

/// Reads the profiles and the firewall on a worker thread and posts the warning. One check at a
/// time; a call while one runs does nothing, since that one reads the same state.
pub fn check(hwnd: HWND) {
    if CHECKING.swap(true, Ordering::AcqRel) {
        return;
    }
    let window = hwnd.0 as isize;
    let spawned = std::thread::Builder::new().name("osprey-firewall".to_owned()).spawn(move || {
        let value = match read() {
            (profiles, firewall, Some(program)) => {
                match network::warning(profiles, firewall.as_ref(), &program) {
                    Some(Warning::PublicNetwork) => PUBLIC,
                    Some(Warning::Firewall) => BLOCKED,
                    None => NO_WARNING,
                }
            }
            _ => NO_WARNING,
        };
        CHECKING.store(false, Ordering::Release);
        post(window, CHECKED, value);
    });
    if spawned.is_err() {
        CHECKING.store(false, Ordering::Release);
    }
}

/// The profiles in use, the firewall's state, and this program's path. Whatever could not be read
/// is None, which warns of nothing.
fn read() -> (Option<Profiles>, Option<Firewall>, Option<String>) {
    let Some(program) = program() else {
        return (None, None, None);
    };
    let Some(_apartment) = Apartment::enter(COINIT_MULTITHREADED) else {
        return (None, None, Some(program));
    };
    let Ok(policy) = policy() else {
        return (None, None, Some(program));
    };
    // SAFETY: a policy object this thread made.
    let profiles = unsafe { policy.CurrentProfileTypes() }.ok().map(Profiles::from_mask);
    let firewall = read_firewall(&policy, &program);
    (profiles, firewall, Some(program))
}

fn read_firewall(policy: &INetFwPolicy2, program: &str) -> Option<Firewall> {
    let state = |profile: i32| -> Option<ProfileState> {
        let profile = NET_FW_PROFILE_TYPE2(profile);
        // SAFETY: getters on a policy object this thread made.
        unsafe {
            Some(ProfileState {
                enabled: policy.get_FirewallEnabled(profile).ok()?.as_bool(),
                block_all: policy.get_BlockAllInboundTraffic(profile).ok()?.as_bool(),
                default_allows: policy.get_DefaultInboundAction(profile).ok()? == NET_FW_ACTION_ALLOW,
            })
        }
    };
    let mut rules = Vec::new();
    for_each_rule(policy, |rule, _| {
        if network::same_program(&rule.program, program) {
            rules.push(rule);
        }
    })?;
    Some(Firewall {
        domain: state(PROFILE_DOMAIN)?,
        private: state(PROFILE_PRIVATE)?,
        public: state(PROFILE_PUBLIC)?,
        rules,
    })
}

/// Calls `visit` with each rule that names a program, read into a `Rule`, and its COM object.
/// None when the rules could not be listed.
fn for_each_rule(policy: &INetFwPolicy2, mut visit: impl FnMut(Rule, &INetFwRule)) -> Option<()> {
    // SAFETY: COM calls on objects this thread made; each VARIANT is cleared after use.
    unsafe {
        let rules = policy.Rules().ok()?;
        let list: IEnumVARIANT = rules._NewEnum().ok()?.cast().ok()?;
        for _ in 0..RULE_LIMIT {
            let mut item = [VARIANT::default()];
            let mut fetched = 0u32;
            if list.Next(&mut item, &mut fetched).is_err() || fetched == 0 {
                break;
            }
            let [mut item] = item;
            let inner = &item.Anonymous.Anonymous;
            let rule = if inner.vt == VT_DISPATCH {
                (*inner.Anonymous.pdispVal).as_ref().and_then(|dispatch: &IDispatch| {
                    dispatch.cast::<INetFwRule>().ok()
                })
            } else {
                None
            };
            if let Some(rule) = rule
                && let Some(read) = read_rule(&rule)
            {
                visit(read, &rule);
            }
            let _ = VariantClear(&mut item);
        }
        Some(())
    }
}

fn read_rule(rule: &INetFwRule) -> Option<Rule> {
    // SAFETY: getters on a rule object; a rule with no program has an empty or null name.
    unsafe {
        let program = rule.ApplicationName().map(|name| name.to_string()).unwrap_or_default();
        if program.is_empty() {
            return None;
        }
        Some(Rule {
            program,
            enabled: rule.Enabled().ok()?.as_bool(),
            inbound: rule.Direction().ok()? == NET_FW_RULE_DIR_IN,
            allow: rule.Action().ok()? == NET_FW_ACTION_ALLOW,
            profiles: rule.Profiles().ok()?,
            protocol: rule.Protocol().ok()?,
        })
    }
}

/// Starts the elevated copy that adds the rule, on a worker thread, and posts how it ended. One
/// at a time: a press while Windows asks does nothing.
pub fn elevate(hwnd: HWND) {
    if ELEVATING.swap(true, Ordering::AcqRel) {
        return;
    }
    let window = hwnd.0 as isize;
    let spawned = std::thread::Builder::new().name("osprey-elevate".to_owned()).spawn(move || {
        let result = run_elevated(window);
        ELEVATING.store(false, Ordering::Release);
        post(window, ELEVATED, result);
    });
    if spawned.is_err() {
        ELEVATING.store(false, Ordering::Release);
        post(window, ELEVATED, FAILED);
    }
}

fn run_elevated(window: isize) -> isize {
    let Some(program) = std::env::current_exe().ok() else {
        return FAILED;
    };
    // The shell's own advice for ShellExecuteEx: a single-threaded apartment.
    let Some(_apartment) = Apartment::enter(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
    else {
        return FAILED;
    };
    let file: Vec<u16> = program.as_os_str().encode_wide_nul();
    let parameters: Vec<u16> = network::ADD_RULE_ARG.encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: HWND(window as *mut core::ffi::c_void),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` and its strings live across the call. It returns once the person answered
    // the consent prompt.
    if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
        return if err.code() == ERROR_CANCELLED.to_hresult() { REFUSED } else { FAILED };
    }
    if info.hProcess.is_invalid() {
        return FAILED;
    }
    let mut code = 1u32;
    // SAFETY: the process handle SEE_MASK_NOCLOSEPROCESS gave, closed below.
    let ended = unsafe {
        WaitForSingleObject(info.hProcess, ADD_RULE_WAIT_MS) == WAIT_OBJECT_0
            && GetExitCodeProcess(info.hProcess, &mut code).is_ok()
    };
    // SAFETY: as above.
    let _ = unsafe { CloseHandle(info.hProcess) };
    if ended && code == 0 { ADDED } else { FAILED }
}

trait EncodeWide {
    fn encode_wide_nul(&self) -> Vec<u16>;
}

impl EncodeWide for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain([0]).collect()
    }
}

/// The elevated copy's whole work: turn off the Block rules that would win, put back the app's
/// own rule, and exit 0 when it was added. The rule allows incoming TCP connections to this
/// program on Private and Domain networks, never on Public ones, and only from the local subnet.
/// A rule of the same name an older version made, open to every address, is replaced here.
pub fn add_rule() -> i32 {
    let Some(program) = program() else {
        return 1;
    };
    let Some(_apartment) = Apartment::enter(COINIT_APARTMENTTHREADED) else {
        return 1;
    };
    match put_rule(&program) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn put_rule(program: &str) -> windows::core::Result<()> {
    let policy = policy()?;
    // Rules Windows made when a person cancelled its prompt would win over an Allow rule.
    let _ = for_each_rule(&policy, |rule, object| {
        if rule.stands_in_the_way(program) {
            // SAFETY: a rule object the listing gave.
            let _ = unsafe { object.SetEnabled(VARIANT_FALSE) };
        }
    });
    let name = BSTR::from(RULE_NAME);
    // SAFETY: COM calls on objects this thread made, with owned strings.
    unsafe {
        let rules = policy.Rules()?;
        // An earlier rule of this name may name a program that has moved since. Bounded, since
        // a removal that keeps failing must not loop.
        for _ in 0..16 {
            if rules.Item(&name).is_err() || rules.Remove(&name).is_err() {
                break;
            }
        }
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        rule.SetName(&name)?;
        rule.SetApplicationName(&BSTR::from(program))?;
        rule.SetProtocol(PROTOCOL_TCP)?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetProfiles(PROFILE_PRIVATE | PROFILE_DOMAIN)?;
        rule.SetRemoteAddresses(&BSTR::from(REMOTE_ADDRESSES))?;
        rule.SetEnabled(VARIANT_TRUE)?;
        rules.Add(&rule)?;
    }
    Ok(())
}
