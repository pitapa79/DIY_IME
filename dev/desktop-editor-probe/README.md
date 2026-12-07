# Desktop Editor probe (Issue #305)

This independent Cargo workspace exercises Tauri 2.13.0 and WebView2 on Windows x64. It uses an empty embedded bootstrap page, a synthetic HTTP fixture on an ephemeral IPv4 loopback port, and a fresh WebView profile. It has no frontend IPC commands, Tauri capability files, or plugins.

Use Rust 1.92 or later with the Windows MSVC toolchain, Node.js 18 or later, and an installed WebView2 Evergreen Runtime. Build from this directory with the MSVC linker and Windows resource compiler available. The executable manifest requests the invoking user's privileges. The probe requires no TSF installation.

```powershell
cargo build --locked
node .\check.mjs
node .\check.mjs --crash
node .\check.mjs --invalid-runtime
```

The fixture opens the window and checks that WebView2 restrictions are installed before the HTTP page loads. It checks a same-origin continuation, popup denial, off-origin navigation denial, and HTTP request interception on a different loopback port. It also checks frame request denial with the fixture server's `frame-src 'none'` and the native frame guard. A synthetic external URI tests the rejection path without registering a handler. In earlier runs, navigation cancellation alone did not prevent some initial HTTP requests. The fixture checks native message delivery and observes the dedicated browser process after normal exit or forced termination of the test-owned desktop probe. The first-load time is for a synthetic HTML page with a temporary profile.

`--invalid-runtime` points only the child process at an empty WebView2 Runtime
folder. It checks exit code 1 and zero loopback requests. A machine with no
installed Runtime remains a separate acceptance case.

