#Requires -Version 7.0
# Windows launcher role, EULA (D5-EULA-01), and supervision (D5-SUP-POLICY-01) tests.
# Uses real Win32 child executables (compiled with csc.exe) and real 127.0.0.1 TCP listeners.
param(
    [string]$LauncherDir = (Join-Path (Split-Path -Parent $PSScriptRoot) 'deploy\release'),
    [switch]$AllowSymlinkSkip
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not $IsWindows) {
    throw 'tools/windows_roles_test.ps1 requires Windows (PowerShell 7+)'
}

function Assert-True {
    param(
        [bool]$Condition,
        [string]$Message
    )
    if (-not $Condition) {
        throw "FAIL: $Message"
    }
}

function Assert-Equal {
    param(
        $Actual,
        $Expected,
        [string]$Message
    )
    if ($Actual -ne $Expected) {
        throw "FAIL: $Message (expected=$Expected, actual=$Actual)"
    }
}

function Get-FreeLoopbackPort {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try {
        return ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    } finally {
        $listener.Stop()
    }
}

function Test-TcpPortOpen {
    param([int]$Port, [int]$TimeoutMs = 200)
    $client = [System.Net.Sockets.TcpClient]::new()
    try {
        $task = $client.ConnectAsync([System.Net.IPAddress]::Loopback, $Port)
        if (-not $task.Wait($TimeoutMs)) {
            return $false
        }
        return $client.Connected
    } catch {
        return $false
    } finally {
        $client.Dispose()
    }
}

function Wait-TcpPortOpen {
    param([int]$Port, [int]$TimeoutSeconds = 15)
    $deadline = [datetime]::UtcNow.AddSeconds($TimeoutSeconds)
    while ([datetime]::UtcNow -lt $deadline) {
        if (Test-TcpPortOpen -Port $Port -TimeoutMs 150) {
            return $true
        }
        Start-Sleep -Milliseconds 100
    }
    return $false
}

function Wait-TcpPortClosed {
    param([int]$Port, [int]$TimeoutSeconds = 10)
    $deadline = [datetime]::UtcNow.AddSeconds($TimeoutSeconds)
    while ([datetime]::UtcNow -lt $deadline) {
        if (-not (Test-TcpPortOpen -Port $Port -TimeoutMs 150)) {
            return $true
        }
        Start-Sleep -Milliseconds 100
    }
    return $false
}

function Wait-ProcessGone {
    param([int]$TargetPid, [int]$TimeoutSeconds = 10)
    $deadline = [datetime]::UtcNow.AddSeconds($TimeoutSeconds)
    while ([datetime]::UtcNow -lt $deadline) {
        try {
            $p = [System.Diagnostics.Process]::GetProcessById($TargetPid)
            if ($p.HasExited) { return $true }
        } catch [System.ArgumentException] {
            return $true
        }
        Start-Sleep -Milliseconds 100
    }
    return $false
}

function Stop-ProcessTreeSafe {
    param([System.Diagnostics.Process]$Proc)
    if ($null -eq $Proc) { return }
    try {
        if (-not $Proc.HasExited) {
            $Proc.Kill($true)
            [void]$Proc.WaitForExit(5000)
        }
    } catch { }
}

