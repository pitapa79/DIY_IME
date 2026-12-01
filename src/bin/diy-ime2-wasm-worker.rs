//! Isolated stdin-only Wasm worker.
use std::io::Write;

/// The exit code reports the failure. The message is best effort: a Parent
/// that has already stopped reading stderr must not turn it into a panic (#250).
fn report(message: std::fmt::Arguments) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

fn main() {
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Err(error) = diy_ime2_core::isolated_worker::runtime::run_worker() {
        report(format_args!("wasm-worker: {error}"));
        std::process::exit(1);
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        report(format_args!("wasm-worker requires x64 Windows"));
        std::process::exit(1);
    }
}
