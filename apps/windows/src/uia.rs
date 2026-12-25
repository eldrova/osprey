//! UI Automation for the flyout: the panel is one window drawn with Direct2D, so it exposes its
//! controls and text as fragments of a provider tree. Every element reads its role, name and
//! bounds from the laid-out panel (`osprey_ui::display::DisplayList::nodes`), so what Narrator reads
//! is what the panel draws and hit tests.
//!
//! Providers use COM threading, so their calls arrive on this STA thread, where the thread-local
//! view lives. A provider call can come in while the window procedure is inside another call,
//! so every read goes through `platform::access`, which gives up rather than wait on a borrow,
//! and an Invoke, Toggle or SetFocus is posted to the window instead of run in place. The code
//! entry's Value pattern is read-only: digits come in through the window's keys only.

use std::cell::RefCell;

use osprey_ui::control::{ControlId, Node, Role};
use windows::Win32::Foundation::{E_OUTOFMEMORY, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{
    IInvokeProvider, IInvokeProvider_Impl, IRawElementProviderFragment,
    IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
    IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple,
    IRawElementProviderSimple_Impl, IToggleProvider, IToggleProvider_Impl, IValueProvider,
    IValueProvider_Impl, NavigateDirection,
    NavigateDirection_FirstChild, NavigateDirection_LastChild, NavigateDirection_NextSibling,
    NavigateDirection_Parent, NavigateDirection_PreviousSibling, ProviderOptions,
    ProviderOptions_ServerSideProvider, ProviderOptions_UseComThreading,
    StructureChangeType_ChildrenInvalidated, ToggleState, ToggleState_Off, ToggleState_On,
    UIA_AutomationFocusChangedEventId, UIA_AutomationIdPropertyId, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ControlTypePropertyId, UIA_EditControlTypeId,
    UIA_E_ELEMENTNOTAVAILABLE, UIA_E_INVALIDOPERATION,
    UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsKeyboardFocusablePropertyId, UIA_NamePropertyId, UIA_PATTERN_ID,
    UIA_PROPERTY_ID, UIA_ProgressBarControlTypeId, UIA_TextControlTypeId, UIA_TogglePatternId,
    UIA_ValueIsReadOnlyPropertyId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
    UiaAppendRuntimeId, UiaClientsAreListening, UiaHostProviderFromHwnd, UiaRaiseAutomationEvent,
    UiaRaiseStructureChangedEvent, UiaRect, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{
    BOOL, BSTR, Error, HRESULT, IUnknown, IUnknownImpl, Interface, PCWSTR, Result, implement,
};

use crate::platform::{self, WM_ACTIVATE_CONTROL, WM_FOCUS_CONTROL};

thread_local! {
    /// The root provider handed to UI Automation, kept so every request gets the same one.
    static ROOT: RefCell<Option<IRawElementProviderSimple>> = const { RefCell::new(None) };
}

/// Runtime ids of text elements start here, above every control code.
const TEXT_BASE: i32 = 1_000_000;

/// Answers `WM_GETOBJECT` for UI Automation's root. None for other object ids, which
/// `DefWindowProc` answers.
pub fn get_object(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    // The object id arrives as a 32-bit value in lParam.
    if lparam.0 as i32 != UiaRootObjectId {
        return None;
    }
    let root = root(hwnd);
    // SAFETY: the arguments of this WM_GETOBJECT, and a live provider.
    Some(unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &root) })
}

/// Lets UI Automation release the providers, on `WM_DESTROY`.
pub fn disconnect(hwnd: HWND) {
    ROOT.with(|root| root.take());
    // SAFETY: zeros and no provider are the documented way to say the window is going.
    unsafe { UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None) };
}

/// Tells listeners the keyboard focus moved to `id`, so Narrator reads it.
pub fn focus_changed(hwnd: HWND, id: ControlId) {
    if !listening() {
        return;
    }
    let element: IRawElementProviderSimple = Element::new(hwnd, Key::Control(id)).into();
    // SAFETY: a live provider and a documented event id.
    let _ = unsafe { UiaRaiseAutomationEvent(&element, UIA_AutomationFocusChangedEventId) };
}

/// Tells listeners the panel's elements changed, after new content.
pub fn structure_changed(hwnd: HWND) {
    if !listening() {
        return;
    }
    let root = root(hwnd);
    // SAFETY: a live provider. ChildrenInvalidated takes no runtime id.
    let _ = unsafe {
        UiaRaiseStructureChangedEvent(&root, StructureChangeType_ChildrenInvalidated,
            std::ptr::null_mut(), 0)
    };
}

fn listening() -> bool {
    // SAFETY: no arguments.
    unsafe { UiaClientsAreListening() }.as_bool()
}

fn root(hwnd: HWND) -> IRawElementProviderSimple {
    ROOT.with(|root| {
        root.borrow_mut()
            .get_or_insert_with(|| Root { hwnd }.into())
            .clone()
    })
}

/// A COM call's way of returning S_OK with no object: UI Automation reads a null result.
fn none<T>() -> Result<T> {
    Err(Error::empty())
}