function Find-CscCompiler {
    $candidates = @(
        (Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'),
        (Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\csc.exe')
    )
    foreach ($c in $candidates) {
        if (Test-Path -LiteralPath $c -PathType Leaf) {
            return $c
        }
    }
    $cmd = Get-Command csc.exe -ErrorAction SilentlyContinue
    if ($null -ne $cmd) { return $cmd.Source }
    throw 'FAIL: csc.exe (.NET Framework compiler) not found'
}

function New-OwnerOnlySecret {
    param([string]$Path)
    $bytes = New-Object byte[] 24
    [System.Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
    $hex = ([System.BitConverter]::ToString($bytes)).Replace('-', '').ToLowerInvariant()
    [System.IO.File]::WriteAllText($Path, $hex, [System.Text.UTF8Encoding]::new($false))
    $userSid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl = [System.Security.AccessControl.FileSecurity]::new()
    $acl.SetAccessRuleProtection($true, $false)
    $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        $userSid,
        [System.Security.AccessControl.FileSystemRights]::FullControl,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    $acl.AddAccessRule($rule)
    $fi = [System.IO.FileInfo]::new($Path)
    [System.IO.FileSystemAclExtensions]::SetAccessControl($fi, $acl)
}

function Invoke-Launcher {
    param(
        [string]$LauncherPath,
        [string]$WorkDir,
        [string[]]$Arguments,
        [hashtable]$ExtraEnv = $null
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $LauncherPath
    $psi.UseShellExecute = $false
    $psi.WorkingDirectory = $WorkDir
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($a in $Arguments) {
        [void]$psi.ArgumentList.Add($a)
    }
    if ($null -ne $ExtraEnv) {
        foreach ($kv in $ExtraEnv.GetEnumerator()) {
            $psi.Environment[$kv.Key] = [string]$kv.Value
        }
    }
    $proc = [System.Diagnostics.Process]::Start($psi)
    try {
        $stdout = $proc.StandardOutput.ReadToEnd()
        $stderr = $proc.StandardError.ReadToEnd()
        $proc.WaitForExit()
        return @{
            ExitCode = $proc.ExitCode
            Stdout   = $stdout
            Stderr   = $stderr
        }
    } finally {
        $proc.Dispose()
    }
}

function Start-LauncherBackground {
    param(
        [string]$LauncherPath,
        [string]$WorkDir,
        [string[]]$Arguments,
        [hashtable]$ExtraEnv = $null
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $LauncherPath
    $psi.UseShellExecute = $false
    $psi.WorkingDirectory = $WorkDir
    $psi.RedirectStandardOutput = $false
    $psi.RedirectStandardError = $false
    foreach ($a in $Arguments) {
        [void]$psi.ArgumentList.Add($a)
    }
    if ($null -ne $ExtraEnv) {
        foreach ($kv in $ExtraEnv.GetEnumerator()) {
            $psi.Environment[$kv.Key] = [string]$kv.Value
        }
    }
    return [System.Diagnostics.Process]::Start($psi)
}

function Write-ProxyToml {
    param(
        [string]$Path,
        [int]$Port,
        [int]$BackendPort,
        [string]$SecretFile
    )
    $escSecret = $SecretFile.Replace('\', '\\')
    @"
bind = "127.0.0.1:$Port"
motd = "WinRoleTest"
show-max-players = 10
online-mode = true
force-key-authentication = false
player-info-forwarding-mode = "modern"
forwarding-secret-file = "$escSecret"

[servers]
standalone = "127.0.0.1:$BackendPort"
try = ["standalone"]
"@ | Set-Content -LiteralPath $Path -Encoding utf8NoBOM
}

function New-EulaSymlinkOrSkip {
    param(
        [string]$LinkPath,
        [string]$TargetPath
    )
    try {
        New-Item -ItemType SymbolicLink -Path $LinkPath -Target $TargetPath -Force | Out-Null
        return $true
    } catch {
        if ($AllowSymlinkSkip) {
            Write-Host "SKIP: symlink creation denied by OS policy ($LinkPath)"
            return $false
        }
        throw "FAIL: unable to create symlink $LinkPath -> $TargetPath ($($_.Exception.Message))"
    }
}

$LauncherDir = [System.IO.Path]::GetFullPath($LauncherDir)
$srcCmd = Join-Path $LauncherDir 'beichenmc.cmd'
$srcPs1 = Join-Path $LauncherDir 'beichenmc.ps1'
Assert-True (Test-Path -LiteralPath $srcCmd -PathType Leaf) "missing $srcCmd"
Assert-True (Test-Path -LiteralPath $srcPs1 -PathType Leaf) "missing $srcPs1"

$baseTemp = if (-not [string]::IsNullOrWhiteSpace($env:RUNNER_TEMP)) { $env:RUNNER_TEMP } else { [System.IO.Path]::GetTempPath() }
$root = Join-Path $baseTemp ('beichenmc-win-roles-' + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $root -Force | Out-Null

$activeProcs = [System.Collections.Generic.List[System.Diagnostics.Process]]::new()

try {
    $binDir = Join-Path $root 'bin'
    $callerDir = Join-Path $root 'caller'
    New-Item -ItemType Directory -Path $binDir, $callerDir -Force | Out-Null
    Copy-Item -LiteralPath $srcCmd -Destination (Join-Path $binDir 'beichenmc.cmd')
    Copy-Item -LiteralPath $srcPs1 -Destination (Join-Path $binDir 'beichenmc.ps1')
    $launcher = Join-Path $binDir 'beichenmc.cmd'

    # Compile minimal native Win32/CLR stub executables for xbeichen.exe and xbeichen_proxy.exe.
    $csc = Find-CscCompiler
    $stubSource = @'
using System;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Threading;

class StubApp
{
    static int Main(string[] args)
    {
        string role = Environment.GetEnvironmentVariable("BEICHEN_TEST_ROLE");
        if (string.IsNullOrEmpty(role))
        {
            string exeName = Path.GetFileNameWithoutExtension(Process.GetCurrentProcess().MainModule.FileName).ToLowerInvariant();
            role = exeName.Contains("proxy") ? "proxy" : (exeName.Contains("xbeichen") ? "backend" : "unknown");
        }
        string logFile = Environment.GetEnvironmentVariable("BEICHEN_TEST_LOG");
        int pid = Process.GetCurrentProcess().Id;
        if (!string.IsNullOrEmpty(logFile))
        {
            File.AppendAllText(logFile, role + ":" + pid + ":" + string.Join(" ", args) + Environment.NewLine);
        }

        bool isHelp = false;
        bool isCheckConfig = false;
        bool isGenConfig = false;
        int port = 0;

        for (int i = 0; i < args.Length; i++)
        {
            string a = args[i];
            if (a == "-h" || a == "--help") isHelp = true;
            else if (a == "--check-config") isCheckConfig = true;
            else if (a == "--generate-config") isGenConfig = true;
            else if (a == "--port" && i + 1 < args.Length) { int.TryParse(args[i + 1], out port); i++; }
        }

        if (isHelp)
        {
            Console.WriteLine("stub-help:" + role);
            return 0;
        }
        if (isGenConfig)
        {
            return 0;
        }
        if (isCheckConfig)
        {
            Console.WriteLine("Config OK: stub");
            return 0;
        }

        string pidFile = Environment.GetEnvironmentVariable(
            role == "backend" ? "BEICHEN_TEST_BACKEND_PID_FILE" : "BEICHEN_TEST_PROXY_PID_FILE");
        if (!string.IsNullOrEmpty(pidFile))
        {
            File.AppendAllText(pidFile, pid.ToString() + Environment.NewLine);
        }

        int listenPort = port;
        if (listenPort == 0 && role == "proxy")
        {
            string envBind = Environment.GetEnvironmentVariable("BEICHEN_STANDALONE_BIND") ?? "";
            int colon = envBind.LastIndexOf(':');
            if (colon >= 0) int.TryParse(envBind.Substring(colon + 1), out listenPort);
        }

        if (listenPort <= 0)
        {
            return 0;
        }

        string exitZeroFile = Environment.GetEnvironmentVariable(
            role == "backend" ? "BEICHEN_TEST_BACKEND_EXIT0_FILE" : "BEICHEN_TEST_PROXY_EXIT0_FILE");
        TcpListener listener = new TcpListener(IPAddress.Loopback, listenPort);
        listener.Start();
        try
        {
            while (true)
            {
                if (!string.IsNullOrEmpty(exitZeroFile) && File.Exists(exitZeroFile))
                {
                    return 0;
                }
                Thread.Sleep(50);
            }
        }
        finally
        {
            try { listener.Stop(); } catch { }
        }
    }
}
'@
    $stubCs = Join-Path $root 'stub.cs'
    [System.IO.File]::WriteAllText($stubCs, $stubSource, [System.Text.UTF8Encoding]::new($false))
    $backendStub = Join-Path $binDir 'xbeichen.exe'
    $proxyStub = Join-Path $binDir 'xbeichen_proxy.exe'
    & $csc /nologo /target:exe /out:$backendStub $stubCs
    Assert-Equal $LASTEXITCODE 0 'csc backend stub compilation failed'
    Copy-Item -LiteralPath $backendStub -Destination $proxyStub

    $acceptedTarget = Join-Path $root 'accepted-eula.txt'
    [System.IO.File]::WriteAllText($acceptedTarget, "eula=true`n", [System.Text.UTF8Encoding]::new($false))
    $invocationLog = Join-Path $root 'invocations.log'

    # --- 1. D5-EULA-01: Split --proxy --check-config ---
    Write-Host 'Checking D5-EULA-01 split --proxy --check-config...'
    $pxHelp = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--proxy', '--help') -ExtraEnv @{ BEICHEN_TEST_ROLE = 'proxy' }
    Assert-Equal $pxHelp.ExitCode 0 'split --proxy --help should succeed without eula.txt'
    Assert-True ($pxHelp.Stdout -match 'stub-help:proxy') 'split --proxy --help output mismatch'

    $pxMissingDir = Join-Path $root 'px-missing'
    New-Item -ItemType Directory -Path $pxMissingDir -Force | Out-Null
    $pxMissingCfg = Join-Path $pxMissingDir 'proxy.toml'
    $pxMissingSecret = Join-Path $pxMissingDir 'forwarding.secret'
    New-OwnerOnlySecret -Path $pxMissingSecret
    Write-ProxyToml -Path $pxMissingCfg -Port 25565 -BackendPort 25566 -SecretFile $pxMissingSecret

    $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--proxy', '--config', $pxMissingCfg, '--check-config') -ExtraEnv @{ BEICHEN_TEST_ROLE = 'proxy'; BEICHEN_TEST_LOG = $invocationLog }
    Assert-Equal $r.ExitCode 2 'split --proxy --check-config must refuse missing eula.txt with exit 2'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $pxMissingDir 'eula.txt'))) 'split --proxy --check-config must not create eula.txt in config dir'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $callerDir 'eula.txt'))) 'split --proxy --check-config must not create eula.txt in caller dir'
    Assert-True (-not (Test-Path -LiteralPath $invocationLog)) 'split --proxy --check-config must not invoke proxy binary when eula.txt is missing'

    $pxFalseDir = Join-Path $root 'px-false'
    New-Item -ItemType Directory -Path $pxFalseDir -Force | Out-Null
    $pxFalseCfg = Join-Path $pxFalseDir 'proxy.toml'
    $pxFalseSecret = Join-Path $pxFalseDir 'forwarding.secret'
    New-OwnerOnlySecret -Path $pxFalseSecret
    Write-ProxyToml -Path $pxFalseCfg -Port 25565 -BackendPort 25566 -SecretFile $pxFalseSecret
    $pxFalseEula = Join-Path $pxFalseDir 'eula.txt'
    $falseContent = "# operator file`neula=false`n"
    [System.IO.File]::WriteAllText($pxFalseEula, $falseContent, [System.Text.UTF8Encoding]::new($false))

    $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--proxy', '--config', $pxFalseCfg, '--check-config') -ExtraEnv @{ BEICHEN_TEST_ROLE = 'proxy'; BEICHEN_TEST_LOG = $invocationLog }
    Assert-Equal $r.ExitCode 2 'split --proxy --check-config must refuse eula=false with exit 2'
    Assert-Equal ([System.IO.File]::ReadAllText($pxFalseEula)) $falseContent 'split --proxy --check-config must not rewrite operator eula.txt'
    Assert-True (-not (Test-Path -LiteralPath $invocationLog)) 'split --proxy --check-config must not invoke proxy binary when eula=false'

    $pxLinkDir = Join-Path $root 'px-symlink'
    New-Item -ItemType Directory -Path $pxLinkDir -Force | Out-Null
    $pxLinkCfg = Join-Path $pxLinkDir 'proxy.toml'
    $pxLinkSecret = Join-Path $pxLinkDir 'forwarding.secret'
    New-OwnerOnlySecret -Path $pxLinkSecret
    Write-ProxyToml -Path $pxLinkCfg -Port 25565 -BackendPort 25566 -SecretFile $pxLinkSecret
    if (New-EulaSymlinkOrSkip -LinkPath (Join-Path $pxLinkDir 'eula.txt') -TargetPath $acceptedTarget) {
        $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--proxy', '--config', $pxLinkCfg, '--check-config') -ExtraEnv @{ BEICHEN_TEST_ROLE = 'proxy'; BEICHEN_TEST_LOG = $invocationLog }
        Assert-Equal $r.ExitCode 2 'split --proxy --check-config must refuse symlink eula.txt with exit 2'
        Assert-True (-not (Test-Path -LiteralPath $invocationLog)) 'split --proxy --check-config must not invoke proxy binary for symlink eula.txt'
    }

    # Explicit consent preserves operation without creating eula.txt.
    $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--proxy', '--config', $pxMissingCfg, '--check-config', '--accept-eula') -ExtraEnv @{ BEICHEN_TEST_ROLE = 'proxy'; BEICHEN_TEST_LOG = $invocationLog }
    Assert-Equal $r.ExitCode 0 'split --proxy --check-config --accept-eula must succeed'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $pxMissingDir 'eula.txt'))) '--accept-eula must not write eula.txt'

    $pxTrueDir = Join-Path $root 'px-true'
    New-Item -ItemType Directory -Path $pxTrueDir -Force | Out-Null
    $pxTrueCfg = Join-Path $pxTrueDir 'proxy.toml'
    $pxTrueSecret = Join-Path $pxTrueDir 'forwarding.secret'
    New-OwnerOnlySecret -Path $pxTrueSecret
    Write-ProxyToml -Path $pxTrueCfg -Port 25565 -BackendPort 25566 -SecretFile $pxTrueSecret
    [System.IO.File]::WriteAllText((Join-Path $pxTrueDir 'eula.txt'), "eula=true`n", [System.Text.UTF8Encoding]::new($false))
    $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--proxy', '--config', $pxTrueCfg, '--check-config') -ExtraEnv @{ BEICHEN_TEST_ROLE = 'proxy' }
    Assert-Equal $r.ExitCode 0 'split --proxy --check-config with regular eula=true must succeed'

    # --- 2. D5-EULA-01: Split --backend ---
    Write-Host 'Checking D5-EULA-01 split --backend...'
    if (Test-Path -LiteralPath $invocationLog) { Remove-Item -LiteralPath $invocationLog -Force }

    $beHelp = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--backend', '--help') -ExtraEnv @{ BEICHEN_TEST_ROLE = 'backend' }
    Assert-Equal $beHelp.ExitCode 0 'split --backend --help should succeed without eula.txt'
    Assert-True ($beHelp.Stdout -match 'stub-help:backend') 'split --backend --help output mismatch'

    $beGenDir = Join-Path $root 'be-gen'
    New-Item -ItemType Directory -Path $beGenDir -Force | Out-Null
    $beGen = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--backend', '--generate-config', '--work-dir', $beGenDir) -ExtraEnv @{ BEICHEN_TEST_ROLE = 'backend' }
    Assert-Equal $beGen.ExitCode 0 'split --backend --generate-config should succeed without eula.txt'

    $beMissingDir = Join-Path $root 'be-missing'
    New-Item -ItemType Directory -Path $beMissingDir -Force | Out-Null
    $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--backend', '--work-dir', $beMissingDir) -ExtraEnv @{ BEICHEN_TEST_ROLE = 'backend'; BEICHEN_TEST_LOG = $invocationLog }
    Assert-Equal $r.ExitCode 2 'split --backend must refuse missing eula.txt with exit 2'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $beMissingDir 'eula.txt'))) 'split --backend must not create eula.txt'
    Assert-True (-not (Test-Path -LiteralPath $invocationLog)) 'split --backend must not invoke backend binary when eula.txt is missing'

    $beFalseDir = Join-Path $root 'be-false'
    New-Item -ItemType Directory -Path $beFalseDir -Force | Out-Null
    $beFalseEula = Join-Path $beFalseDir 'eula.txt'
    [System.IO.File]::WriteAllText($beFalseEula, $falseContent, [System.Text.UTF8Encoding]::new($false))
    $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--backend', '--work-dir', $beFalseDir) -ExtraEnv @{ BEICHEN_TEST_ROLE = 'backend'; BEICHEN_TEST_LOG = $invocationLog }
    Assert-Equal $r.ExitCode 2 'split --backend must refuse eula=false with exit 2'
    Assert-Equal ([System.IO.File]::ReadAllText($beFalseEula)) $falseContent 'split --backend must not rewrite operator eula.txt'
    Assert-True (-not (Test-Path -LiteralPath $invocationLog)) 'split --backend must not invoke backend binary when eula=false'

    $beLinkDir = Join-Path $root 'be-symlink'
    New-Item -ItemType Directory -Path $beLinkDir -Force | Out-Null
    if (New-EulaSymlinkOrSkip -LinkPath (Join-Path $beLinkDir 'eula.txt') -TargetPath $acceptedTarget) {
        $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--backend', '--work-dir', $beLinkDir) -ExtraEnv @{ BEICHEN_TEST_ROLE = 'backend'; BEICHEN_TEST_LOG = $invocationLog }
        Assert-Equal $r.ExitCode 2 'split --backend must refuse symlink eula.txt with exit 2'
        Assert-True (-not (Test-Path -LiteralPath $invocationLog)) 'split --backend must not invoke backend binary for symlink eula.txt'
    }

    $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--backend', '--work-dir', $beMissingDir, '--accept-eula') -ExtraEnv @{ BEICHEN_TEST_ROLE = 'backend' }
    Assert-Equal $r.ExitCode 0 'split --backend --accept-eula must succeed'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $beMissingDir 'eula.txt'))) '--accept-eula must not write eula.txt'

    $beTrueDir = Join-Path $root 'be-true'
    New-Item -ItemType Directory -Path $beTrueDir -Force | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $beTrueDir 'eula.txt'), "eula=true`n", [System.Text.UTF8Encoding]::new($false))
    $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @('--backend', '--work-dir', $beTrueDir) -ExtraEnv @{ BEICHEN_TEST_ROLE = 'backend' }
    Assert-Equal $r.ExitCode 0 'split --backend with regular eula=true must succeed'

    # --- 3. D5-EULA-01: Standalone external --proxy-config ---
    Write-Host 'Checking D5-EULA-01 standalone external --proxy-config...'
    $saWork = Join-Path $root 'sa-work'
    New-Item -ItemType Directory -Path $saWork -Force | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $saWork 'eula.txt'), "eula=true`n", [System.Text.UTF8Encoding]::new($false))
    New-OwnerOnlySecret -Path (Join-Path $saWork 'forwarding.secret')

    foreach ($case in @('missing', 'false', 'symlink')) {
        $extDir = Join-Path $root ("sa-ext-$case")
        New-Item -ItemType Directory -Path $extDir -Force | Out-Null
        $extCfg = Join-Path $extDir 'proxy.toml'
        Write-ProxyToml -Path $extCfg -Port 25575 -BackendPort 25576 -SecretFile (Join-Path $saWork 'forwarding.secret')
        if ($case -eq 'false') {
            [System.IO.File]::WriteAllText((Join-Path $extDir 'eula.txt'), $falseContent, [System.Text.UTF8Encoding]::new($false))
        } elseif ($case -eq 'symlink') {
            if (-not (New-EulaSymlinkOrSkip -LinkPath (Join-Path $extDir 'eula.txt') -TargetPath $acceptedTarget)) {
                continue
            }
        }
        $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @(
            '--standalone', '--work-dir', $saWork, '--bind', '127.0.0.1',
            '--port', '25575', '--backend-port', '25576', '--online-mode', 'true',
            '--proxy-config', $extCfg, '--check-config'
        )
        Assert-Equal $r.ExitCode 2 "standalone --proxy-config ($case eula) must fail with exit 2"
        if ($case -eq 'missing') {
            Assert-True (-not (Test-Path -LiteralPath (Join-Path $extDir 'eula.txt'))) 'standalone must not create eula.txt in external proxy dir'
        } elseif ($case -eq 'false') {
            Assert-Equal ([System.IO.File]::ReadAllText((Join-Path $extDir 'eula.txt'))) $falseContent 'standalone must not rewrite external eula.txt'
        }
    }

    # --- 4. D5-SUP-POLICY-01: Supervision controls ---
    Write-Host 'Checking D5-SUP-POLICY-01 supervision controls...'

    # Reject BEICHEN_GATE_BACKEND_RESPAWN=1 (and truthy aliases) before launching any child.
    $respawnDir = Join-Path $root 'sup-respawn-reject'
    New-Item -ItemType Directory -Path $respawnDir -Force | Out-Null
    foreach ($val in @('1', 'true', 'yes')) {
        $r = Invoke-Launcher -LauncherPath $launcher -WorkDir $callerDir -Arguments @(
            '--standalone', '--work-dir', $respawnDir, '--bind', '127.0.0.1',
            '--port', '25585', '--backend-port', '25586', '--online-mode', 'true',
            '--accept-eula', '--check-config'
        ) -ExtraEnv @{
            BEICHEN_GATE_BACKEND_RESPAWN = $val
        }
        Assert-Equal $r.ExitCode 2 "BEICHEN_GATE_BACKEND_RESPAWN=$val must be rejected with exit 2"
    }

    # Control A: Ready backend killed -> nonzero exit, no silent restart, proxy reaped, listeners closed.
    $supA = Join-Path $root 'sup-backend-kill'
    New-Item -ItemType Directory -Path $supA -Force | Out-Null
    $pA = Get-FreeLoopbackPort; $bA = Get-FreeLoopbackPort
    while ($bA -eq $pA) { $bA = Get-FreeLoopbackPort }
    $bePidFileA = Join-Path $supA 'backend.pids'
    $pxPidFileA = Join-Path $supA 'proxy.pids'
    $procA = Start-LauncherBackground -LauncherPath $launcher -WorkDir $callerDir -Arguments @(
        '--standalone', '--work-dir', $supA, '--bind', '127.0.0.1',
        '--port', "$pA", '--backend-port', "$bA", '--online-mode', 'true', '--accept-eula'
    ) -ExtraEnv @{
        BEICHEN_TEST_BACKEND_PID_FILE = $bePidFileA
        BEICHEN_TEST_PROXY_PID_FILE = $pxPidFileA
    }
    $activeProcs.Add($procA)
    Assert-True (Wait-TcpPortOpen -Port $bA -TimeoutSeconds 15) 'Control A: backend failed to listen'
    Assert-True (Wait-TcpPortOpen -Port $pA -TimeoutSeconds 15) 'Control A: proxy failed to listen'
    $bPidA = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $bA -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess
    $pPidA = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $pA -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess
    Assert-True ($bPidA -gt 0 -and $pPidA -gt 0 -and $bPidA -ne $pPidA) 'Control A: expected distinct backend and proxy PIDs'

    # Kill ready backend directly.
    [System.Diagnostics.Process]::GetProcessById($bPidA).Kill()
    Assert-True ($procA.WaitForExit(15000)) 'Control A: launcher did not exit after ready backend loss'
    Assert-True ($procA.ExitCode -ne 0) "Control A: expected nonzero exit on ready backend loss, got $($procA.ExitCode)"
    Assert-True (Wait-ProcessGone -TargetPid $pPidA -TimeoutSeconds 10) 'Control A: proxy was not reaped'
    Assert-True (Wait-TcpPortClosed -Port $bA -TimeoutSeconds 10) 'Control A: backend listener stayed open'
    Assert-True (Wait-TcpPortClosed -Port $pA -TimeoutSeconds 10) 'Control A: proxy listener stayed open'
    $allBePidsA = @((Get-Content -LiteralPath $bePidFileA -ErrorAction SilentlyContinue) | Where-Object { $_ -match '^\d+$' })
    Assert-Equal $allBePidsA.Count 1 "Control A: unexpected respawn PIDs ($($allBePidsA -join ','))"

    # Control B: Ready proxy killed -> nonzero exit, backend reaped, listeners closed.
    $supB = Join-Path $root 'sup-proxy-kill'
    New-Item -ItemType Directory -Path $supB -Force | Out-Null
    $pB = Get-FreeLoopbackPort; $bB = Get-FreeLoopbackPort
    while ($bB -eq $pB) { $bB = Get-FreeLoopbackPort }
    $procB = Start-LauncherBackground -LauncherPath $launcher -WorkDir $callerDir -Arguments @(
        '--standalone', '--work-dir', $supB, '--bind', '127.0.0.1',
        '--port', "$pB", '--backend-port', "$bB", '--online-mode', 'true', '--accept-eula'
    )
    $activeProcs.Add($procB)
    Assert-True (Wait-TcpPortOpen -Port $bB -TimeoutSeconds 15) 'Control B: backend failed to listen'
    Assert-True (Wait-TcpPortOpen -Port $pB -TimeoutSeconds 15) 'Control B: proxy failed to listen'
    $bPidB = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $bB -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess
    $pPidB = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $pB -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess

    [System.Diagnostics.Process]::GetProcessById($pPidB).Kill()
    Assert-True ($procB.WaitForExit(15000)) 'Control B: launcher did not exit after ready proxy loss'
    Assert-True ($procB.ExitCode -ne 0) "Control B: expected nonzero exit on ready proxy loss, got $($procB.ExitCode)"
    Assert-True (Wait-ProcessGone -TargetPid $bPidB -TimeoutSeconds 10) 'Control B: backend was not reaped'
    Assert-True (Wait-TcpPortClosed -Port $bB -TimeoutSeconds 10) 'Control B: backend listener stayed open'
    Assert-True (Wait-TcpPortClosed -Port $pB -TimeoutSeconds 10) 'Control B: proxy listener stayed open'

    # Control C: Unexpected clean (exit 0) backend exit -> nonzero launcher exit, proxy reaped.
    $supC = Join-Path $root 'sup-backend-exit0'
    New-Item -ItemType Directory -Path $supC -Force | Out-Null
    $pC = Get-FreeLoopbackPort; $bC = Get-FreeLoopbackPort
    while ($bC -eq $pC) { $bC = Get-FreeLoopbackPort }
    $exit0Flag = Join-Path $supC 'exit0.now'
    $procC = Start-LauncherBackground -LauncherPath $launcher -WorkDir $callerDir -Arguments @(
        '--standalone', '--work-dir', $supC, '--bind', '127.0.0.1',
        '--port', "$pC", '--backend-port', "$bC", '--online-mode', 'true', '--accept-eula'
    ) -ExtraEnv @{
        BEICHEN_TEST_BACKEND_EXIT0_FILE = $exit0Flag
    }
    $activeProcs.Add($procC)
    Assert-True (Wait-TcpPortOpen -Port $bC -TimeoutSeconds 15) 'Control C: backend failed to listen'
    Assert-True (Wait-TcpPortOpen -Port $pC -TimeoutSeconds 15) 'Control C: proxy failed to listen'
    $pPidC = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $pC -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess
    [System.IO.File]::WriteAllText($exit0Flag, '1')
    Assert-True ($procC.WaitForExit(15000)) 'Control C: launcher did not exit after backend exit 0'
    Assert-True ($procC.ExitCode -ne 0) "Control C: expected nonzero exit on unexpected backend exit 0, got $($procC.ExitCode)"
    Assert-True (Wait-ProcessGone -TargetPid $pPidC -TimeoutSeconds 10) 'Control C: proxy was not reaped'
    Assert-True (Wait-TcpPortClosed -Port $bC -TimeoutSeconds 10) 'Control C: backend listener stayed open'
    Assert-True (Wait-TcpPortClosed -Port $pC -TimeoutSeconds 10) 'Control C: proxy listener stayed open'

    # Control D: Unexpected clean (exit 0) proxy exit -> nonzero launcher exit, backend reaped.
    $supP0 = Join-Path $root 'sup-proxy-exit0'
    New-Item -ItemType Directory -Path $supP0 -Force | Out-Null
    $pP0 = Get-FreeLoopbackPort; $bP0 = Get-FreeLoopbackPort
    while ($bP0 -eq $pP0) { $bP0 = Get-FreeLoopbackPort }
    $proxyExit0Flag = Join-Path $supP0 'proxy-exit0.now'
    $procP0 = Start-LauncherBackground -LauncherPath $launcher -WorkDir $callerDir -Arguments @(
        '--standalone', '--work-dir', $supP0, '--bind', '127.0.0.1',
        '--port', "$pP0", '--backend-port', "$bP0", '--online-mode', 'true', '--accept-eula'
    ) -ExtraEnv @{
        BEICHEN_TEST_PROXY_EXIT0_FILE = $proxyExit0Flag
    }
    $activeProcs.Add($procP0)
    Assert-True (Wait-TcpPortOpen -Port $bP0 -TimeoutSeconds 15) 'Control D: backend failed to listen'
    Assert-True (Wait-TcpPortOpen -Port $pP0 -TimeoutSeconds 15) 'Control D: proxy failed to listen'
    $bPidP0 = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $bP0 -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess
    [System.IO.File]::WriteAllText($proxyExit0Flag, '1')
    Assert-True ($procP0.WaitForExit(15000)) 'Control D: launcher did not exit after proxy exit 0'
    Assert-True ($procP0.ExitCode -ne 0) "Control D: expected nonzero exit on unexpected proxy exit 0, got $($procP0.ExitCode)"
    Assert-True (Wait-ProcessGone -TargetPid $bPidP0 -TimeoutSeconds 10) 'Control D: backend was not reaped'
    Assert-True (Wait-TcpPortClosed -Port $bP0 -TimeoutSeconds 10) 'Control D: backend listener stayed open'
    Assert-True (Wait-TcpPortClosed -Port $pP0 -TimeoutSeconds 10) 'Control D: proxy listener stayed open'

    # Control E: Deliberate backend restart via Local\BeichenMC.RestartBackend.<pwshPid>.
    $supD = Join-Path $root 'sup-deliberate-restart'
    New-Item -ItemType Directory -Path $supD -Force | Out-Null
    $pD = Get-FreeLoopbackPort; $bD = Get-FreeLoopbackPort
    while ($bD -eq $pD) { $bD = Get-FreeLoopbackPort }
    $procD = Start-LauncherBackground -LauncherPath $launcher -WorkDir $callerDir -Arguments @(
        '--standalone', '--work-dir', $supD, '--bind', '127.0.0.1',
        '--port', "$pD", '--backend-port', "$bD", '--online-mode', 'true', '--accept-eula'
    )
    $activeProcs.Add($procD)
    Assert-True (Wait-TcpPortOpen -Port $bD -TimeoutSeconds 15) 'Control D: backend failed to listen'
    Assert-True (Wait-TcpPortOpen -Port $pD -TimeoutSeconds 15) 'Control D: proxy failed to listen'
    $bPidD1 = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $bD -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess
    $pPidD1 = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $pD -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess

    # Find the pwsh.exe child of cmd.exe that owns Local\BeichenMC.RestartBackend.<PID>.
    $restartEvt = $null
    $deadline = [datetime]::UtcNow.AddSeconds(5)
    while ([datetime]::UtcNow -lt $deadline -and $null -eq $restartEvt) {
        $children = Get-CimInstance Win32_Process -Filter "ParentProcessId = $($procD.Id)" -ErrorAction SilentlyContinue
        foreach ($child in $children) {
            try {
                $restartEvt = [System.Threading.EventWaitHandle]::OpenExisting("Local\BeichenMC.RestartBackend.$($child.ProcessId)")
                break
            } catch [System.Threading.WaitHandleCannotBeOpenedException] { }
        }
        if ($null -eq $restartEvt) { Start-Sleep -Milliseconds 100 }
    }
    Assert-True ($null -ne $restartEvt) 'Control D: could not open Local\BeichenMC.RestartBackend.<PID>'
    try {
        [void]$restartEvt.Set()
    } finally {
        $restartEvt.Dispose()
    }

    $bPidD2 = $bPidD1
    $deadline = [datetime]::UtcNow.AddSeconds(15)
    while ([datetime]::UtcNow -lt $deadline) {
        $conn = Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $bD -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($null -ne $conn -and $conn.OwningProcess -ne $bPidD1) {
            $bPidD2 = $conn.OwningProcess
            break
        }
        Start-Sleep -Milliseconds 100
    }
    Assert-True ($bPidD2 -ne $bPidD1) 'Control D: deliberate restart did not replace backend PID'
    Assert-True (-not $procD.HasExited) 'Control D: launcher exited during deliberate restart'
    Assert-True (Wait-TcpPortOpen -Port $pD -TimeoutSeconds 5) 'Control D: proxy stopped listening during deliberate restart'
    $pPidD2 = (Get-NetTCPConnection -LocalAddress '127.0.0.1' -LocalPort $pD -State Listen -ErrorAction Stop | Select-Object -First 1).OwningProcess
    Assert-Equal $pPidD2 $pPidD1 'Control D: proxy PID should stay unchanged during deliberate backend restart'

    Stop-ProcessTreeSafe -Proc $procD
    Assert-True (Wait-TcpPortClosed -Port $bD -TimeoutSeconds 10) 'Control D: backend listener stayed open after shutdown'
    Assert-True (Wait-TcpPortClosed -Port $pD -TimeoutSeconds 10) 'Control D: proxy listener stayed open after shutdown'

    Write-Host 'ok: Windows roles, D5-EULA-01, and D5-SUP-POLICY-01 checks passed'
} finally {
    foreach ($p in $activeProcs) {
        Stop-ProcessTreeSafe -Proc $p
        try { $p.Dispose() } catch { }
    }
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
