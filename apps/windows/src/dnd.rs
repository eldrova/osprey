//! Files dropped on the flyout, through OLE's `IDropTarget`. OLE calls in on the UI thread,
//! from inside the message loop, so the handlers go through `platform`'s functions, which keep
//! the rule of never holding a borrow across a Win32 call.
//!
//! The effect is only ever copy or none. A move would let Explorer delete the originals after
//! the drop, so it is never offered, whatever the keys held. `Drop` copies the paths out and
//! returns at once, because the source waits for it.

use std::cell::Cell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, POINTL};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
    RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::{Ref, Result, implement};

use crate::platform;

/// The most paths taken from one drop. A drop of more sends none, rather than part of it.
const PATH_LIMIT: u32 = 16_384;

#[implement(IDropTarget)]
struct DropTarget {
    hwnd: HWND,
    /// Whether the drag over the flyout now carries files and a send could start.
    accepted: Cell<bool>,
}

/// Makes the flyout a drop target. OLE must be initialized on this thread.
pub fn register(hwnd: HWND) -> bool {
    let target: IDropTarget = DropTarget {
        hwnd,
        accepted: Cell::new(false),
    }
    .into();
    // SAFETY: a window this thread owns; OLE keeps its own reference to the target.
    unsafe { RegisterDragDrop(hwnd, &target) }.is_ok()
}

pub fn revoke(hwnd: HWND) {
    // SAFETY: a window this thread owns. Revoking one that was never registered fails harmlessly.
    let _ = unsafe { RevokeDragDrop(hwnd) };
}

fn files_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

fn has_files(data: &IDataObject) -> bool {
    let format = files_format();
    // SAFETY: a valid FORMATETC for the call.
    unsafe { data.QueryGetData(&format) }.is_ok()
}

/// The dropped paths, or None when there are none or too many.
fn paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
    let format = files_format();
    // SAFETY: a valid FORMATETC; the medium is released below.
    let mut medium = unsafe { data.GetData(&format) }.ok()?;
    // SAFETY: an HGLOBAL medium holds a DROPFILES block, which DragQueryFileW reads.
    let paths = unsafe {
        let hdrop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        if count == 0 || count > PATH_LIMIT {
            None
        } else {
            let mut paths = Vec::with_capacity(count as usize);
            for index in 0..count {
                let length = DragQueryFileW(hdrop, index, None);
                if length == 0 {
                    continue;
                }
                let mut buffer = vec![0u16; length as usize + 1];
                let copied = DragQueryFileW(hdrop, index, Some(&mut buffer)) as usize;
                buffer.truncate(copied);
                paths.push(PathBuf::from(OsString::from_wide(&buffer)));
            }
            (!paths.is_empty()).then_some(paths)
        }
    };
    // SAFETY: the medium GetData filled, released once.
    unsafe { ReleaseStgMedium(&mut medium) };
    paths
}

/// Copy when files can go and the source allows a copy, else nothing. Never a move.
fn effect(accepted: bool, allowed: *mut DROPEFFECT) -> DROPEFFECT {
    if allowed.is_null() {
        return DROPEFFECT_NONE;
    }
    // SAFETY: OLE passes a valid in-out pointer.
    let allowed = unsafe { *allowed };
    if accepted && allowed.0 & DROPEFFECT_COPY.0 != 0 { DROPEFFECT_COPY } else { DROPEFFECT_NONE }
}

fn set(out: *mut DROPEFFECT, value: DROPEFFECT) {
    if !out.is_null() {
        // SAFETY: OLE passes a valid in-out pointer.
        unsafe { *out = value };
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect_out: *mut DROPEFFECT,
    ) -> Result<()> {
        let accepted = data.as_ref().is_some_and(has_files) && platform::accepts_drop();
        self.accepted.set(accepted);
        set(effect_out, effect(accepted, effect_out));
        platform::drag_entered(self.hwnd, accepted);
        Ok(())
    }

    fn DragOver(&self, _keys: MODIFIERKEYS_FLAGS, _point: &POINTL, effect_out: *mut DROPEFFECT) -> Result<()> {
        set(effect_out, effect(self.accepted.get(), effect_out));
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.accepted.set(false);
        platform::drag_left(self.hwnd);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect_out: *mut DROPEFFECT,
    ) -> Result<()> {
        let chosen = effect(self.accepted.replace(false), effect_out);
        let paths = if chosen == DROPEFFECT_COPY { data.as_ref().and_then(paths) } else { None };
        set(effect_out, if paths.is_some() { DROPEFFECT_COPY } else { DROPEFFECT_NONE });
        platform::dropped(self.hwnd, paths);
        Ok(())
    }
}
