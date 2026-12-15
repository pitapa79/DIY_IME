//! Measure the normal path without the denial injected by verify_conversion.
use super::*;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::WAIT_FAILED,
    UI::WindowsAndMessaging::{MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT},
};

const WARM: usize = 20;

pub(super) fn measure(
    context: &ITfContext,
    document: &ITfDocumentMgr,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
) -> Result<()> {
    let pump = test_message_pump(thread)?;
    let read = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let write = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READWRITE.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let expected: Vec<_> = first_kousui_candidate().encode_utf16().collect();
    let mut warm = Vec::with_capacity(WARM);
    let press = |key: u16| -> Result<()> {
        let key = WPARAM(usize::from(key));
        unsafe {
            assert!(keys.TestKeyDown(key, LPARAM(0))?.as_bool());
            assert!(keys.KeyDown(key, LPARAM(0))?.as_bool());
        }
        Ok(())
    };
    unsafe {
        context
            .cast::<ITfCompartmentMgr>()?
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
    }
    for round in 0..=WARM {
        verify_conversion_focus(thread, document, keys)?;
        assert!(candidate_list(thread, document)?.is_none());
        assert!(!has_composition(context)?);
        for key in b"KOUSUI" {
            press(u16::from(*key))?;
        }
        assert!(has_composition(context)?);
        assert!(candidate_list(thread, document)?.is_none());
        let start = Instant::now();
        press(VK_SPACE.0)?;
        let callback = start.elapsed();
        let list = loop {
            dispatch_test_messages(pump.as_ref())?;
            verify_conversion_focus(thread, document, keys)?;
            assert!(has_composition(context)?);
            if let Some(list) = candidate_list(thread, document)?
                && unsafe { list.IsShown()? }.as_bool()
            {
                break list;
            }
            if start.elapsed() >= Duration::from_secs(40) {
                return Err(windows_core::Error::new(E_FAIL, "candidate list timeout"));
            }
            // Wake for messages already queued between inspection and wait.
            // The deadline also bounds the case where no message ever arrives.
            let wait =
                unsafe { MsgWaitForMultipleObjectsEx(None, 100, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
            if wait == WAIT_FAILED {
                return Err(windows_core::Error::from_win32());
            }
        };
        let shown = start.elapsed().as_micros();
        unsafe {
            assert!(list.GetCount()? >= 3);
            assert_eq!(
                list.GetString(list.GetSelection()?)?.to_string(),
                first_kousui_candidate()
            );
            context.RequestEditSession(client, &reader, read)?.ok()?;
            assert_eq!(contents.get().1.as_slice(), expected);
            press(VK_RETURN.0)?;
            assert!(!has_composition(context)?);
            assert!(candidate_list(thread, document)?.is_none());
            context.RequestEditSession(client, &reader, read)?.ok()?;
            assert_eq!(contents.get().1.as_slice(), expected);
        }
        eprintln!(
            "stage_b_latency round={round} space_callback_us={} space_to_shown_us={shown}",
            callback.as_micros()
        );
        if round > 0 {
            warm.push(shown);
        }
        change_selection(context, client, write, Some(""), 0, 0)?;
        pump_messages(thread)?;
    }
    warm.sort_unstable();
    eprintln!(
        "stage_b_latency warm_count={WARM} median_us={} p95_us={}",
        (warm[WARM / 2 - 1] + warm[WARM / 2]) / 2,
        warm[(WARM * 95).div_ceil(100) - 1]
    );
    Ok(())
}