To run against the existing Windows application, download and extract the
[baseline Windows artifact](https://github.com/pitapa79/DIY_IME/actions/runs/47625440242).
Pass the extracted directory containing the original launcher and manifest:

```powershell
node .\check-bundle.mjs C:\path\to\windows-app
```

The bundle check verifies the pinned source and file digests, then starts the
existing launcher and the desktop probe with temporary data. It waits for the
Editor document's native title event and exercises refusal without consent and conversion after an
explicit fixture grant through the existing HTTP API. It checks that the
launcher and dedicated WebView process exit, then restarts on the same port and
repeats conversion with the saved grants. Add `--check-port-collision` before the
bundle path to check rejection on an occupied port. The pinned baseline
timed out waiting for the second launcher to report failure and exit.
Use `--crash-window` to terminate the first test-owned desktop process after
conversion. The check observes WebView exit and waits for the existing server to
drain after losing the page heartbeat, then restarts and checks the saved grants.
Use `--crash-launcher` to terminate the launcher with its desktop window open.
The driver checks that the HTTP listener disappears and reports whether the
independently started desktop window has exited by then. It then verifies
WebView process cleanup and restarts on the same port.
With `--owned-launcher --crash-launcher`, the desktop probe starts the
original launcher, retains its process handle and shuts down when that handle
reports exit. The driver terminates the test launcher through the retained
handle and observes the automatic desktop exit, listener refusal, WebView
cleanup, and restart. This mode leaves the distribution launcher and its
existing Windows Job in place. Add `--check-port-collision` to see whether the
probe's startup deadline reaps the stalled second launcher while the first
listener remains available.
Add `--check-owned-runtime` to set an empty Runtime override for one probe
process. It requires the probe to reject it before the launcher creates data,
then uses the normal Runtime for the rest of the run. The loader query checks
whether a compatible installation can be found with the current overrides.
It does not replace actual WebView initialization or a test on a clean PC.

Add `--measure-startup` for timing records on the fresh and reused data roots.
The records count from process launch to the listener-ready reply, the first
ready server status observed by the 200 ms poll, and the first native Editor
document title notification. Artifact verification is outside the timing
boundary. These records compare the separate and desktop-owned launcher
paths on the same Windows host. They do not include an external browser,
renderer interactivity, or a cold Windows boot.

Use `--tray` with the bundle check to exercise the opt-in Windows notification
icon. The window's close request hides it, minimizing keeps the normal taskbar
behavior, and the icon and menu can restore or exit the window. The driver
releases its trial Host connection through the existing HTTP API before hiding.
It uses the private process stdin to exercise the window callbacks, waits 70
seconds with the window hidden, and checks that the same Editor document and
saved consent still work after restoring it. The production lifecycle and
startup policy remain under review.

Add `--measure-tray-memory` to `--tray` to report private committed bytes and
CPU time over a 70-second idle interval while visible and again while hidden. The
probe uses WebView2's process list for its temporary data folder and counts
the desktop process separately. The sample excludes crash reporting and
the backend. It reports how many listed processes could not be read. WebView
CPU time is reported only if both snapshots have the same process instances
and all counters were available.
[WebView2 process information](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2environment8#getprocessinfos)
· [Windows process timing](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes)

Use `--graph-io` with the bundle check to exercise the published Editor's
file input, graph JSON textarea, Apply button and Save button. The driver uses
a synthetic file selection and compares the exported JSON with the intended
edit. A private stdin command allows one download of the fixture-named
same-origin blob to the driver's temporary export directory. The driver checks
that permission is consumed and that an unarmed save in a freshly opened
window is denied. Each window exercises its first download request. The
Windows file picker and destination selection
still need interactive verification.

Use `--editor-ui` to connect to the official dictionary graph through the
published Editor's controls. It checks that activation is disabled before
permission is granted, saves the fixture consent, and checks the displayed
conversion result. It then stages a two-node romanization graph with an IME
output and saves it with custom keys from the IME configuration dialog. The
driver reads the saved configuration and confirms its persistence after
restart. To also exercise the TSF bridge after Editor exit, build the existing
lib test with `cargo test --locked -p diy-ime2-tsf --lib --no-run` from the
repository root and set `DIY_IME_TSF_SAVED_PROFILE_PROBE` to the executable
that Cargo reports. On an interactive desktop, `cargo test --locked -p
diy-ime2-tsf --test stage_a --no-run` provides the test executable for
`DIY_IME_TSF_SAVED_PROFILE_INTERACTIVE_PROBE`. This second check exercises a
process-local TSF profile in its own test window. Both checks use a temporary
data root and require no system IME registration.
With `--editor-ui --tray`, the driver also checks the saved configuration and
runs the configured TSF bridge canary while the Editor is hidden. The driver
restores the same Editor window before testing the bridge after exit.

The remaining checks include file dialogs through the UI, automatic desktop
window closure on launcher failure, tray-triggered Host release,
TSF lifecycle,
Runtime absence, externally registered URI schemes, and comparable startup and
size measurements.

## Direct Win32 comparison

The `diy-ime-win32-probe` workspace member hosts WebView2 in a Win32 window
with the same native HTTP, frame, permission, and web message restrictions.
It has its own navigation, popup, and download denial callbacks. It reuses
the existing launcher and fixture driver in split-process mode. Run these
from the probe directory to compare the shells with the same bundle:

```powershell
cargo build --locked
cargo build --locked -p diy-ime-win32-probe
node .\check.mjs .\target\debug\diy-ime-win32-probe.exe
node .\check-bundle.mjs --measure-startup C:\path\to\windows-app .\target\debug\diy-ime-win32-probe.exe
node .\check-bundle.mjs --measure-startup C:\path\to\windows-app .\target\debug\diy-ime-desktop-editor-probe.exe
```

Both measurements use the original launcher and the same WebView2 Runtime.
Compare the native document title boundary. This Win32 shell covers the
comparison fixture. The notification area and Editor automation belong to
the Tauri probe.
[WebView2 in a Win32 window](https://learn.microsoft.com/en-us/microsoft-edge/webview2/gettingstarted/win32)
