"""Check the shipped desktop executable when its WebView2 loader finds no runtime."""
import ctypes as c
from ctypes import wintypes as w
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

ui = c.WinDLL("user32", use_last_error=True)
ENUM_PROC = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
ui.EnumWindows.argtypes = (ENUM_PROC, w.LPARAM)
ui.EnumChildWindows.argtypes = (w.HWND, ENUM_PROC, w.LPARAM)
ui.GetWindowThreadProcessId.argtypes = (w.HWND, c.POINTER(w.DWORD))
ui.IsWindowVisible.argtypes = (w.HWND,)
ui.SendMessageTimeoutW.argtypes = (
    w.HWND, w.UINT, w.WPARAM, w.LPARAM, w.UINT, w.UINT, c.POINTER(c.c_size_t)
)
ui.SendMessageTimeoutW.restype = w.LPARAM
ui.PostMessageW.argtypes = (w.HWND, w.UINT, w.WPARAM, w.LPARAM)


def text(window):
    buffer = c.create_unicode_buffer(2048)
    result = c.c_size_t()
    if ui.SendMessageTimeoutW(
        window, 0x000D, len(buffer), c.addressof(buffer), 0x0002, 250, c.byref(result)
    ):
        return buffer.value
    return ""


def owned_dialog(pid):
    windows = []

    @ENUM_PROC
    def collect(window, _):
        owner = w.DWORD()
        ui.GetWindowThreadProcessId(window, c.byref(owner))
        if owner.value == pid and ui.IsWindowVisible(window) and text(window) == "DIY_IME2":
            windows.append(window)
        return True

    ui.EnumWindows(collect, 0)
    if windows:
        return windows[0]
    return None


def dialog_content(window):
    captions = []

    @ENUM_PROC
    def collect(control, _):
        captions.append(text(control))
        return True

    ui.EnumChildWindows(window, collect, 0)
    return "\n".join(captions)


def main():
    executable = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="diyime-runtime-unavailable-") as temporary:
        root = Path(temporary)
        profile = root / "profile"
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("WEBVIEW2_")}
        env["WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"] = temporary
        with subprocess.Popen(
            [str(executable), str(profile)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=env
        ) as child:
            try:
                child.stdin.write(b"START\n")
                child.stdin.flush()
                deadline = time.monotonic() + 15
                dialog = None
                while child.poll() is None and time.monotonic() < deadline:
                    dialog = owned_dialog(child.pid)
                    if dialog:
                        break
                    time.sleep(0.1)
                assert dialog, "runtime-unavailable dialog did not appear"
                content = dialog_content(dialog)
                assert "WebView2 Runtime" in content and "Evergreen Runtime" in content, content
                assert "https://developer.microsoft.com/microsoft-edge/webview2/#download" in content, content
                assert ui.PostMessageW(dialog, 0x0010, 0, 0), "could not close the test dialog"
                output, _ = child.communicate(timeout=10)
                assert child.returncode == 2, child.returncode
                assert output == b"", "desktop child must not announce READY"
                assert not profile.exists(), "desktop profile was created before runtime confirmation"
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=5)
    print("Packaged desktop refused unavailable WebView2 before READY and displayed installation guidance.")


if __name__ == "__main__":
    main()
