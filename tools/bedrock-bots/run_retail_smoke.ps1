<#
.SYNOPSIS
    Local-only, opt-in manual/nightly Windows GDK retail Bedrock smoke test for BeichenMC.
    NEVER run in CI (requires an interactive Windows desktop with Minecraft for Windows installed).

.DESCRIPTION
    1. Checks Windows UWP/GDK loopback exemption (read-only) for Microsoft.MinecraftUWP_8wekyb3d8bbwe.
    2. Boots a temporary local `beichenmc.exe` on 127.0.0.1 with `[bedrock] enabled = true, transport = "both"`.
    3. By default runs in safe `-DryRun` mode (verifies startup + loopback readiness + prints the
       `minecraft://?addExternalServer=...` URI without launching the game client).
       Pass `-LaunchClient` to open the retail Windows Bedrock client directly against localhost.
    4. Captures server stdout+stderr logs for `-DurationSeconds` (default 60s) and summarizes any
       `PacketViolationWarning`, `decode failed`, or Rust `panic` lines.

.EXAMPLE
    # Safe dry-run check (default):
    powershell -ExecutionPolicy Bypass -File tools/bedrock-bots/run_retail_smoke.ps1 -ServerBin E:\cargo-target-bedrock-264\debug\beichenmc.exe -DurationSeconds 10

.EXAMPLE
    # Interactive retail launch on local Windows desktop:
    powershell -ExecutionPolicy Bypass -File tools/bedrock-bots/run_retail_smoke.ps1 -ServerBin E:\cargo-target-bedrock-264\debug\beichenmc.exe -LaunchClient -DurationSeconds 60
#>
[CmdletBinding()]
param(
    [string]$ServerBin = "",
    [string]$DataDir = "",
    [int]$JavaPort = 25585,
    [int]$BedrockPort = 19132,
    [int]$DurationSeconds = 60,
    [string]$ServerName = "BeichenMC Local Smoke",
    [switch]$LaunchClient,
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Default to safe DryRun unless -LaunchClient was explicitly requested.
$effectiveDryRun = $true
if ($LaunchClient.IsPresent -and -not $DryRun.IsPresent) {
    $effectiveDryRun = $false
}

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = (Resolve-Path (Join-Path $scriptDir "..\..")).Path

if ([string]::IsNullOrWhiteSpace($ServerBin)) {
    $candidates = @(
        (Join-Path $repoRoot "target\debug\beichenmc.exe"),
        (Join-Path $repoRoot "target\release\beichenmc.exe"),
        "E:\cargo-target-bedrock-264\debug\beichenmc.exe",
        "F:\cargo-target\debug\beichenmc.exe"
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) {
            $ServerBin = $c
            break
        }
    }
}
if ([string]::IsNullOrWhiteSpace($ServerBin) -or -not (Test-Path $ServerBin)) {
    Write-Error "beichenmc.exe not found (pass -ServerBin <path>)."
    exit 1
}

if ([string]::IsNullOrWhiteSpace($DataDir)) {
    $DataDir = Join-Path $repoRoot "vanilla-data"
}

Write-Host "=== BeichenMC Local Windows GDK Retail Smoke Check (LOCAL-ONLY, NEVER CI) ===" -ForegroundColor Cyan
Write-Host "Server binary : $ServerBin"
Write-Host "Data dir      : $DataDir"
Write-Host "Bedrock bind  : 127.0.0.1:$BedrockPort (transport = both)"
Write-Host "Mode          : $(if ($effectiveDryRun) { 'DRY-RUN (safe check, client not launched)' } else { 'LAUNCH CLIENT (-LaunchClient)' })"
Write-Host "Capture window: ${DurationSeconds}s"
Write-Host ""

# 1. Read-only CheckNetIsolation loopback exemption check for Minecraft for Windows.
$pkgFamily = "Microsoft.MinecraftUWP_8wekyb3d8bbwe"
Write-Host "[1/4] Checking Windows loopback exemption ($pkgFamily)..." -ForegroundColor Yellow
try {
    $isoOut = & CheckNetIsolation LoopbackExempt -s "-n=$pkgFamily" 2>&1 | Out-String
    if ($isoOut -match [regex]::Escape($pkgFamily) -or $isoOut -match "minecraft") {
        Write-Host "  OK: Loopback exemption appears present for $pkgFamily." -ForegroundColor Green
    } else {
        Write-Host "  WARNING: Loopback exemption may be missing for $pkgFamily." -ForegroundColor Yellow
        Write-Host "  To enable local loopback connections in an elevated (Administrator) PowerShell:" -ForegroundColor DarkYellow
        Write-Host "    CheckNetIsolation LoopbackExempt -a -n=$pkgFamily" -ForegroundColor DarkYellow
    }
} catch {
    Write-Host "  INFO: Could not query CheckNetIsolation ($($_.Exception.Message))." -ForegroundColor Yellow
    Write-Host "  If retail Minecraft cannot reach 127.0.0.1, run as Administrator:" -ForegroundColor DarkYellow
    Write-Host "    CheckNetIsolation LoopbackExempt -a -n=$pkgFamily" -ForegroundColor DarkYellow
}

