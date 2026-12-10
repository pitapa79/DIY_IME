use std::{mem::ManuallyDrop, os::raw::c_void, ptr, sync::OnceLock};

use crate::diagnostics::trace;
use windows::Win32::{
    Foundation::{E_FAIL, ERROR_SUCCESS, HWND, LPARAM, WPARAM},
    Storage::Packaging::Appx::GetCurrentPackageFamilyName,
    System::{
        Com::CoTaskMemFree,
        Threading::GetCurrentThreadId,
        Variant::{VT_EMPTY, VT_I4},
    },
    UI::{
        Controls::EM_GETPASSWORDCHAR,
        Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled},
        TextServices::{
            GUID_COMPARTMENT_EMPTYCONTEXT, GUID_COMPARTMENT_KEYBOARD_DISABLED,
            GUID_PROP_INPUTSCOPE, IS_DEFAULT, ITfCompartmentMgr, ITfContext, ITfInputScope,
            ITfRange, TF_DEFAULT_SELECTION, TF_SELECTION, TS_SD_READONLY,
        },
        WindowsAndMessaging::{
            ES_PASSWORD, ES_READONLY, GWL_STYLE, GetClassNameW, GetWindowLongW,
            GetWindowThreadProcessId, RealGetWindowClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
            WS_CHILD, WS_DISABLED,
        },
    },
};
use windows_core::{IUnknown, Interface, PWSTR};

pub(crate) fn editable_selection(context: &ITfContext, cookie: u32) -> Option<ITfRange> {
    let manager: ITfCompartmentMgr = context.cast().ok()?;
    let compartment = unsafe {
        manager
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)
            .ok()?
    };
    let flag = unsafe { compartment.GetValue().ok()? };
    let fields = unsafe { flag.as_raw().Anonymous.Anonymous };
    let native = native_edit_state(context);
    if native == Some(false) {
        trace!("DIY IME Stage B: native Edit attributes reject input");
        return None;
    }
    if fields.vt != VT_I4.0 {
        if fields.vt == VT_EMPTY.0 {
            trace!("DIY IME Stage B: keyboard compartment has no value (VT_EMPTY)");
        } else {
            trace!("DIY IME Stage B: keyboard compartment has an unsupported value type");
        }
        if fields.vt != VT_EMPTY.0 {
            #[cfg(feature = "stage-b-diagnostics")]
            trace_input_scope(context, cookie);
            return None;
        }
    }
    if fields.vt == VT_I4.0 && unsafe { fields.Anonymous.lVal } != 0 {
        trace!("DIY IME Stage B: keyboard compartment explicitly disables input");
        return None;
    }
    let empty = unsafe {
        manager
            .GetCompartment(&GUID_COMPARTMENT_EMPTYCONTEXT)
            .ok()?
            .GetValue()
            .ok()?
    };
    let empty_fields = unsafe { empty.as_raw().Anonymous.Anonymous };
    if empty_fields.vt != VT_EMPTY.0
        && (empty_fields.vt != VT_I4.0 || unsafe { empty_fields.Anonymous.lVal } != 0)
    {
        trace!("DIY IME Stage B: empty context compartment rejects input");
        return None;
    }
    if unsafe { context.GetStatus().ok()?.dwDynamicFlags } & TS_SD_READONLY != 0 {
        trace!("DIY IME Stage B: document is read-only");
        return None;
    }
    let mut selections = [TF_SELECTION::default()];
    let mut count = 0;
    let result =
        unsafe { context.GetSelection(cookie, TF_DEFAULT_SELECTION, &mut selections, &mut count) };
    let [selection] = selections;
    let range = ManuallyDrop::into_inner(selection.range);
    result
        .inspect_err(|_| {
            trace!("DIY IME Stage B: document selection query failed");
        })
        .ok()?;
    if count != 1 {
        trace!("DIY IME Stage B: document selection is not singular");
        return None;
    }
    let range = range?;
    let property = unsafe { context.GetAppProperty(&GUID_PROP_INPUTSCOPE) }
        .inspect_err(|_| {
            trace!("DIY IME Stage B: document InputScope property unavailable");
        })
        .ok()?;
    let value = match unsafe { property.GetValue(cookie, &range) } {
        Ok(value) => value,
        Err(error) => {
            trace!("DIY IME Stage B: document InputScope value query failed");
            #[cfg(feature = "stage-b-diagnostics")]
            trace_failed_scope(context, cookie, &range, error.code());
            if error.code() == E_FAIL && notepad_ordinary_selection(context, cookie, &range) {
                trace!("DIY IME Stage B: focused Windows Notepad document attributes verified");
                return Some(range);
            }
            return None;
        }
    };
    if unsafe { value.as_raw().Anonymous.Anonymous.vt } == VT_EMPTY.0 {
        if native_edit_state(context) == Some(true) {
            trace!("DIY IME Stage B: ordinary native Edit attributes verified");
            return Some(range);
        }
        trace!("DIY IME Stage B: InputScope absent without a verified native Edit");
        return None;
    }
    let scope: ITfInputScope = IUnknown::try_from(&value).ok()?.cast().ok()?;
    if !ordinary_scope(&scope) {
        trace!("DIY IME Stage B: InputScope did not confirm ordinary field");
        return None;
    }
    if native.is_some() && native_edit_state(context) != Some(true) {
        return None;
    }
    Some(range)
}