fn gone<T>() -> Result<T> {
    Err(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32).into())
}

/// Which element a provider stands for. A control is found by its id, which survives a
/// relayout; a text element by its place in the list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Control(ControlId),
    Text(usize),
}

impl Key {
    fn of(index: usize, node: &Node) -> Key {
        match node.control {
            Some(id) => Key::Control(id),
            None => Key::Text(index),
        }
    }

    fn find(self, nodes: &[Node]) -> Option<usize> {
        match self {
            Key::Control(id) => nodes.iter().position(|node| node.control == Some(id)),
            Key::Text(index) => nodes
                .get(index)
                .filter(|node| node.control.is_none())
                .map(|_| index),
        }
    }

    /// The parts after `UiaAppendRuntimeId`. A device row's follow its device, not its place.
    fn runtime_id(self) -> Vec<i32> {
        match self {
            Key::Control(id) => id.runtime_id().to_vec(),
            Key::Text(index) => vec![TEXT_BASE.saturating_add(i32::try_from(index).unwrap_or(0))],
        }
    }
}

/// The element `key` with its current node, or the panel's state is unavailable.
fn current(key: Key) -> Option<(usize, Node, Option<ControlId>)> {
    platform::access(|access| {
        let index = key.find(access.nodes)?;
        Some((index, access.nodes[index].clone(), access.focus))
    })
    .flatten()
}

fn element_at(hwnd: HWND, index: usize) -> Option<IRawElementProviderFragment> {
    let key = platform::access(|access| access.nodes.get(index).map(|node| Key::of(index, node)))
        .flatten()?;
    Some(Element::new(hwnd, key).into())
}

/// A rectangle in DIPs from the client area's corner, in screen pixels.
fn to_screen(hwnd: HWND, bounds: osprey_ui::display::Bounds, scale: f32) -> UiaRect {
    let mut origin = POINT::default();
    // SAFETY: a window this thread owns and a valid POINT.
    let _ = unsafe { ClientToScreen(hwnd, &mut origin) };
    UiaRect {
        left: f64::from(origin.x) + f64::from(bounds.x * scale),
        top: f64::from(origin.y) + f64::from(bounds.y * scale),
        width: f64::from(bounds.width * scale),
        height: f64::from(bounds.height * scale),
    }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot)]
struct Root {
    hwnd: HWND,
}

impl IRawElementProviderSimple_Impl for Root_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        none()
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        // The window has no title, so it reads as its first text: the panel's heading.
        if property == UIA_NamePropertyId {
            let name = platform::access(|access| {
                access
                    .nodes
                    .iter()
                    .find(|node| node.role == Role::Text)
                    .map(|node| node.name.clone())
            })
            .flatten();
            if let Some(name) = name {
                return Ok(VARIANT::from(name.as_str()));
            }
        }
        Ok(VARIANT::default())
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        // SAFETY: the window this provider belongs to.
        unsafe { UiaHostProviderFromHwnd(self.hwnd) }
    }
}

impl IRawElementProviderFragment_Impl for Root_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let count = platform::access(|access| access.nodes.len()).unwrap_or(0);
        let index = if direction == NavigateDirection_FirstChild {
            0
        } else if direction == NavigateDirection_LastChild {
            count.wrapping_sub(1)
        } else {
            // The host window's provider gives the root's parent and siblings.
            return none();
        };
        element_at(self.hwnd, index).map_or_else(none, Ok)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        // A root hosted by a window takes the window's runtime id.
        Ok(std::ptr::null_mut())
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        // Empty: the host window gives the root's bounds.
        Ok(UiaRect::default())
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for Root_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let mut point = POINT {
            x: x as i32,
            y: y as i32,
        };
        // SAFETY: a window this thread owns and a valid POINT.
        let _ = unsafe { ScreenToClient(self.hwnd, &mut point) };
        let hit = platform::access(|access| {
            let (x, y) = (point.x as f32 / access.scale, point.y as f32 / access.scale);
            // Controls first: a text node never covers one, but a control is what a person
            // points at.
            let control = access
                .nodes
                .iter()
                .position(|node| node.control.is_some() && node.bounds.contains(x, y));
            control.or_else(|| access.nodes.iter().position(|node| node.bounds.contains(x, y)))
        })
        .flatten();
        match hit.and_then(|index| element_at(self.hwnd, index)) {
            Some(element) => Ok(element),
            None => Ok(self.to_interface()),
        }
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let focus = platform::access(|access| access.focus).flatten();
        match focus {
            Some(id) => Ok(Element::new(self.hwnd, Key::Control(id)).into()),
            None => none(),
        }
    }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IInvokeProvider,
    IToggleProvider, IValueProvider)]
struct Element {
    hwnd: HWND,
    key: Key,
}

impl Element {
    fn new(hwnd: HWND, key: Key) -> Element {
        Element { hwnd, key }
    }

