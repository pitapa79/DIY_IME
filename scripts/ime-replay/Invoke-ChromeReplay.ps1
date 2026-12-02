[CmdletBinding()]
param(
    [switch]$Baseline,
    [switch]$Measure,
    [ValidateRange(2, 180)][int]$SelectionSeconds = 5,
    [string]$ChromePath = (Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'Google/Chrome/Application/chrome.exe')
)

$ErrorActionPreference = 'Stop'
$pollMs = 5
if (!$IsWindows -or ![Environment]::UserInteractive) {
    throw 'An unlocked, interactive Windows desktop is required.'
}
$chromePath = (Resolve-Path -LiteralPath $ChromePath).Path
$run = $null
$browser = $null
$socket = $null
$selectionHelper = $null
$script:messageId = 0

if (!('DiyImeChromeKeys' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class DiyImeChromeKeys
{
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint processId);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int capacity);
    [DllImport("user32.dll", SetLastError = true)] static extern uint SendInput(uint count, Input[] inputs, int size);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr hwnd, int command);
    [DllImport("user32.dll")] static extern bool IsIconic(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint attach, uint attachTo, bool join);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    delegate bool WindowVisitor(IntPtr hwnd, IntPtr state);
    [DllImport("user32.dll")] static extern bool EnumWindows(WindowVisitor visitor, IntPtr state);

    [StructLayout(LayoutKind.Sequential)]
    struct Input { public uint Type; public InputValue Value; }

    [StructLayout(LayoutKind.Explicit)]
    struct InputValue
    {
        [FieldOffset(0)] public MouseInput Mouse;
        [FieldOffset(0)] public KeyInput Key;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct MouseInput
    {
        public int X, Y;
        public uint Data, Flags, Time;
        public UIntPtr ExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct KeyInput
    {
        public ushort VirtualKey, Scan;
        public uint Flags, Time;
        public UIntPtr ExtraInfo;
    }

    public static bool IsTargetForeground(uint expectedPid, string token)
    {
        IntPtr hwnd = GetForegroundWindow();
        if (hwnd == IntPtr.Zero) return false;
        uint pid;
        GetWindowThreadProcessId(hwnd, out pid);
        if (pid != expectedPid) return false;
        var title = new StringBuilder(512);
        return GetWindowText(hwnd, title, title.Capacity) > 0 &&
            title.ToString().Contains(token);
    }

    // A newly started window may not receive the foreground when another
    // application holds it. Join the input of the current foreground thread
    // for the call, which lets this process move the foreground to the test
    // window it started. Only that window, found by process and title token,
    // is raised.
    public static void BringToFront(uint expectedPid, string token)
    {
        IntPtr target = IntPtr.Zero;
        EnumWindows((hwnd, state) => {
            uint pid;
            GetWindowThreadProcessId(hwnd, out pid);
            if (pid != expectedPid || !IsWindowVisible(hwnd)) return true;
            var title = new StringBuilder(512);
            if (GetWindowText(hwnd, title, title.Capacity) > 0 && title.ToString().Contains(token)) {
                target = hwnd;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        if (target == IntPtr.Zero) return;
        if (IsIconic(target)) ShowWindow(target, 9);
        uint ignored;
        uint foregroundThread = GetWindowThreadProcessId(GetForegroundWindow(), out ignored);
        uint self = GetCurrentThreadId();
        bool joined = foregroundThread != 0 && foregroundThread != self &&
            AttachThreadInput(self, foregroundThread, true);
        try {
            BringWindowToTop(target);
            SetForegroundWindow(target);
        } finally {
            if (joined) AttachThreadInput(self, foregroundThread, false);
        }
    }

    public static void Press(uint expectedPid, string token, ushort scan)
    {
        var keys = new[] { Key(scan, 0x0008), Key(scan, 0x0008 | 0x0002) };
        int size = Marshal.SizeOf(typeof(Input));
        if (!IsTargetForeground(expectedPid, token))
            throw new InvalidOperationException("The test Chrome window lost foreground focus.");
        uint inserted = SendInput((uint)keys.Length, keys, size);
        if (inserted != keys.Length)
            throw new Win32Exception(Marshal.GetLastWin32Error(), "SendInput was incomplete.");
    }

    static Input Key(ushort scan, uint flags)
    {
        return new Input { Type = 1, Value = new InputValue {
            Key = new KeyInput { Scan = scan, Flags = flags }
        }};
    }
}
'@
}

function Read-TestField {
    $script:messageId++
    $request = @{
        id = $script:messageId
        method = 'Runtime.evaluate'
        params = @{
            expression = 'window.readImeTestState()'
            returnByValue = $true
        }
    } | ConvertTo-Json -Depth 5 -Compress
    $deadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(3))
    $reply = [IO.MemoryStream]::new()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($request)
        $null = $socket.SendAsync([ArraySegment[byte]]::new($bytes), [Net.WebSockets.WebSocketMessageType]::Text, $true, $deadline.Token).GetAwaiter().GetResult()
        $buffer = [byte[]]::new(4096)
        do {
            $part = $socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $deadline.Token).GetAwaiter().GetResult()
            if ($part.MessageType -ne [Net.WebSockets.WebSocketMessageType]::Text) {
                throw 'Chrome closed the connection to the test page.'
            }
            $reply.Write($buffer, 0, $part.Count)
        } until ($part.EndOfMessage)
        $message = [Text.Encoding]::UTF8.GetString($reply.ToArray()) | ConvertFrom-Json
        if ($message.id -ne $script:messageId -or $message.error -or $message.result.exceptionDetails) {
            throw 'Chrome could not read the test field.'
        }
        $message.result.result.value
    } finally {
        $reply.Dispose()
        $deadline.Dispose()
    }
}