fn notepad_ordinary_selection(context: &ITfContext, cookie: u32, range: &ITfRange) -> bool {
    static IS_NOTEPAD: OnceLock<bool> = OnceLock::new();
    if !*IS_NOTEPAD.get_or_init(|| {
        let mut name = [0; 128];
        let mut length = name.len() as u32;
        let status = unsafe { GetCurrentPackageFamilyName(&mut length, PWSTR(name.as_mut_ptr())) };
        status == ERROR_SUCCESS
            && name.get(..length as usize).is_some_and(|name| {
                name.iter()
                    .copied()
                    .eq("Microsoft.WindowsNotepad_8wekyb3d8bbwe\0".encode_utf16())
            })
    }) {
        trace!("DIY IME Stage B: Windows Notepad package identity did not match");
        return false;
    }

    let stored = unsafe {
        context
            .GetProperty(&GUID_PROP_INPUTSCOPE)
            .and_then(|property| property.GetValue(cookie, range))
    };
    // A separate stored classification must not be ignored.
    match stored {
        Ok(value) if unsafe { value.as_raw().Anonymous.Anonymous.vt } == VT_EMPTY.0 => {}
        Err(error) if error.code() == E_FAIL => {}
        _ => {
            trace!("DIY IME Stage B: stored InputScope is not eligible for Notepad fallback");
            return false;
        }
    }
    let Ok(window) = (unsafe { context.GetActiveView().and_then(|view| view.GetWnd()) }) else {
        return false;
    };
    let mut class = [0; 16];
    let size = unsafe { GetClassNameW(window, &mut class) };
    let ordinary = size == 13
        && class[..13]
            .iter()
            .copied()
            .eq("RichEditD2DPT".encode_utf16())
        && ordinary_focused_richedit(window);
    if !ordinary {
        trace!("DIY IME Stage B: Notepad native protection checks did not pass");
    }
    ordinary
}

fn ordinary_focused_richedit(window: HWND) -> bool {
    let eligible = || unsafe {
        let style = GetWindowLongW(window, GWL_STYLE) as u32;
        GetFocus() == window
            && GetWindowThreadProcessId(window, None) == GetCurrentThreadId()
            && IsWindowEnabled(window).as_bool()
            && style & WS_CHILD.0 != 0
            && style & ((ES_PASSWORD | ES_READONLY) as u32 | WS_DISABLED.0) == 0
    };
    if !eligible() {
        return false;
    }
    let mut mask = 0;
    let read = unsafe {
        SendMessageTimeoutW(
            window,
            EM_GETPASSWORDCHAR,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            20,
            Some(&mut mask),
        )
    };
    read.0 != 0 && mask == 0 && eligible()
}

#[cfg(feature = "stage-b-diagnostics")]
fn trace_failed_scope(
    context: &ITfContext,
    cookie: u32,
    range: &ITfRange,
    status: windows_core::HRESULT,
) {
    use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
    use windows_core::PCWSTR;

    // Only the HRESULT is emitted. Do not inspect input or the contents of the range.
    let message: Vec<u16> = format!(
        "DIY IME Stage B: InputScope HRESULT 0x{:08X}\0",
        status.0 as u32
    )
    .encode_utf16()
    .collect();
    unsafe { OutputDebugStringW(PCWSTR(message.as_ptr())) };

    let available = (|| {
        let stored = unsafe { context.GetProperty(&GUID_PROP_INPUTSCOPE).ok()? };
        let value = unsafe { stored.GetValue(cookie, range).ok()? };
        if unsafe { value.as_raw().Anonymous.Anonymous.vt } == VT_EMPTY.0 {
            return None;
        }
        let scope: ITfInputScope = IUnknown::try_from(&value).ok()?.cast().ok()?;
        Some(ordinary_scope(&scope))
    })();
    match available {
        Some(true) => {
            trace!("DIY IME Stage B: stored TSF property exposed ordinary InputScope");
        }
        Some(false) => {
            trace!("DIY IME Stage B: stored TSF property exposed non-ordinary InputScope");
        }
        None => {
            trace!("DIY IME Stage B: stored TSF property did not expose InputScope");
        }
    }
}