# 2. Prepare temporary isolated server directory.
$workDir = Join-Path ([System.IO.Path]::GetTempPath()) ("beichen-retail-smoke-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $workDir -Force | Out-Null
$stdoutLog = Join-Path $workDir "server-stdout.log"
$stderrLog = Join-Path $workDir "server-stderr.log"

$profilesDir = (Join-Path $repoRoot "profiles") -replace "\\", "/"
Set-Content -Path (Join-Path $workDir "eula.txt") -Value "eula=true" -Encoding ASCII
Set-Content -Path (Join-Path $workDir "server.properties") -Value @"
server-ip=127.0.0.1
server-port=$JavaPort
online-mode=false
enable-rcon=false
motd=$ServerName
spawn-protection=0
view-distance=6
pvp=true
"@ -Encoding ASCII

$configPath = Join-Path $workDir "server.toml"
Set-Content -Path $configPath -Value @"
profile = "vanilla"
profiles_dir = "$profilesDir"

[bedrock]
enabled = true
bind = "127.0.0.1:$BedrockPort"
transport = "both"
auth_type = "offline"
motd_line1 = "$ServerName"
motd_line2 = "Local GDK Smoke"
"@ -Encoding ASCII

$proc = $null
try {
    Write-Host "[2/4] Starting beichenmc.exe on 127.0.0.1:$BedrockPort..." -ForegroundColor Yellow
    $psiArgs = @($configPath, "--data-dir", $DataDir)
    $proc = Start-Process -FilePath $ServerBin -ArgumentList $psiArgs -WorkingDirectory $workDir -RedirectStandardOutput $stdoutLog -RedirectStandardError $stderrLog -PassThru -NoNewWindow

    # Wait up to 20s for NetherNet HTTP /status endpoint to respond on loopback.
    $ready = $false
    for ($i = 0; $i -lt 40; $i++) {
        Start-Sleep -Milliseconds 500
        if ($proc.HasExited) {
            break
        }
        try {
            $resp = Invoke-WebRequest -Uri "http://127.0.0.1:$BedrockPort/status" -TimeoutSec 2 -UseBasicParsing
            if ($resp.StatusCode -eq 200) {
                $ready = $true
                Write-Host "  OK: NetherNet /status responded HTTP 200." -ForegroundColor Green
                break
            }
        } catch {
            # keep polling until ready
        }
    }

    if (-not $ready) {
        Write-Warning "beichenmc.exe did not become ready on http://127.0.0.1:$BedrockPort/status within 20s (exited=$($proc.HasExited))."
    }

    # 3. Print or launch deep link URI.
    $encodedName = [System.Uri]::EscapeDataString($ServerName)
    $uri = "minecraft://?addExternalServer=$encodedName|127.0.0.1:$BedrockPort"
    Write-Host "[3/4] Retail deep link URI: $uri" -ForegroundColor Yellow
    if ($effectiveDryRun) {
        Write-Host "  DRY-RUN: Client not launched. Pass -LaunchClient to invoke retail Minecraft." -ForegroundColor Cyan
        $waitSec = [Math]::Min($DurationSeconds, 5)
        if ($DurationSeconds -gt 5) {
            Write-Host "  DRY-RUN: Capturing server logs for ${waitSec}s (use -LaunchClient for full ${DurationSeconds}s interactive session)..."
        }
        Start-Sleep -Seconds $waitSec
    } else {
        Write-Host "  Launching retail Minecraft via URI handler..." -ForegroundColor Green
        Start-Process $uri
        Write-Host "  Capturing server logs for ${DurationSeconds}s (connect and test in-game now)..." -ForegroundColor Cyan
        Start-Sleep -Seconds $DurationSeconds
    }
} finally {
    if ($null -ne $proc -and -not $proc.HasExited) {
        Write-Host "Stopping temporary beichenmc.exe (PID=$($proc.Id))..."
        try {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            $proc.WaitForExit(5000) | Out-Null
        } catch {
            # ignore stop errors
        }
    }
}

# 4. Summarize server logs for protocol/runtime errors.
Write-Host "[4/4] Analyzing captured server logs..." -ForegroundColor Yellow
$allLines = @()
if (Test-Path $stdoutLog) { $allLines += Get-Content -Path $stdoutLog }
if (Test-Path $stderrLog) { $allLines += Get-Content -Path $stderrLog }

$violations = @($allLines | Where-Object { $_ -match "PacketViolationWarning" })
$decodeFails = @($allLines | Where-Object { $_ -match "decode failed" })
$panics = @($allLines | Where-Object { $_ -match "panicked at|RUST_BACKTRACE|thread '[^']+' panicked" })

Write-Host ""
Write-Host "=== Retail Smoke Summary ===" -ForegroundColor Cyan
Write-Host "Total log lines        : $($allLines.Count)"
Write-Host "PacketViolationWarning : $($violations.Count)"
Write-Host "decode failed          : $($decodeFails.Count)"
Write-Host "Rust panics            : $($panics.Count)"

if ($violations.Count -gt 0) {
    Write-Host "`n--- PacketViolationWarning samples ---" -ForegroundColor Red
    $violations | Select-Object -First 10 | ForEach-Object { Write-Host $_ }
}
if ($decodeFails.Count -gt 0) {
    Write-Host "`n--- decode failed samples ---" -ForegroundColor Red
    $decodeFails | Select-Object -First 10 | ForEach-Object { Write-Host $_ }
}
if ($panics.Count -gt 0) {
    Write-Host "`n--- panic samples ---" -ForegroundColor Red
    $panics | Select-Object -First 10 | ForEach-Object { Write-Host $_ }
}

try {
    Remove-Item -Path $workDir -Recurse -Force -ErrorAction SilentlyContinue
} catch {
    # best-effort cleanup
}

if ($violations.Count -gt 0 -or $decodeFails.Count -gt 0 -or $panics.Count -gt 0) {
    Write-Error "Retail smoke log gate failed."
    exit 1
}

Write-Host "`nPASS: Retail smoke check completed cleanly (0 PacketViolationWarning, 0 decode failed, 0 panics)." -ForegroundColor Green
exit 0
