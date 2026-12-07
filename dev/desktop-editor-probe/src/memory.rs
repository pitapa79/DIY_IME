use std::mem::size_of;
use tauri::WebviewWindow;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Environment, ICoreWebView2Environment8,
};
use windows::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE},
    System::{
        ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        },
        Threading::{
            GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};
use windows_core::Interface;

fn filetime_ticks(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn counters(process: HANDLE) -> windows_core::Result<(usize, u64, u64)> {
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size,
        ..Default::default()
    };
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessMemoryInfo(
            process,
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )?;
        GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user)?;
    }
    Ok((
        counters.PrivateUsage,
        filetime_ticks(creation),
        filetime_ticks(kernel) + filetime_ticks(user),
    ))
}

fn measure(environment: ICoreWebView2Environment) -> windows_core::Result<()> {
    let mut count = 0;
    let mut missing = 0;
    let mut webview_bytes = 0;
    let mut webview_cpu = 0;
    let mut identities = Vec::new();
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
                let sample = counters(handle);
                let _ = CloseHandle(handle);
                let (bytes, created, cpu) = sample?;
                Ok::<_, windows_core::Error>((pid, bytes, created, cpu))
            })();
            match value {
                Ok((pid, bytes, created, cpu)) => {
                    webview_bytes += bytes;
                    webview_cpu += cpu;
                    identities.push(format!("{pid}/{created}"));
                }
                Err(_) => missing += 1,
            }
        }
    }
    let (desktop_bytes, _, desktop_cpu) = counters(unsafe { GetCurrentProcess() })?;
    identities.sort_unstable();
    println!(
        "tray-memory:{count}:{missing}:{webview_bytes}:{desktop_bytes}:{webview_cpu}:{desktop_cpu}:{}",
        identities.join(",")
    );
    Ok(())
}

pub fn report(window: &WebviewWindow) -> tauri::Result<()> {
    window.with_webview(|platform| {
        if let Err(error) = measure(platform.environment()) {
            println!("tray-memory-error:{error}");
        }
    })
}
