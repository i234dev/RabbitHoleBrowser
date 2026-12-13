# Native smoke test for the x64 MSVC distribution. Headless checks do not
# exercise the delay-loaded GUI libraries in the browser process.
param([string]$Browser = (Join-Path $PSScriptRoot '..\target\release\rabbithole.exe'))

$ErrorActionPreference = 'Stop'
if (-not [Environment]::UserInteractive) {
    Write-Output 'No interactive Windows desktop. The visible-window check was skipped.'
    return
}

# A separate copy lets us identify our renderer without inspecting unrelated
# command lines. Also exercise installation paths that contain spaces.
$dir = Join-Path ([IO.Path]::GetTempPath()) ("RabbitHole test " + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $dir
$exe = Join-Path $dir 'rabbithole.exe'
$process = $null
try {
    Copy-Item -LiteralPath $Browser -Destination $exe
    $digest = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
    if ($digest -ne (Get-FileHash -LiteralPath $Browser -Algorithm SHA256).Hash) {
        throw 'The test executable differs from the release build'
    }
    $start = [Diagnostics.ProcessStartInfo]::new($exe, 'about:home')
    $start.UseShellExecute = $false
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
        $ready = $process.MainWindowHandle -ne 0 -and $process.MainWindowTitle -like 'RabbitHole *RabbitHole'
    } until ($ready -or $timer.Elapsed.TotalSeconds -ge 45)
    if (-not $ready -or -not $process.Responding) { throw 'Home window missing or unresponsive' }

    $children = @(Get-Process -Name rabbithole | Where-Object {
        $_.Id -ne $process.Id -and $_.SessionId -eq $process.SessionId -and $_.Path -eq $exe
    })
    if ($children.Count -ne 1) { throw "Expected one home renderer, got $($children.Count)" }
    if (-not $process.CloseMainWindow() -or -not $process.WaitForExit(20000)) {
        throw 'Window did not close normally'
    }
    if ($process.ExitCode -ne 0 -or -not $children[0].WaitForExit(5000)) {
        throw 'Browser or renderer failed to shut down'
    }
    if (-not $log.Wait(5000) -or $log.Result -notmatch 'renderer processes: On \(grouped by site\)' -or
        $log.Result -match 'crash|timed out|panic|DeleteAppContainerProfile failed') {
        throw 'Unexpected renderer startup or shutdown diagnostics'
    }
    Write-Output "Interactive home window and renderer opened and closed. SHA-256 $digest"
} finally {
    if ($null -ne $process) {
        if (-not $process.HasExited) {
            $process.Kill()
            $null = $process.WaitForExit(5000)
        }
        $process.Dispose()
    }
    Remove-Item -LiteralPath $dir -Recurse -Force
}
