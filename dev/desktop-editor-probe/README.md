# Desktop Editor probe (Issue #305)

This independent Cargo workspace exercises Tauri 2.13.0 and WebView2 on Windows x64. It uses an empty embedded bootstrap page, a synthetic HTTP fixture on an ephemeral IPv4 loopback port, and a fresh WebView profile. It has no frontend IPC commands, Tauri capability files, or plugins.

Use Rust 1.92 or later with the Windows MSVC toolchain, Node.js 18 or later, and an installed WebView2 Evergreen Runtime. Build from this directory with the MSVC linker and Windows resource compiler available. The executable manifest requests the invoking user's privileges. The probe requires no TSF installation.

```powershell
cargo build --locked
node .\check.mjs
```

The fixture opens the window and checks that WebView2 restrictions are installed before the HTTP page loads. It checks a same-origin continuation, popup denial, off-origin navigation denial, and HTTP request interception on a different loopback port. It also checks frame request denial with the fixture server's `frame-src 'none'` and the native frame guard. In earlier runs, navigation cancellation alone did not prevent some initial HTTP requests. The fixture observes native message delivery and dedicated browser process exit. The first-load time is for a synthetic HTML page with a temporary profile.

The product launcher, React editor, and Host/Worker continue to use their existing paths. The remaining acceptance checks include the real Editor and its file dialogs, actual Job/Host/Worker recovery, tray and TSF lifecycle, Runtime absence, externally registered URI schemes, and comparable startup/size measurements.