function Wait-TestField([scriptblock]$Accept, [string]$Description, [int]$Seconds = 30) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (![DiyImeChromeKeys]::IsTargetForeground([uint32]$browser.Id, $token)) {
            throw 'The test Chrome window is no longer in the foreground.'
        }
        $state = Read-TestField
        if (!$state.focused) { throw "The test input field lost focus. Browser state: $($state | ConvertTo-Json -Compress)" }
        if (& $Accept $state) { return $state }
        Start-Sleep -Milliseconds $pollMs
    } while ($clock.Elapsed.TotalSeconds -lt $Seconds)
    throw "Timed out waiting for $Description. Test field state: composing=$($state.composing), completed=$($state.commits)."
}

$lock = [Threading.Mutex]::new($false, 'Local\DIY-IME-Chrome-Replay')
$locked = $false
try {
    try { $locked = $lock.WaitOne(0) } catch [Threading.AbandonedMutexException] { $locked = $true }
    if (!$locked) { throw 'Another DIY_IME Chrome replay is in progress.' }
    $run = [IO.Directory]::CreateTempSubdirectory('diy-ime-chrome-')
    $token = $run.Name
    $profile = Join-Path $run.FullName 'profile'
    $page = Join-Path $run.FullName 'input.html'
    $uri = [Uri]::new($page).AbsoluteUri
    @"
<!doctype html>
<html lang="ja"><meta charset="utf-8"><title>$token</title>
<label>IME test <input id="test" type="text" inputmode="text" autocomplete="off" autofocus></label>
<script>
const field = document.getElementById('test');
let composing = false;
let preview = '';
let commits = 0;
field.addEventListener('compositionstart', () => { composing = true; });
field.addEventListener('compositionupdate', event => { preview = event.data; });
field.addEventListener('compositionend', () => { composing = false; commits++; });
field.focus();
window.readImeTestState = () => ({
  focused: document.hasFocus() && document.activeElement === field,
  value: field.value, composing, preview, commits
});
</script>
"@ | Set-Content -LiteralPath $page -Encoding utf8
    $browser = Start-Process -FilePath $chromePath -ArgumentList @(
        "--user-data-dir=`"$profile`"", '--remote-debugging-port=0',
        '--remote-debugging-address=127.0.0.1', '--no-first-run', '--no-default-browser-check',
        '--disable-background-networking', "--app=$uri"
    ) -PassThru
    $portFile = Join-Path $profile 'DevToolsActivePort'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $target = $null
    do {
        if ($browser.HasExited) { throw 'The test Chrome process exited before it was ready.' }
        if (Test-Path -LiteralPath $portFile) {
            $port = (Get-Content -LiteralPath $portFile -TotalCount 1) -as [int]
            if ($port -gt 0) {
                $pages = Invoke-RestMethod "http://127.0.0.1:$port/json/list" -TimeoutSec 2
                $target = $pages |
                    Where-Object { $_.type -eq 'page' -and $_.url -eq $uri } |
                    Select-Object -First 1
            }
        }
        if ($target -and [DiyImeChromeKeys]::IsTargetForeground([uint32]$browser.Id, $token)) { break }
        if ($target) { [DiyImeChromeKeys]::BringToFront([uint32]$browser.Id, $token) }
        Start-Sleep -Milliseconds 100
    } while ($clock.Elapsed.TotalSeconds -lt 20)
    if (!$target -or ![DiyImeChromeKeys]::IsTargetForeground([uint32]$browser.Id, $token)) {
        throw 'The isolated Chrome window did not become the foreground window.'
    }
    $debugger = [Uri]$target.webSocketDebuggerUrl
    if (!$debugger.IsLoopback -or $debugger.Port -ne $port) {
        throw 'Chrome returned a debugger endpoint outside the test instance.'
    }
    $socket = [Net.WebSockets.ClientWebSocket]::new()
    $connectDeadline = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(5))
    try {
        $null = $socket.ConnectAsync($debugger, $connectDeadline.Token).GetAwaiter().GetResult()
    } finally {
        $connectDeadline.Dispose()
    }
    if (!$Baseline) {
        # The installation keeps each build in its own version directory and
        # registers the current one.
        $installRoot = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DIY-IME-Local-Replay'
        $serverKey = 'HKLM:\Software\Classes\CLSID\{EECF857D-82EB-4C57-9592-257F6ECF62F1}\InprocServer32'
        $expectedDll = if (Test-Path -LiteralPath $serverKey) { (Get-Item -LiteralPath $serverKey).GetValue('') }
        if (!$expectedDll -or (Split-Path -Leaf $expectedDll) -ne 'diy_ime2_tsf.dll' -or
            (Split-Path -Parent (Split-Path -Parent $expectedDll)) -ne $installRoot -or
            !(Test-Path -LiteralPath $expectedDll -PathType Leaf)) {
            throw 'The fixed-build DIY_IME installation is absent. No keys were sent.'
        }
        $helperPath = Join-Path (Split-Path -Parent $expectedDll) 'ime_replay_profile.exe'
        $start = [Diagnostics.ProcessStartInfo]::new($helperPath)
        $start.ArgumentList.Add('--hold')
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $start.RedirectStandardInput = $true
        $start.RedirectStandardOutput = $true
        $start.RedirectStandardError = $true
        $selectionHelper = [Diagnostics.Process]::Start($start)
        $selected = $selectionHelper.StandardOutput.ReadLineAsync().WaitAsync([TimeSpan]::FromSeconds(8)).GetAwaiter().GetResult()
        if ($selected -cne 'ready') {
            throw 'The test input method selection failed before any keys were sent.'
        }
        $selection = [Diagnostics.Stopwatch]::StartNew()
        do {
            $browser.Refresh()
            $loaded = $browser.Modules | Where-Object { $_.FileName -eq $expectedDll } | Select-Object -First 1
            if ($loaded) { break }
            Start-Sleep -Milliseconds 200
        } while ($selection.Elapsed.TotalSeconds -lt $SelectionSeconds)
        if (!$loaded) { throw 'The test Chrome process did not load the fixed-build DIY_IME DLL. No keys were sent.' }
    }
    $null = Wait-TestField { param($state) $state.value -eq '' -and !$state.composing } 'an empty field' 3

    if ($Measure) { $responseClock = [Diagnostics.Stopwatch]::StartNew() }
    [DiyImeChromeKeys]::Press([uint32]$browser.Id, $token, 0x31)
    if ($Baseline) {
        $state = Wait-TestField { param($state) $state.value -ceq 'n' -and !$state.composing } 'direct input n' 5
        $result = [pscustomobject]@{ scenario = 'chrome-direct-n'; status = 'passed'; value = $state.value }
        if ($Measure) {
            $result | Add-Member -NotePropertyName latencyMs -NotePropertyValue @{
                nToText = [math]::Round($responseClock.Elapsed.TotalMilliseconds, 1)
            }
        }
    } else {
        $null = Wait-TestField { param($state) $state.composing -and $state.preview.Length -gt 0 } 'visible preedit text'
        if ($Measure) {
            $nMs = [math]::Round($responseClock.Elapsed.TotalMilliseconds, 1)
            $responseClock.Restart()
        }
        [DiyImeChromeKeys]::Press([uint32]$browser.Id, $token, 0x39)
        $reading = [string][char]0x3093
        $null = Wait-TestField { param($state) $state.composing -and $state.preview -ceq $reading } 'an uncommitted Japanese reading'
        if ($Measure) {
            $spaceMs = [math]::Round($responseClock.Elapsed.TotalMilliseconds, 1)
            $responseClock.Restart()
        }
        [DiyImeChromeKeys]::Press([uint32]$browser.Id, $token, 0x1C)
        $state = Wait-TestField { param($state) !$state.composing -and $state.value -ceq $reading -and $state.commits -eq 1 } 'one committed Japanese reading'
        if ($Measure) { $enterMs = [math]::Round($responseClock.Elapsed.TotalMilliseconds, 1) }
        $result = [pscustomobject]@{ scenario = 'chrome-n-space-enter'; status = 'passed'; value = $state.value; commits = $state.commits }
        if ($Measure) {
            $result | Add-Member -NotePropertyName latencyMs -NotePropertyValue ([ordered]@{
                nToPreedit = $nMs
                spaceToReading = $spaceMs
                enterToCommit = $enterMs
            })
        }
    }
} finally {
    try {
        if ($selectionHelper) {
            $selectionHelper.StandardInput.Close()
            if (!$selectionHelper.WaitForExit(8000)) { throw 'Restoring the previous IME is still in progress.' }
            if ($selectionHelper.ExitCode -ne 0) {
                throw "IME selection or restoration failed: $($selectionHelper.StandardError.ReadToEnd().Trim())"
            }
        }
    } finally {
        try {
            if ($socket) { $socket.Dispose() }
            if ($browser -and !$browser.HasExited) {
                $null = $browser.CloseMainWindow()
                if (!$browser.WaitForExit(5000)) { throw 'The test Chrome window is still open.' }
            }
            if ($run) { $run.Delete($true) }
        } finally {
            if ($locked) { $lock.ReleaseMutex() }
            $lock.Dispose()
        }
    }
}
$result