    /// Posts `message` with this control's code, so the window acts on it after this call.
    fn post(&self, message: u32) -> Result<()> {
        let Key::Control(id) = self.key else {
            return gone();
        };
        if current(self.key).is_none() {
            return gone();
        }
        // SAFETY: posting carries no pointers.
        let (kind, key) = id.code();
        unsafe { PostMessageW(Some(self.hwnd), message, WPARAM(kind as usize), LPARAM(key as isize)) }
    }
}

impl IRawElementProviderSimple_Impl for Element_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        let Some((_, node, _)) = current(self.key) else {
            return gone();
        };
        let wanted = match node.role {
            Role::Button => UIA_InvokePatternId,
            Role::CheckBox => UIA_TogglePatternId,
            // The code entry offers its digits so far through a read-only Value pattern; keys
            // reach it through the window.
            Role::Edit => UIA_ValuePatternId,
            Role::Text | Role::ProgressBar => return none(),
        };
        if pattern == wanted { Ok(self.to_interface()) } else { none() }
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let Some((index, node, focus)) = current(self.key) else {
            return gone();
        };
        let value = if property == UIA_NamePropertyId {
            VARIANT::from(node.name.as_str())
        } else if property == UIA_ControlTypePropertyId {
            let kind = match node.role {
                Role::Button => UIA_ButtonControlTypeId,
                Role::CheckBox => UIA_CheckBoxControlTypeId,
                Role::Text => UIA_TextControlTypeId,
                Role::ProgressBar => UIA_ProgressBarControlTypeId,
                Role::Edit => UIA_EditControlTypeId,
            };
            VARIANT::from(kind.0)
        } else if property == UIA_AutomationIdPropertyId {
            let id = node.control.map_or_else(|| format!("text-{index}"), ControlId::name);
            VARIANT::from(id.as_str())
        } else if property == UIA_IsKeyboardFocusablePropertyId {
            VARIANT::from(node.control.is_some())
        } else if property == UIA_HasKeyboardFocusPropertyId {
            VARIANT::from(node.control.is_some() && node.control == focus)
        } else if property == UIA_IsEnabledPropertyId {
            VARIANT::from(true)
        } else if property == UIA_ValueValuePropertyId && node.value.is_some() {
            VARIANT::from(node.value.as_deref().unwrap_or_default())
        } else if property == UIA_ValueIsReadOnlyPropertyId && node.value.is_some() {
            VARIANT::from(true)
        } else {
            VARIANT::default()
        };
        Ok(value)
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        // Only the root is hosted by the window.
        none()
    }
}

impl IRawElementProviderFragment_Impl for Element_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let Some((index, _, _)) = current(self.key) else {
            return gone();
        };
        let target = if direction == NavigateDirection_Parent {
            return root(self.hwnd).cast();
        } else if direction == NavigateDirection_NextSibling {
            index + 1
        } else if direction == NavigateDirection_PreviousSibling && index > 0 {
            index - 1
        } else {
            // No previous sibling for the first, and elements have no children.
            return none();
        };
        element_at(self.hwnd, target).map_or_else(none, Ok)
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let mut ids = vec![UiaAppendRuntimeId as i32];
        ids.extend(self.key.runtime_id());
        // SAFETY: a vector of 32-bit integers, filled in place.
        unsafe {
            let array = SafeArrayCreateVector(VT_I4, 0, ids.len() as u32);
            if array.is_null() {
                return Err(E_OUTOFMEMORY.into());
            }
            for (index, value) in ids.iter().enumerate() {
                let index = index as i32;
                SafeArrayPutElement(array, &index, (value as *const i32).cast())?;
            }
            Ok(array)
        }
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        let Some((_, node, _)) = current(self.key) else {
            return gone();
        };
        let scale = platform::access(|access| access.scale).unwrap_or(1.0);
        Ok(to_screen(self.hwnd, node.bounds, scale))
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        match self.key {
            Key::Control(_) => self.post(WM_FOCUS_CONTROL),
            // Text takes no focus.
            Key::Text(_) => Ok(()),
        }
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        root(self.hwnd).cast()
    }
}

impl IInvokeProvider_Impl for Element_Impl {
    fn Invoke(&self) -> Result<()> {
        self.post(WM_ACTIVATE_CONTROL)
    }
}

impl IToggleProvider_Impl for Element_Impl {
    fn Toggle(&self) -> Result<()> {
        self.post(WM_ACTIVATE_CONTROL)
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        let Some((_, node, _)) = current(self.key) else {
            return gone();
        };
        Ok(if node.toggled == Some(true) { ToggleState_On } else { ToggleState_Off })
    }
}

impl IValueProvider_Impl for Element_Impl {
    fn SetValue(&self, _value: &PCWSTR) -> Result<()> {
        // Read-only: a code goes in key by key, so a full code is never sent from here.
        Err(HRESULT(UIA_E_INVALIDOPERATION as i32).into())
    }

    fn Value(&self) -> Result<BSTR> {
        let Some((_, node, _)) = current(self.key) else {
            return gone();
        };
        Ok(BSTR::from(node.value.as_deref().unwrap_or_default()))
    }

    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(true.into())
    }
}
