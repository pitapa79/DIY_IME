use std::mem::size_of;
use tauri::WebviewWindow;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Environment, ICoreWebView2Environment8,
};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::{
        ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        },
        Threading::{GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};
use windows_core::Interface;

fn private_bytes(process: HANDLE) -> windows_core::Result<usize> {
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size,
        ..Default::default()
    };
    unsafe {
        GetProcessMemoryInfo(
            process,
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )?;
    }
    Ok(counters.PrivateUsage)
}

fn measure(environment: ICoreWebView2Environment) -> windows_core::Result<()> {
    let mut count = 0;
    let mut missing = 0;
    let mut webview_bytes = 0;
    unsafe {
        let infos = environment
            .cast::<ICoreWebView2Environment8>()?
            .GetProcessInfos()?;
        infos.Count(&mut count)?;
        for index in 0..count {
            let value = (|| {
                let mut pid = 0;
                infos.GetValueAtIndex(index)?.ProcessId(&mut pid)?;
                let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid as u32)?;
                let bytes = private_bytes(handle);
                let _ = CloseHandle(handle);
                bytes
            })();
            match value {
                Ok(bytes) => webview_bytes += bytes,
                Err(_) => missing += 1,
            }
        }
    }
    let desktop_bytes = private_bytes(unsafe { GetCurrentProcess() })?;
    println!("tray-memory:{count}:{missing}:{webview_bytes}:{desktop_bytes}");
    Ok(())
}

pub fn report(window: &WebviewWindow) -> tauri::Result<()> {
    window.with_webview(|platform| {
        if let Err(error) = measure(platform.environment()) {
            println!("tray-memory-error:{error}");
        }
    })
}