fn native_edit_state(context: &ITfContext) -> Option<bool> {
    let window = unsafe {
        context
            .GetActiveView()
            .and_then(|view| view.GetWnd())
            .ok()?
    };
    if window.0.is_null() {
        return None;
    }
    let mut name = [0; 16];
    let length = unsafe { GetClassNameW(window, &mut name) };
    #[cfg(feature = "stage-b-diagnostics")]
    if length == 13
        && name[..13]
            .iter()
            .copied()
            .eq("RichEditD2DPT".encode_utf16())
    {
        if unsafe { GetFocus() } == window {
            trace!("DIY IME Stage B: active view is the focused RichEditD2DPT window");
        } else {
            trace!("DIY IME Stage B: active view RichEditD2DPT does not own focus");
        }
    }
    let is_edit = |name: &[u16], length: u32| {
        length == 4 && name[..4].iter().copied().eq("Edit".encode_utf16())
    };
    // Superclassed Edit controls such as WinForms TextBox keep the system Edit
    // window procedure under another class name.
    let class_is_edit = is_edit(&name, length as u32) || {
        let mut real = [0; 16];
        let length = unsafe { RealGetWindowClassW(window, &mut real) };
        is_edit(&real, length)
    };
    if !class_is_edit {
        return None;
    }
    let eligible = || {
        let style = unsafe { GetWindowLongW(window, GWL_STYLE) } as u32;
        style & WS_CHILD.0 != 0
            && style & ((ES_PASSWORD | ES_READONLY) as u32 | WS_DISABLED.0) == 0
            && unsafe { IsWindowEnabled(window).as_bool() && GetFocus() == window }
    };
    if !eligible() {
        return Some(false);
    }
    let mut mask = 0;
    let read = unsafe {
        SendMessageTimeoutW(
            window,
            EM_GETPASSWORDCHAR,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            20,
            Some(&mut mask),
        )
    };
    Some(read.0 != 0 && mask == 0 && eligible())
}

#[cfg(feature = "stage-b-diagnostics")]
fn trace_input_scope(context: &ITfContext, cookie: u32) {
    // Inspect classification metadata only, even when text access is blocked.
    let classification = (|| {
        let mut selections = [TF_SELECTION::default()];
        let mut count = 0;
        let result = unsafe {
            context.GetSelection(cookie, TF_DEFAULT_SELECTION, &mut selections, &mut count)
        };
        let [selection] = selections;
        let range = ManuallyDrop::into_inner(selection.range)?;
        result.ok()?;
        if count != 1 {
            return None;
        }
        let property = unsafe { context.GetAppProperty(&GUID_PROP_INPUTSCOPE).ok()? };
        let value = unsafe { property.GetValue(cookie, &range).ok()? };
        let scope: ITfInputScope = IUnknown::try_from(&value).ok()?.cast().ok()?;
        Some(ordinary_scope(&scope))
    })();
    match classification {
        Some(true) => {
            trace!("DIY IME Stage B: blocked field exposes ordinary InputScope");
        }
        Some(false) => {
            trace!("DIY IME Stage B: blocked field exposes non-default or invalid InputScope");
        }
        None => {
            trace!("DIY IME Stage B: blocked field InputScope unavailable");
        }
    }
}

fn ordinary_scope(scope: &ITfInputScope) -> bool {
    let mut scopes = ptr::null_mut();
    let mut count = 0;
    let result = unsafe { scope.GetInputScopes(&mut scopes, &mut count) };
    let ordinary =
        result.is_ok() && count == 1 && !scopes.is_null() && unsafe { *scopes == IS_DEFAULT };
    unsafe { CoTaskMemFree(Some(scopes.cast::<c_void>())) };
    ordinary
}

pub(crate) fn is_utf16_boundary(caret: &ITfRange, cookie: u32) -> bool {
    let Ok(witness) = (unsafe { caret.Clone() }) else {
        return false;
    };
    let mut left = 0;
    let mut right = 0;
    // Read at most one UTF-16 code unit on either side, only in an ordinary field.
    if unsafe {
        witness
            .ShiftStart(cookie, -1, &mut left, ptr::null())
            .is_err()
    } || unsafe {
        witness
            .ShiftEnd(cookie, 1, &mut right, ptr::null())
            .is_err()
    } || !(-1..=0).contains(&left)
        || !(0..=1).contains(&right)
    {
        return false;
    }
    let mut text = [0; 2];
    let mut read = 0;
    if unsafe { witness.GetText(cookie, 0, &mut text, &mut read).is_err() }
        || read != (right - left) as u32
    {
        return false;
    }
    (left == 0 || !(0xd800..=0xdbff).contains(&text[0]))
        && (right == 0 || !(0xdc00..=0xdfff).contains(&text[(-left) as usize]))
}

#[cfg(test)]
mod native_tests;
