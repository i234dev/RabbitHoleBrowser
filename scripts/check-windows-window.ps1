# Native smoke test for the x64 MSVC distribution. Headless checks do not
# exercise the delay-loaded GUI libraries in the browser process.
param([string]$Browser = (Join-Path $PSScriptRoot '..\target\release\rabbithole.exe'))

$ErrorActionPreference = 'Stop'
$interactive = [Environment]::UserInteractive
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
$admin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
Write-Output "PowerShell $($PSVersionTable.PSVersion), 64-bit=$([Environment]::Is64BitProcess), elevated=$admin, interactive=$interactive"
# MainWindowHandle only discovers visible windows. An SSH or service session
# can create a real GUI window on a noninteractive desktop. In that case,
# enumerate just this browser's threads and check the title after page load.
if (-not $interactive -and -not ('RabbitHoleHomeWindow' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;

public static class RabbitHoleHomeWindow {
    private delegate bool Visitor(IntPtr w, IntPtr context);
    [DllImport("user32.dll")] private static extern bool EnumThreadWindows(uint tid, Visitor callback, IntPtr context);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr w, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowText(IntPtr w, StringBuilder title, int size);
    [DllImport("user32.dll")] private static extern bool IsHungAppWindow(IntPtr w);
    [DllImport("user32.dll")] private static extern bool PostMessage(IntPtr w, uint msg, IntPtr wp, IntPtr lp);

    private static bool OwnedBy(IntPtr w, int pid) {
        uint owner;
        return GetWindowThreadProcessId(w, out owner) != 0 && owner == pid;
    }

    public static IntPtr Find(Process browser) {
        IntPtr found = IntPtr.Zero;
        foreach (ProcessThread thread in browser.Threads) {
            EnumThreadWindows((uint)thread.Id, delegate(IntPtr w, IntPtr context) {
                if (!OwnedBy(w, browser.Id)) return true;
                var title = new StringBuilder(128);
                GetWindowText(w, title, title.Capacity);
                if (title.ToString() != "RabbitHole \u2014 RabbitHole" || IsHungAppWindow(w)) return true;
                found = w;
                return false;
            }, IntPtr.Zero);
            if (found != IntPtr.Zero) break;
        }
        return found;
    }

    public static bool Close(IntPtr w, int pid) {
        const uint WM_CLOSE = 0x0010;
        return OwnedBy(w, pid) && PostMessage(w, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
    }
}
'@
}

# A separate copy lets us identify our renderer without inspecting unrelated
# command lines. Also exercise installation paths that contain spaces.
$dir = Join-Path ([IO.Path]::GetTempPath()) ("RabbitHole test " + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $dir
$exe = Join-Path $dir 'rabbithole.exe'
$process = $null
$children = @()
try {
    Copy-Item -LiteralPath $Browser -Destination $exe
    $digest = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
    if ($digest -ne (Get-FileHash -LiteralPath $Browser -Algorithm SHA256).Hash) {
        throw 'The test executable differs from the release build'
    }
    $start = [Diagnostics.ProcessStartInfo]::new($exe, 'about:home')
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.WorkingDirectory = $dir
    $start.RedirectStandardError = $true
    $start.EnvironmentVariables['RABBITHOLE_PROFILE'] = Join-Path $dir 'new profile'
    $start.EnvironmentVariables['RH_HOST_RESOLVER_RULES'] = 'MAP * 0.0.0.0'
    foreach ($key in 'RH_MULTIPROCESS', 'RH_PROCESS_MODEL', 'RH_H264_LAB') {
        $start.EnvironmentVariables.Remove($key)
    }
    $process = [Diagnostics.Process]::Start($start)
    $log = $process.StandardError.ReadToEndAsync()
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        Start-Sleep -Milliseconds 200
        $process.Refresh()
        if ($process.HasExited) { throw "Window exited during startup ($($process.ExitCode))" }
        if ($interactive) {
            $ready = $process.MainWindowHandle -ne 0 -and $process.MainWindowTitle -eq "RabbitHole $([char]0x2014) RabbitHole" -and $process.Responding
        } else {
            $window = [RabbitHoleHomeWindow]::Find($process)
            $ready = $window -ne [IntPtr]::Zero
        }
    } until ($ready -or $timer.Elapsed.TotalSeconds -ge 45)
    if (-not $ready) { throw 'Home window missing or unresponsive' }

    $children = @(Get-Process -Name rabbithole | Where-Object {
        $_.Id -ne $process.Id -and $_.SessionId -eq $process.SessionId -and $_.Path -eq $exe
    })
    if ($children.Count -ne 1) { throw "Expected one home renderer, got $($children.Count)" }
    $null = $children[0].Handle
    $closing = if ($interactive) { $process.CloseMainWindow() } else { [RabbitHoleHomeWindow]::Close($window, $process.Id) }
    if (-not $closing -or -not $process.WaitForExit(20000)) {
        throw 'Window did not close normally'
    }
    if (-not $children[0].WaitForExit(5000)) {
        throw 'Renderer still running after browser shutdown'
    }
    if ($process.ExitCode -ne 0 -or $children[0].ExitCode -ne 0) {
        throw "Unexpected exit code for browser ($($process.ExitCode)) or renderer ($($children[0].ExitCode))"
    }
    if (-not $log.Wait(5000) -or $log.Result -notmatch 'renderer processes: On \(grouped by site\)' -or
        $log.Result -match 'crash|timed out|did not confirm termination|panic|DeleteAppContainerProfile failed') {
        throw 'Unexpected renderer startup or shutdown diagnostics'
    }
    Write-Output "Native home window and renderer opened and closed. Visible window verified=$interactive. SHA-256 $digest"
} finally {
    if ($null -ne $process) {
        if (-not $process.HasExited) {
            $process.Kill()
            $null = $process.WaitForExit(5000)
        }
        $process.Dispose()
    }
    foreach ($child in $children) { $child.Dispose() }
    Remove-Item -LiteralPath $dir -Recurse -Force
}
