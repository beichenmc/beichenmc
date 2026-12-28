#Requires -Version 7.0
# Unified BeichenMC Windows launcher (PowerShell 7+ / .NET).
# Roles: --standalone (default), --backend, --proxy (direct invocation of adjacent .exe).
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Global supervision & cleanup state.
$script:CleanupTmp = $null
$script:Supervising = $false
$script:ShuttingDown = $false
$script:UserRequestedShutdown = $false
$script:Job = $null
$script:BackendProc = $null
$script:ProxyProc = $null
$script:ExitCode = 0
$script:BackendReadyTimeout = 30
$script:BackendExitStatus = 0
$script:ReloadEvent = $null
$script:RestartBackendEvent = $null
$script:CancelHandler = $null
$script:ExitHandler = $null
$script:BinDir = $null
$script:CallerPwd = $null

function Write-Log {
    param([string]$Message)
    [Console]::Error.WriteLine("[beichenmc] $Message")
}

function Stop-WithError {
    param(
        [string]$Message,
        [int]$Code = 2
    )
    [Console]::Error.WriteLine("beichenmc: $Message")
    exit $Code
}

function Test-HasCtrl {
    param([string]$Value)
    foreach ($ch in $Value.ToCharArray()) {
        $code = [int][char]$ch
        if ($code -lt 0x20 -or $code -eq 0x7F) {
            return $true
        }
    }
    return $false
}

function Show-Usage {
    $lines = @(
        'Usage:',
        '  beichenmc.cmd [--standalone] [standalone options] [-- <backend args>]',
        '  beichenmc.cmd --backend [xbeichen args...]',
        '  beichenmc.cmd --proxy [xbeichen_proxy args...]',
        '  beichenmc.cmd -h | --help',
        '',
        'Roles (BEICHEN_EDGE_GATE=1 selects --standalone, =0 selects --backend when omitted):',
        '  --standalone               Supervise xbeichen_proxy.exe + loopback xbeichen.exe (default)',
        '  --backend                  Run adjacent xbeichen.exe directly with unchanged native CLI',
        '  --proxy                    Run adjacent xbeichen_proxy.exe directly with unchanged native CLI',
        '',
        'Standalone options:',
        '  --work-dir DIR             Working directory for eula.txt, secret, proxy.toml (default: .)',
        '  --vanilla-data DIR         Runtime data dir (default: <work-dir>\vanilla-data)',
        '  --bind IPV4                Public proxy IPv4 bind address (default: 0.0.0.0)',
        '  --port INT                 Public proxy TCP port 1..65535 (default: 25565)',
        '  --backend-port INT         Loopback 127.0.0.1 backend port 1..65535 (default: 25566)',
        '  --online-mode true|false   Proxy auth mode (default: true; false only with --bind 127.0.0.1)',
        '  --config FILE              Optional operator server.toml passed to xbeichen.exe',
        '  --proxy-config FILE        Optional operator-owned proxy TOML (never overwritten)',
        '  --accept-eula              Explicitly signal preexisting Minecraft EULA agreement',
        '  --check-config             Validate config and BEICHEN_STANDALONE_* handshake and exit',
        '  -- <backend args>          Safe xbeichen.exe args (no bind/port/forwarding/secret/online/role flags)',
        '',
        'Signals (standalone): Ctrl+C/SIGTERM stop both in a Kill-On-Close Job Object;',
        '  named events Local\BeichenMC.Reload.<PID> reloads proxy and Local\BeichenMC.RestartBackend.<PID> restarts backend.',
        'No native Bedrock is bundled; run operator-supplied Java Geyser separately.'
    )
    foreach ($line in $lines) {
        [Console]::Out.WriteLine($line)
    }
}

function Initialize-NativeInterop {
    if (-not $IsWindows) {
        Stop-WithError 'beichenmc.ps1 requires Windows (use the Bash launcher beichenmc on Linux)' 1
    }
    if ('BeichenWin32.Native' -as [type]) {
        return
    }
    $source = @'
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;

namespace BeichenWin32
{
    public sealed class JobObject : IDisposable
    {
        private IntPtr _handle;

        public JobObject()
        {
            _handle = Native.CreateJobObjectW(IntPtr.Zero, null);
            if (_handle == IntPtr.Zero)
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateJobObjectW failed");
            }
            var info = new Native.JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
            info.BasicLimitInformation.LimitFlags = Native.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            int size = Marshal.SizeOf<Native.JOBOBJECT_EXTENDED_LIMIT_INFORMATION>();
            IntPtr ptr = Marshal.AllocHGlobal(size);
            try
            {
                Marshal.StructureToPtr(info, ptr, false);
                if (!Native.SetInformationJobObject(
                        _handle,
                        Native.JobObjectExtendedLimitInformation,
                        ptr,
                        (uint)size))
                {
                    int err = Marshal.GetLastWin32Error();
                    Close();
                    throw new Win32Exception(err, "SetInformationJobObject failed");
                }
            }
            finally
            {
                Marshal.FreeHGlobal(ptr);
            }
        }

        public void AssignProcess(Process process)
        {
            if (_handle == IntPtr.Zero) throw new ObjectDisposedException(nameof(JobObject));
            if (process == null) throw new ArgumentNullException(nameof(process));
            if (!Native.AssignProcessToJobObject(_handle, process.Handle))
            {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "AssignProcessToJobObject failed");
            }
        }

        public void Terminate(uint exitCode)
        {
            if (_handle != IntPtr.Zero)
            {
                Native.TerminateJobObject(_handle, exitCode);
            }
        }

        private void Close()
        {
            if (_handle != IntPtr.Zero)
            {
                Native.CloseHandle(_handle);
                _handle = IntPtr.Zero;
            }
        }

        public void Dispose()
        {
            Close();
            GC.SuppressFinalize(this);
        }

        ~JobObject()
        {
            Close();
        }
    }

    public static class Native
    {
        public const int JobObjectExtendedLimitInformation = 9;
        public const uint JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000;
        public const uint FILE_ATTRIBUTE_REPARSE_POINT = 0x00000400;
        public const uint INVALID_FILE_ATTRIBUTES = 0xFFFFFFFF;
        public const uint GENERIC_WRITE = 0x40000000;
        public const uint CREATE_NEW = 1;
        public const uint FILE_ATTRIBUTE_NORMAL = 0x00000080;
        public const uint FILE_FLAG_OPEN_REPARSE_POINT = 0x00200000;
        public const uint MOVEFILE_WRITE_THROUGH = 0x00000008;
        public const uint ERROR_FILE_EXISTS = 80;
        public const uint ERROR_ALREADY_EXISTS = 183;
        public const uint SDDL_REVISION_1 = 1;
        public const uint CTRL_BREAK_EVENT = 1;
        public const int AF_INET = 2;
        public const int TCP_TABLE_OWNER_PID_LISTENER = 3;
        public const int ERROR_INSUFFICIENT_BUFFER = 122;

        [StructLayout(LayoutKind.Sequential)]
        public struct IO_COUNTERS
        {
            public ulong ReadOperationCount;
            public ulong WriteOperationCount;
            public ulong OtherOperationCount;
            public ulong ReadTransferCount;
            public ulong WriteTransferCount;
            public ulong OtherTransferCount;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct JOBOBJECT_BASIC_LIMIT_INFORMATION
        {
            public long PerProcessUserTimeLimit;
            public long PerJobUserTimeLimit;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSetSize;
            public UIntPtr MaximumWorkingSetSize;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint PriorityClass;
            public uint SchedulingClass;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        {
            public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
            public IO_COUNTERS IoInfo;
            public UIntPtr ProcessMemoryLimit;
            public UIntPtr JobMemoryLimit;
            public UIntPtr PeakProcessMemoryUsed;
            public UIntPtr PeakJobMemoryUsed;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct SECURITY_ATTRIBUTES
        {
            public int nLength;
            public IntPtr lpSecurityDescriptor;
            [MarshalAs(UnmanagedType.Bool)]
            public bool bInheritHandle;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct MIB_TCPROW_OWNER_PID
        {
            public uint dwState;
            public uint dwLocalAddr;
            public uint dwLocalPort;
            public uint dwRemoteAddr;
            public uint dwRemotePort;
            public uint dwOwningPid;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        public static extern IntPtr CreateJobObjectW(IntPtr lpJobAttributes, string lpName);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool SetInformationJobObject(
            IntPtr hJob,
            int infoType,
            IntPtr lpJobObjectInfo,
            uint cbJobObjectInfoLength);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool TerminateJobObject(IntPtr hJob, uint uExitCode);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool CloseHandle(IntPtr hObject);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        public static extern uint GetFileAttributesW(string lpFileName);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        public static extern IntPtr CreateFileW(
            string lpFileName,
            uint dwDesiredAccess,
            uint dwShareMode,
            ref SECURITY_ATTRIBUTES lpSecurityAttributes,
            uint dwCreationDisposition,
            uint dwFlagsAndAttributes,
            IntPtr hTemplateFile);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool WriteFile(
            IntPtr hFile,
            byte[] lpBuffer,
            uint nNumberOfBytesToWrite,
            out uint lpNumberOfBytesWritten,
            IntPtr lpOverlapped);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool FlushFileBuffers(IntPtr hFile);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool MoveFileExW(
            string lpExistingFileName,
            string lpNewFileName,
            uint dwFlags);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GenerateConsoleCtrlEvent(uint dwCtrlEvent, uint dwProcessGroupId);

        [DllImport("kernel32.dll")]
        public static extern IntPtr LocalFree(IntPtr hMem);

        [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string StringSecurityDescriptor,
            uint StringSDRevision,
            out IntPtr SecurityDescriptor,
            out uint SecurityDescriptorSize);

        [DllImport("iphlpapi.dll", SetLastError = true)]
        public static extern uint GetExtendedTcpTable(
            IntPtr pTcpTable,
            ref int pdwSize,
            [MarshalAs(UnmanagedType.Bool)] bool bOrder,
            int ulAf,
            int tableClass,
            uint reserved);

        public static bool IsReparsePoint(string path)
        {
            uint attrs = GetFileAttributesW(path);
            if (attrs == INVALID_FILE_ATTRIBUTES) return false;
            return (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
        }

        // Returns 0 on success, 2 if target already exists, throws on other errors.
        public static int WriteNewFileExclusive(string destPath, string tempPath, byte[] content, bool ownerOnlyAcl)
        {
            IntPtr sd = IntPtr.Zero;
            IntPtr hFile = new IntPtr(-1);
            bool tempCreated = false;
            try
            {
                var sa = new SECURITY_ATTRIBUTES();
                sa.nLength = Marshal.SizeOf<SECURITY_ATTRIBUTES>();
                sa.bInheritHandle = false;
                if (ownerOnlyAcl)
                {
                    string userSid = WindowsIdentity.GetCurrent().User.Value;
                    string sddl = "D:P(A;;FA;;;" + userSid + ")";
                    uint sdSize;
                    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, out sd, out sdSize))
                    {
                        throw new Win32Exception(Marshal.GetLastWin32Error(), "ConvertStringSecurityDescriptorToSecurityDescriptorW failed");
                    }
                    sa.lpSecurityDescriptor = sd;
                }

                hFile = CreateFileW(
                    tempPath,
                    GENERIC_WRITE,
                    0, // exclusive share mode
                    ref sa,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                    IntPtr.Zero);
                if (hFile == new IntPtr(-1))
                {
                    int err = Marshal.GetLastWin32Error();
                    throw new Win32Exception(err, "CreateFileW failed for temp file");
                }
                tempCreated = true;

                int offset = 0;
                while (offset < content.Length)
                {
                    byte[] slice;
                    if (offset == 0)
                    {
                        slice = content;
                    }
                    else
                    {
                        int rem = content.Length - offset;
                        slice = new byte[rem];
                        Buffer.BlockCopy(content, offset, slice, 0, rem);
                    }
                    uint written;
                    if (!WriteFile(hFile, slice, (uint)slice.Length, out written, IntPtr.Zero) || written == 0)
                    {
                        throw new Win32Exception(Marshal.GetLastWin32Error(), "WriteFile failed");
                    }
                    offset += (int)written;
                }

                if (!FlushFileBuffers(hFile))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "FlushFileBuffers failed");
                }

                CloseHandle(hFile);
                hFile = new IntPtr(-1);

                // Atomic exclusive move without MOVEFILE_REPLACE_EXISTING.
                if (!MoveFileExW(tempPath, destPath, MOVEFILE_WRITE_THROUGH))
                {
                    int err = Marshal.GetLastWin32Error();
                    if (err == ERROR_FILE_EXISTS || err == ERROR_ALREADY_EXISTS)
                    {
                        return 2;
                    }
                    throw new Win32Exception(err, "MoveFileExW failed");
                }
                tempCreated = false;
                return 0;
            }
            finally
            {
                if (hFile != new IntPtr(-1)) CloseHandle(hFile);
                if (sd != IntPtr.Zero) LocalFree(sd);
                if (tempCreated)
                {
                    try { File.Delete(tempPath); } catch { }
                }
            }
        }

        public static bool PidOwnsLoopbackListener(int pid, int port)
        {
            int size = 0;
            uint ret = GetExtendedTcpTable(IntPtr.Zero, ref size, false, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0);
            if (ret != ERROR_INSUFFICIENT_BUFFER && ret != 0) return false;
            IntPtr buffer = Marshal.AllocHGlobal(size);
            try
            {
                ret = GetExtendedTcpTable(buffer, ref size, false, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0);
                if (ret != 0) return false;
                int count = Marshal.ReadInt32(buffer);
                IntPtr rowPtr = IntPtr.Add(buffer, sizeof(int));
                int rowSize = Marshal.SizeOf<MIB_TCPROW_OWNER_PID>();
                // 127.0.0.1 in network byte order (little-endian uint = 0x0100007F)
                uint loopback = 0x0100007Fu;
                // MIB_TCPROW_OWNER_PID.dwLocalPort stores port in network byte order in the low 16 bits.
                uint wantPort = (uint)(((port & 0xFF) << 8) | ((port >> 8) & 0xFF));
                for (int i = 0; i < count; i++)
                {
                    var row = Marshal.PtrToStructure<MIB_TCPROW_OWNER_PID>(rowPtr);
                    if (row.dwOwningPid == (uint)pid &&
                        row.dwLocalAddr == loopback &&
                        (row.dwLocalPort & 0xFFFFu) == wantPort)
                    {
                        return true;
                    }
                    rowPtr = IntPtr.Add(rowPtr, rowSize);
                }
                return false;
            }
            finally
            {
                Marshal.FreeHGlobal(buffer);
            }
        }
    }
}
'@
    Add-Type -TypeDefinition $source -Language CSharp | Out-Null
}

function Assert-NoReparseTraversal {
    param(
        [string]$Path,
        [string]$Label = 'path'
    )
    if ([string]::IsNullOrWhiteSpace($Path)) {
        Stop-WithError "empty $Label" 2
    }
    $full = [System.IO.Path]::GetFullPath($Path)
    $root = [System.IO.Path]::GetPathRoot($full)
    if ([string]::IsNullOrEmpty($root)) {
        Stop-WithError "cannot determine root for ${Label}: $Path" 2
    }
    $rel = $full.Substring($root.Length)
    $current = $root
    if ($rel.Length -gt 0) {
        $segments = $rel -split '[\\/]+'
        foreach ($seg in $segments) {
            if ([string]::IsNullOrEmpty($seg)) { continue }
            $current = [System.IO.Path]::Combine($current, $seg)
            if ([BeichenWin32.Native]::IsReparsePoint($current)) {
                Stop-WithError "refusing reparse point/symlink in ${Label}: $current" 2
            }
        }
    }
}

function Resolve-BinDir {
    $dir = $PSScriptRoot
    if ([string]::IsNullOrEmpty($dir)) {
        Stop-WithError 'cannot resolve launcher directory' 1
    }
    $full = [System.IO.Path]::GetFullPath($dir)
    Assert-NoReparseTraversal -Path $full -Label 'launcher directory'
    $script:BinDir = $full
}

function Resolve-CallerPwd {
    try {
        $script:CallerPwd = (Get-Location -PSProvider FileSystem).ProviderPath
    } catch {
        Stop-WithError 'cannot resolve current working directory' 1
    }
}

function Require-Bin {
    param([string]$BaseName)
    $exeName = if ($BaseName.EndsWith('.exe', [System.StringComparison]::OrdinalIgnoreCase)) { $BaseName } else { "$BaseName.exe" }
    $path = [System.IO.Path]::Combine($script:BinDir, $exeName)
    Assert-NoReparseTraversal -Path $path -Label "binary $exeName"
    if (-not [System.IO.File]::Exists($path)) {
        Stop-WithError "missing adjacent executable: $path" 127
    }
    return $path
}

function Resolve-AbsPath {
    param([string]$Path)
    if ([System.IO.Path]::IsPathRooted($Path)) {
        return [System.IO.Path]::GetFullPath($Path)
    }
    return [System.IO.Path]::GetFullPath([System.IO.Path]::Combine($script:CallerPwd, $Path))
}

function Test-ValidIPv4 {
    param([string]$Ip)
    if ($Ip -notmatch '^[0-9]{1,3}(\.[0-9]{1,3}){3}$') { return $false }
    $parts = $Ip.Split('.')
    if ($parts.Length -ne 4) { return $false }
    foreach ($o in $parts) {
        if ($o.Length -gt 1 -and $o.StartsWith('0')) { return $false }
        if ([int]$o -gt 255) { return $false }
    }
    return $true
}

function Test-ValidPort {
    param([string]$Value)
    if ($Value -notmatch '^[1-9][0-9]{0,4}$') { return $false }
    return ([int]$Value -le 65535)
}

function Test-ValidUInt {
    param([string]$Value)
    return ($Value -match '^[0-9]+$')
}

function Escape-TomlString {
    param([string]$Value)
    return $Value.Replace('\', '\\').Replace('"', '\"')
}

function New-TempSiblingPath {
    param(
        [string]$Dir,
        [string]$Prefix
    )
    $rand = New-Object byte[] 8
    [System.Security.Cryptography.RandomNumberGenerator]::Fill($rand)
    $hex = [System.BitConverter]::ToString($rand).Replace('-', '').ToLowerInvariant()
    return [System.IO.Path]::Combine($Dir, "$Prefix.$hex")
}

function Install-NewFile {
    param(
        [string]$DestPath,
        [string]$WorkDir,
        [byte[]]$ContentBytes,
        [bool]$OwnerOnlyAcl
    )
    Assert-NoReparseTraversal -Path $DestPath -Label 'target file'
    $tmp = New-TempSiblingPath -Dir $WorkDir -Prefix '.beichenmc'
    $script:CleanupTmp = $tmp
    try {
        $rc = [BeichenWin32.Native]::WriteNewFileExclusive($DestPath, $tmp, $ContentBytes, $OwnerOnlyAcl)
        $script:CleanupTmp = $null
        return $rc
    } catch {
        $script:CleanupTmp = $null
        if ([System.IO.File]::Exists($tmp)) {
            try { [System.IO.File]::Delete($tmp) } catch { }
        }
        return 1
    }
}

function Test-EulaFileAccepted {
    param([string]$Path)
    $accepted = $false
    foreach ($rawLine in [System.IO.File]::ReadLines($Path)) {
        $line = $rawLine.TrimEnd("`r").Trim()
        if ($line.Length -eq 0 -or $line.StartsWith('#') -or -not $line.Contains('=')) {
            continue
        }
        $eq = $line.IndexOf('=')
        $key = $line.Substring(0, $eq).Trim().ToLowerInvariant()
        $val = $line.Substring($eq + 1).Trim().ToLowerInvariant()
        if ($key -eq 'eula') {
            $accepted = ($val -eq 'true')
        }
    }
    return $accepted
}

function Test-OrCreateEula {
    param(
        [string]$WorkDir,
        [bool]$AcceptEula,
        [bool]$CheckConfig
    )
    $eulaPath = [System.IO.Path]::Combine($WorkDir, 'eula.txt')
    if ($AcceptEula) {
        return
    }
    Assert-NoReparseTraversal -Path $eulaPath -Label 'EULA file'
    if ([System.IO.Directory]::Exists($eulaPath)) {
        Stop-WithError "EULA file must be a regular non-symlink file: $eulaPath" 2
    }
    if (-not [System.IO.File]::Exists($eulaPath)) {
        if ($CheckConfig) {
            Stop-WithError "EULA not accepted: missing $eulaPath. Create it with eula=true (or pass --accept-eula) after agreeing to https://aka.ms/MinecraftEULA." 2
        }
        $tmpl = "# By changing the setting below to TRUE you are indicating your agreement to Mojang's Minecraft EULA (https://aka.ms/MinecraftEULA).`r`neula=false`r`n"
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($tmpl)
        $rc = Install-NewFile -DestPath $eulaPath -WorkDir $WorkDir -ContentBytes $bytes -OwnerOnlyAcl $false
        if ($rc -eq 1) { Stop-WithError "failed to write $eulaPath" 1 }
        if ($rc -eq 2) {
            Stop-WithError "EULA not accepted: $eulaPath already exists or could not be created. Set eula=true in it (or pass --accept-eula) after agreeing to https://aka.ms/MinecraftEULA." 2
        }
        Stop-WithError "EULA not accepted: created $eulaPath. Set eula=true in it (or pass --accept-eula) after agreeing to https://aka.ms/MinecraftEULA." 2
    }
    try {
        $accepted = Test-EulaFileAccepted -Path $eulaPath
    } catch {
        Stop-WithError "unreadable EULA file: $eulaPath" 2
    }
    if (-not $accepted) {
        Stop-WithError "EULA not accepted: set eula=true in $eulaPath (or pass --accept-eula) after agreeing to https://aka.ms/MinecraftEULA." 2
    }
}

function Assert-SecretFileAclOwnerOnly {
    param([string]$Path)
    try {
        $fi = [System.IO.FileInfo]::new($Path)
        $acl = [System.IO.FileSystemAclExtensions]::GetAccessControl($fi)
        $currentSid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
        if (-not $acl.AreAccessRulesProtected) {
            Stop-WithError "forwarding secret ACL must disable inheritance (owner-only): $Path" 2
        }
        $rules = $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])
        foreach ($rule in $rules) {
            if ($rule.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow) {
                if ($rule.IdentityReference.Value -ne $currentSid.Value) {
                    Stop-WithError "forwarding secret must be owner-only (unexpected ACE present): $Path" 2
                }
            }
        }
    } catch {
        if ($_.Exception.Message -like 'forwarding secret*') { throw }
        Stop-WithError "cannot inspect forwarding secret ACL: $Path" 2
    }
}

function Test-SecretFile {
    param([string]$Path)
    Assert-NoReparseTraversal -Path $Path -Label 'forwarding secret'
    if (-not [System.IO.File]::Exists($Path)) {
        Stop-WithError "forwarding secret must be a readable regular non-symlink file: $Path" 2
    }
    try {
        $fi = [System.IO.FileInfo]::new($Path)
        $sz = $fi.Length
    } catch {
        Stop-WithError "cannot stat forwarding secret: $Path" 1
    }
    if ($sz -lt 16 -or $sz -gt 4096) {
        Stop-WithError "forwarding secret size out of bounds (expected 16..4096 bytes): $Path" 2
    }
    $raw = $null
    try {
        $raw = [System.IO.File]::ReadAllBytes($Path)
    } catch {
        Stop-WithError "forwarding secret must be a readable regular non-symlink file: $Path" 2
    }
    try {
        $trimmedCount = 0
        foreach ($b in $raw) {
            if ($b -ne 0x0D -and $b -ne 0x0A) { $trimmedCount++ }
        }
        if ($trimmedCount -lt 16) {
            Stop-WithError "forwarding secret is too short (minimum 16 bytes): $Path" 2
        }
        $text = [System.Text.Encoding]::ASCII.GetString($raw)
        if ($text.IndexOf('__SET_ON_DEPLOY__', [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
            Stop-WithError "forwarding secret must not use placeholder value: $Path" 2
        }
    } finally {
        if ($null -ne $raw) { [Array]::Clear($raw, 0, $raw.Length) }
    }
    Assert-SecretFileAclOwnerOnly -Path $Path
}

function Initialize-SecretFile {
    param(
        [string]$Path,
        [string]$WorkDir,
        [bool]$CheckConfig
    )
    Assert-NoReparseTraversal -Path $Path -Label 'forwarding secret'
    if (-not [System.IO.File]::Exists($Path)) {
        if ($CheckConfig) {
            Stop-WithError "missing forwarding secret: $Path (start standalone once or create an owner-only secret file)" 2
        }
        $rand = New-Object byte[] 32
        $secretBytes = $null
        $tmp = New-TempSiblingPath -Dir $WorkDir -Prefix '.forwarding.secret'
        $script:CleanupTmp = $tmp
        try {
            [System.Security.Cryptography.RandomNumberGenerator]::Fill($rand)
            $hex = [System.BitConverter]::ToString($rand).Replace('-', '').ToLowerInvariant()
            $secretBytes = [System.Text.Encoding]::ASCII.GetBytes($hex)
            $rc = [BeichenWin32.Native]::WriteNewFileExclusive($Path, $tmp, $secretBytes, $true)
            $script:CleanupTmp = $null
            if ($rc -eq 0) {
                Write-Log "generated forwarding secret at $Path (owner-only ACL)"
            } elseif ($rc -eq 2) {
                Assert-NoReparseTraversal -Path $Path -Label 'forwarding secret'
                if (-not [System.IO.File]::Exists($Path)) {
                    Stop-WithError "failed to install forwarding secret at $Path" 1
                }
            }
        } catch {
            $script:CleanupTmp = $null
            if ([System.IO.File]::Exists($tmp)) {
                try { [System.IO.File]::Delete($tmp) } catch { }
            }
            Stop-WithError "failed to generate forwarding secret at $Path" 1
        } finally {
            [Array]::Clear($rand, 0, $rand.Length)
            if ($null -ne $secretBytes) { [Array]::Clear($secretBytes, 0, $secretBytes.Length) }
        }
    }
    Test-SecretFile -Path $Path
}

function Initialize-ProxyConfig {
    param(
        [string]$Path,
        [string]$WorkDir,
        [string]$BindIp,
        [string]$Port,
        [string]$BackendPort,
        [string]$OnlineMode,
        [string]$SecretFile,
        [bool]$Explicit,
        [bool]$CheckConfig
    )
    Assert-NoReparseTraversal -Path $Path -Label 'proxy config'
    if ([System.IO.File]::Exists($Path)) {
        try {
            $s = [System.IO.File]::OpenRead($Path)
            $s.Dispose()
        } catch {
            Stop-WithError "proxy config must be a readable regular file: $Path" 2
        }
        return
    }
    if ($Explicit -or $CheckConfig) {
        Stop-WithError "proxy config not found: $Path" 2
    }
    $escapedSecret = Escape-TomlString $SecretFile
    $lines = @(
        "bind = `"${BindIp}:${Port}`"",
        'motd = "BeichenMC"',
        'show-max-players = 100',
        "online-mode = $OnlineMode",
        'force-key-authentication = false',
        'player-info-forwarding-mode = "modern"',
        "forwarding-secret-file = `"$escapedSecret`"",
        '',
        '[servers]',
        "standalone = `"127.0.0.1:${BackendPort}`"",
        'try = ["standalone"]',
        '',
        '[advanced]',
        'compression-threshold = 256',
        'login-ratelimit = 3000',
        'connection-timeout = 5000',
        'read-timeout = 30000',
        '',
        '[via]',
        'enabled = true',
        'min-protocol = 763',
        'max-protocol = 779',
        'default-backend-protocol = 779',
        '',
        '[via.backend-protocols]',
        'standalone = 779',
        '',
        '[auth]',
        'mode = "disabled"',
        '',
        '[bans]',
        'enabled = false',
        '',
        '[skins]',
        'enabled = false',
        '',
        '[luckperms]',
        'enabled = false',
        '',
        '[antibot]',
        'enabled = false',
        '',
        '[limbo]',
        'enabled = false',
        '',
        '[telemetry]',
        'tcp-info-enabled = false'
    )
    $content = ($lines -join "`n") + "`n"
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($content)
    $rc = Install-NewFile -DestPath $Path -WorkDir $WorkDir -ContentBytes $bytes -OwnerOnlyAcl $true
    if ($rc -eq 0) {
        Write-Log "generated proxy config at $Path"
    } elseif ($rc -eq 2) {
        Assert-NoReparseTraversal -Path $Path -Label 'proxy config'
        if (-not [System.IO.File]::Exists($Path)) {
            Stop-WithError "failed to install proxy config at $Path" 1
        }
    } else {
        Stop-WithError "failed to write proxy config at $Path" 1
    }
}

function Test-DirectRoleConflict {
    param(
        [string]$RoleFlag,
        [string[]]$Rest
    )
    $valueFlags = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    @(
        '--work-dir','--vanilla-data','--data-dir','--config','--proxy-config','--bind','--port','--backend-port',
        '--online-mode','--forwarding','--velocity-secret','--velocity-secret-file','--world-dir','--generator',
        '--worldgen','--seed','--dimension','--view-distance','--simulation-distance','--difficulty','--gamemode',
        '--pvp','--white-list','--spawn-protection','--motd','--compression','--max-players','--threads','--max-ticks',
        '--plugin','--plugin-dir','--native-plugin-dir','--native-plugin','--rcon-port','--rcon-password',
        '--profiler-port','--replay-dir','--out','--jar','--control-fd','--takeover-fd'
    ) | ForEach-Object { [void]$valueFlags.Add($_) }

    $skipNext = $false
    foreach ($arg in $Rest) {
        if ($skipNext) {
            $skipNext = $false
            continue
        }
        if ($arg -eq '--') { break }
        if ($arg -eq '--standalone' -or $arg -eq '--backend' -or $arg -eq '--proxy') {
            if ($arg -ne $RoleFlag) {
                Stop-WithError "conflicting role flags: $RoleFlag and $arg (specify at most one of --standalone, --backend, --proxy)" 2
            }
            Stop-WithError "duplicate role flag: $arg (specify at most one of --standalone, --backend, --proxy)" 2
        }
        if ($arg.StartsWith('--standalone=') -or $arg.StartsWith('--backend=') -or $arg.StartsWith('--proxy=')) {
            $name = $arg.Split('=', 2)[0]
            Stop-WithError "conflicting role option: $name does not accept a value and cannot follow $RoleFlag" 2
        }
        if ($valueFlags.Contains($arg)) {
            $skipNext = $true
        }
    }
}

function New-ProcessStartInfo {
    param(
        [string]$FilePath,
        [string[]]$Arguments,
        [hashtable]$ExtraEnv = $null,
        [bool]$RedirectStdout = $false
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $FilePath
    $psi.UseShellExecute = $false
    $psi.WorkingDirectory = $script:CallerPwd
    $psi.RedirectStandardOutput = $RedirectStdout
    $psi.RedirectStandardError = $false
    $psi.RedirectStandardInput = $false
    foreach ($a in $Arguments) {
        [void]$psi.ArgumentList.Add($a)
    }
    # Ensure adjacent native .dll dependencies resolve from $script:BinDir.
    $existingPath = $psi.Environment['PATH']
    if ([string]::IsNullOrEmpty($existingPath)) {
        $psi.Environment['PATH'] = $script:BinDir
    } elseif (-not ($existingPath.Split(';') -contains $script:BinDir)) {
        $psi.Environment['PATH'] = "$($script:BinDir);$existingPath"
    }
    if ($null -ne $ExtraEnv) {
        foreach ($kv in $ExtraEnv.GetEnumerator()) {
            $psi.Environment[$kv.Key] = [string]$kv.Value
        }
    }
    return $psi
}

function Invoke-ProxyCheck {
    param(
        [string]$ProxyBin,
        [string]$ProxyConfig,
        [string]$VanillaData,
        [hashtable]$StandaloneEnv,
        [bool]$QuietStdout
    )
    $psi = New-ProcessStartInfo -FilePath $ProxyBin -Arguments @('--config', $ProxyConfig, '--data-dir', $VanillaData, '--check-config') -ExtraEnv $StandaloneEnv -RedirectStdout $QuietStdout
    $proc = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $proc) {
        return $false
    }
    try {
        if ($QuietStdout) {
            [void]$proc.StandardOutput.ReadToEnd()
        }
        $proc.WaitForExit()
        return ($proc.ExitCode -eq 0)
    } finally {
        $proc.Dispose()
    }
}

function Stop-ManagedProcess {
    param([System.Diagnostics.Process]$Proc)
    if ($null -eq $Proc) { return }
    try {
        if ($Proc.HasExited) { return }
    } catch {
        return
    }
    # Attempt graceful console break first, then wait up to 10s before forced tree kill.
    try {
        [void][BeichenWin32.Native]::GenerateConsoleCtrlEvent([BeichenWin32.Native]::CTRL_BREAK_EVENT, [uint32]$Proc.Id)
    } catch { }
    $deadline = [datetime]::UtcNow.AddSeconds(10)
    while ([datetime]::UtcNow -lt $deadline) {
        try {
            if ($Proc.HasExited) { return }
        } catch {
            return
        }
        Start-Sleep -Milliseconds 100
    }
    try {
        if (-not $Proc.HasExited) {
            Write-Log "pid=$($Proc.Id) did not exit gracefully; terminating process tree"
            $Proc.Kill($true)
            [void]$Proc.WaitForExit(5000)
        }
    } catch { }
}

function Start-BackendProcess {
    param(
        [string]$BackendBin,
        [string[]]$BackendArgs
    )
    $psi = New-ProcessStartInfo -FilePath $BackendBin -Arguments $BackendArgs
    $proc = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $proc) {
        Stop-WithError "failed to start backend: $BackendBin" 1
    }
    $script:Job.AssignProcess($proc)
    $script:BackendProc = $proc
    if ($script:ShuttingDown) {
        Stop-ManagedProcess -Proc $proc
    }
    Write-Log "backend started pid=$($proc.Id) addr=127.0.0.1:$BackendPort"
}

function Start-ProxyProcess {
    param(
        [string]$ProxyBin,
        [string[]]$ProxyArgs,
        [hashtable]$StandaloneEnv
    )
    $psi = New-ProcessStartInfo -FilePath $ProxyBin -Arguments $ProxyArgs -ExtraEnv $StandaloneEnv
    $proc = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $proc) {
        Stop-WithError "failed to start proxy: $ProxyBin" 1
    }
    $script:Job.AssignProcess($proc)
    $script:ProxyProc = $proc
    if ($script:ShuttingDown) {
        Stop-ManagedProcess -Proc $proc
    }
    Write-Log "proxy started pid=$($proc.Id) bind=${BindIp}:${Port} config=$ProxyConfig"
}

# Wait until this launcher's backend process owns the loopback listener.
# An unrelated local process bound to backend_port must never satisfy readiness.
function Wait-BackendReady {
    param([int]$TargetPort)
    $script:BackendExitStatus = 0
    $deadline = [datetime]::UtcNow.AddSeconds($script:BackendReadyTimeout)
    while (-not $script:ShuttingDown) {
        if ($null -eq $script:BackendProc) {
            $script:BackendExitStatus = 1
            return 1
        }
        if ($script:BackendProc.HasExited) {
            $script:BackendExitStatus = $script:BackendProc.ExitCode
            $script:BackendProc.Dispose()
            $script:BackendProc = $null
            return 1
        }
        if ([BeichenWin32.Native]::PidOwnsLoopbackListener($script:BackendProc.Id, $TargetPort)) {
            Write-Log "backend ready pid=$($script:BackendProc.Id) addr=127.0.0.1:$TargetPort"
            return 0
        }
        if ([datetime]::UtcNow -ge $deadline) {
            $script:BackendExitStatus = 1
            Write-Log "backend did not listen on 127.0.0.1:$TargetPort within $($script:BackendReadyTimeout)s"
            return 1
        }
        Start-Sleep -Milliseconds 100
    }
    return 2
}

function Handle-BackendExit {
    param([int]$Status)
    $script:ExitCode = if ($Status -eq 0) { 1 } else { $Status }
    Write-Log "backend exited unexpectedly (status=$Status); stopping proxy (launcher exit=$($script:ExitCode))"
    if ($null -ne $script:ProxyProc) {
        Stop-ManagedProcess -Proc $script:ProxyProc
        $script:ProxyProc.Dispose()
        $script:ProxyProc = $null
    }
    return $false
}

# --- Main entry --------------------------------------------------------------
Initialize-NativeInterop
Resolve-CallerPwd
Resolve-BinDir

[string[]]$rawArgs = @($args)
$idx = 0
$role = $null
$roleExplicit = $false
$firstRoleFlag = $null

while ($idx -lt $rawArgs.Length) {
    $a = $rawArgs[$idx]
    if ($a -eq '--standalone' -or $a -eq '--backend' -or $a -eq '--proxy') {
        $newRole = $a.Substring(2)
        if ($roleExplicit) {
            if ($newRole -ne $role) {
                Stop-WithError "conflicting role flags: $firstRoleFlag and $a (specify at most one of --standalone, --backend, --proxy)" 2
            }
            Stop-WithError "duplicate role flag: $a (specify at most one of --standalone, --backend, --proxy)" 2
        }
        $role = $newRole
        $firstRoleFlag = $a
        $roleExplicit = $true
        $idx++
        continue
    }
    if ($a.StartsWith('--standalone=') -or $a.StartsWith('--backend=') -or $a.StartsWith('--proxy=')) {
        Stop-WithError "$($a.Split('=', 2)[0]) does not accept a value" 2
    }
    if ($a -eq '-h' -or $a -eq '--help') {
        if (-not $roleExplicit) {
            Show-Usage
            exit 0
        }
        break
    }
    if ($a.StartsWith('-h=') -or $a.StartsWith('--help=')) {
        if (-not $roleExplicit) {
            Stop-WithError "$($a.Split('=', 2)[0]) does not accept a value" 2
        }
        break
    }
    break
}

[string[]]$restArgs = if ($idx -lt $rawArgs.Length) { $rawArgs[$idx..($rawArgs.Length - 1)] } else { @() }

if ($null -eq $role) {
    $gate = $env:BEICHEN_EDGE_GATE
    if ($null -eq $gate -or $gate -eq '' -or $gate -ceq '1' -or $gate -ceq 'true' -or $gate -ceq 'TRUE' -or $gate -ceq 'yes' -or $gate -ceq 'YES') {
        $role = 'standalone'
    } elseif ($gate -ceq '0' -or $gate -ceq 'false' -or $gate -ceq 'FALSE' -or $gate -ceq 'no' -or $gate -ceq 'NO') {
        $role = 'backend'
    } else {
        Stop-WithError 'invalid BEICHEN_EDGE_GATE value (expected 1|true|yes or 0|false|no)' 2
    }
}

function Test-DirectRoleEula {
    param(
        [string]$Role,
        [string[]]$Rest
    )
    $acceptEula = $false
    $workDirArg = $null
    $configArg = $null
    $skipNext = $false
    $expectKind = $null

    for ($k = 0; $k -lt $Rest.Length; $k++) {
        $arg = $Rest[$k]
        if ($skipNext) {
            if ($expectKind -eq 'work-dir') { $workDirArg = $arg }
            elseif ($expectKind -eq 'config') { $configArg = $arg }
            $skipNext = $false
            $expectKind = $null
            continue
        }
        if ($arg -eq '--') { break }
        if ($arg -eq '-h' -or $arg -eq '--help') { return }
        if ($arg -eq '--accept-eula') { $acceptEula = $true; continue }
        if ($Role -eq 'backend' -and ($arg -eq '--generate-config' -or $arg -eq '--generate-gate-config')) { return }
        if ($arg -eq '--work-dir') {
            $skipNext = $true; $expectKind = 'work-dir'; continue
        }
        if ($arg.StartsWith('--work-dir=')) {
            $workDirArg = $arg.Substring('--work-dir='.Length); continue
        }
        if ($arg -eq '--config') {
            $skipNext = $true; $expectKind = 'config'; continue
        }
        if ($arg.StartsWith('--config=')) {
            $configArg = $arg.Substring('--config='.Length); continue
        }
    }

    if ($acceptEula) { return }

    $dirs = [System.Collections.Generic.List[string]]::new()
    if ($Role -eq 'proxy') {
        if (-not [string]::IsNullOrEmpty($configArg)) {
            $cfgAbs = Resolve-AbsPath $configArg
            $cfgDir = [System.IO.Path]::GetDirectoryName($cfgAbs)
            if (-not [string]::IsNullOrEmpty($cfgDir)) { $dirs.Add($cfgDir) }
        }
        if (-not [string]::IsNullOrEmpty($workDirArg)) {
            $wdAbs = Resolve-AbsPath $workDirArg
            if (-not $dirs.Contains($wdAbs)) { $dirs.Add($wdAbs) }
        }
        if ($dirs.Count -eq 0) {
            $dirs.Add($script:CallerPwd)
        }
    } else {
        $wdAbs = if (-not [string]::IsNullOrEmpty($workDirArg)) { Resolve-AbsPath $workDirArg } else { $script:CallerPwd }
        $dirs.Add($wdAbs)
    }

    foreach ($dir in $dirs) {
        Test-OrCreateEula -WorkDir $dir -AcceptEula $false -CheckConfig $true
    }
}

if ($role -eq 'backend' -or $role -eq 'proxy') {
    $flagName = "--$role"
    $binName = if ($role -eq 'backend') { 'xbeichen' } else { 'xbeichen_proxy' }
    Test-DirectRoleConflict -RoleFlag $flagName -Rest $restArgs
    Test-DirectRoleEula -Role $role -Rest $restArgs
    $targetBin = Require-Bin $binName
    $psi = New-ProcessStartInfo -FilePath $targetBin -Arguments $restArgs
    $proc = [System.Diagnostics.Process]::Start($psi)
    if ($null -eq $proc) {
        Stop-WithError "failed to launch $targetBin" 1
    }
    try {
        $proc.WaitForExit()
        exit $proc.ExitCode
    } finally {
        $proc.Dispose()
    }
}

# --- Standalone argument parsing --------------------------------------------
$WorkDir = '.'
$VanillaData = $null
$VanillaDataExplicit = $false
$BindIp = '0.0.0.0'
$Port = '25565'
$BackendPort = '25566'
$OnlineMode = 'true'
$ServerConfig = $null
$ProxyConfig = $null
$ProxyConfigExplicit = $false
$AcceptEula = $false
$CheckConfig = $false
$BackendExtra = [System.Collections.Generic.List[string]]::new()

$seenWorkDir = $false; $seenBind = $false; $seenPort = $false; $seenBackendPort = $false
$seenOnline = $false; $seenConfig = $false; $seenProxyConfig = $false; $seenVanilla = $false

$i = 0
while ($i -lt $restArgs.Length) {
    $raw = $restArgs[$i]
    if ($raw -eq '--') {
        $i++
        break
    }
    $flag = $raw
    $inline = ''
    $hasEq = $false
    $eqIdx = $raw.IndexOf('=')
    if ($eqIdx -ge 0) {
        $flag = $raw.Substring(0, $eqIdx)
        $inline = $raw.Substring($eqIdx + 1)
        $hasEq = $true
    }
    $takeVal = {
        param([string]$FlagName)
        if ($hasEq) {
            $v = $inline
            $step = 1
        } elseif (($i + 1) -lt $restArgs.Length) {
            $v = $restArgs[$i + 1]
            $step = 2
            if ($v.StartsWith('-')) { Stop-WithError "$FlagName requires a value (got $v)" 2 }
        } else {
            Stop-WithError "$FlagName requires a value" 2
        }
        if ([string]::IsNullOrEmpty($v) -or (Test-HasCtrl $v)) {
            Stop-WithError "invalid value for $FlagName" 2
        }
        return @{ Value = $v; Step = $step }
    }

    switch -Exact ($flag) {
        '-h' { if ($hasEq) { Stop-WithError "$flag does not accept a value" 2 }; Show-Usage; exit 0 }
        '--help' { if ($hasEq) { Stop-WithError "$flag does not accept a value" 2 }; Show-Usage; exit 0 }
        '--accept-eula' { if ($hasEq) { Stop-WithError "$flag does not accept a value" 2 }; $AcceptEula = $true; $i++ }
        '--check-config' { if ($hasEq) { Stop-WithError "$flag does not accept a value" 2 }; $CheckConfig = $true; $i++ }
        '--work-dir' {
            if ($seenWorkDir) { Stop-WithError "duplicate $flag" 2 }
            $r = & $takeVal $flag; $WorkDir = $r.Value; $seenWorkDir = $true; $i += $r.Step
        }
        '--vanilla-data' {
            if ($seenVanilla) { Stop-WithError "duplicate $flag" 2 }
            $r = & $takeVal $flag; $VanillaData = $r.Value; $VanillaDataExplicit = $true; $seenVanilla = $true; $i += $r.Step
        }
        '--bind' {
            if ($seenBind) { Stop-WithError "duplicate $flag" 2 }
            $r = & $takeVal $flag; $BindIp = $r.Value; $seenBind = $true; $i += $r.Step
        }
        '--port' {
            if ($seenPort) { Stop-WithError "duplicate $flag" 2 }
            $r = & $takeVal $flag; $Port = $r.Value; $seenPort = $true; $i += $r.Step
        }
        '--backend-port' {
            if ($seenBackendPort) { Stop-WithError "duplicate $flag" 2 }
            $r = & $takeVal $flag; $BackendPort = $r.Value; $seenBackendPort = $true; $i += $r.Step
        }
        '--online-mode' {
            if ($seenOnline) { Stop-WithError "duplicate $flag" 2 }
            $r = & $takeVal $flag; $OnlineMode = $r.Value.ToLowerInvariant(); $seenOnline = $true; $i += $r.Step
        }
        '--config' {
            if ($seenConfig) { Stop-WithError "duplicate $flag" 2 }
            $r = & $takeVal $flag; $ServerConfig = $r.Value; $seenConfig = $true; $i += $r.Step
        }
        '--proxy-config' {
            if ($seenProxyConfig) { Stop-WithError "duplicate $flag" 2 }
            $r = & $takeVal $flag; $ProxyConfig = $r.Value; $ProxyConfigExplicit = $true; $seenProxyConfig = $true; $i += $r.Step
        }
        { $_ -in @('--standalone', '--backend', '--proxy') } {
            if ($hasEq) { Stop-WithError "$flag does not accept a value" 2 }
            if ($roleExplicit) {
                if ($flag -ne "--$role") {
                    Stop-WithError "conflicting role flags: $firstRoleFlag and $flag (specify at most one of --standalone, --backend, --proxy)" 2
                }
                Stop-WithError "duplicate role flag: $flag (specify at most one of --standalone, --backend, --proxy)" 2
            }
            Stop-WithError "role flag $flag must be placed first (cannot combine with standalone options)" 2
        }
        { $_ -in @(
            '--backend-bind','--forwarding','--velocity-secret','--velocity-secret-file',
            '--generate-config','--generate-gate-config','--extract','--extract-eula',
            '--supervise','--supervised','--no-supervise','--worker','--control-fd','--takeover-fd','--hot-standby',
            '--out','--jar','--http-test-loopback'
        ) } {
            Stop-WithError "option $flag is not permitted in standalone mode" 2
        }
        default {
            if (Test-HasCtrl $flag) { Stop-WithError 'unknown standalone option contains control characters' 2 }
            if ($hasEq) { Stop-WithError "unknown standalone option: $flag=<redacted>" 2 }
            Stop-WithError "unknown standalone option: $flag" 2
        }
    }
}

# Validate safe backend passthrough flags after `--`.
$safeValFlags = @(
    '--world-dir','--generator','--worldgen','--seed','--dimension','--view-distance','--simulation-distance',
    '--difficulty','--gamemode','--pvp','--white-list','--spawn-protection',
    '--paper-per-player-mob-spawns','--paper-shield-blocking-delay','--paper-allow-player-cramming-damage',
    '--motd','--compression','--max-players','--threads','--max-ticks','--plugin','--plugin-dir',
    '--native-plugin-dir','--native-plugin','--rcon-port','--profiler-port','--replay-dir'
)
$safeBoolFlags = @('--tui','--enable-demo-static','--native-plugins','--profiler','nogui','--nogui','-nogui')
$disallowedBackendFlags = @(
    '--bind','--port','--backend-bind','--backend-port','--forwarding','--velocity-secret','--velocity-secret-file',
    '--online-mode','--work-dir','--config','--proxy-config','--vanilla-data','--accept-eula',
    '--standalone','--backend','--proxy','--supervise','--supervised','--no-supervise','--worker',
    '--control-fd','--takeover-fd','--hot-standby','--generate-config','--generate-gate-config',
    '--extract','--extract-eula','--out','--jar','--http-test-loopback','-h','--help'
)

while ($i -lt $restArgs.Length) {
    $raw = $restArgs[$i]
    $flag = $raw
    $inline = ''
    $hasEq = $false
    $eqIdx = $raw.IndexOf('=')
    if ($eqIdx -ge 0) {
        $flag = $raw.Substring(0, $eqIdx)
        $inline = $raw.Substring($eqIdx + 1)
        $hasEq = $true
    }
    if ($safeValFlags -contains $flag) {
        if ($hasEq) {
            $val = $inline
            $i++
        } elseif (($i + 1) -lt $restArgs.Length) {
            $val = $restArgs[$i + 1]
            $i += 2
        } else {
            Stop-WithError "backend arg $flag requires a value" 2
        }
        if ((Test-HasCtrl $val) -or ([string]::IsNullOrEmpty($val) -and $flag -ne '--motd')) {
            Stop-WithError "invalid value for backend arg $flag" 2
        }
        if (-not $hasEq -and ($val.StartsWith('--') -or $val -eq '-nogui')) {
            Stop-WithError "backend arg $flag cannot consume flag $val as its value (use ${flag}=${val} if literal)" 2
        }
        if ($hasEq) {
            $BackendExtra.Add("${flag}=${val}")
        } else {
            $BackendExtra.Add($flag)
            $BackendExtra.Add($val)
        }
    } elseif ($safeBoolFlags -contains $flag) {
        if ($hasEq) { Stop-WithError "backend flag $flag does not accept a value" 2 }
        $BackendExtra.Add($flag)
        $i++
    } elseif ($flag -eq '--rcon-password') {
        Stop-WithError 'pass RCON password via --config server.toml, not command-line arguments' 2
    } elseif ($disallowedBackendFlags -contains $flag) {
        Stop-WithError "backend arg $flag is not permitted in standalone passthrough" 2
    } else {
        if (Test-HasCtrl $flag) { Stop-WithError 'disallowed backend arg contains control characters' 2 }
        if ($hasEq) { Stop-WithError "disallowed backend arg: $flag=<redacted>" 2 }
        Stop-WithError "disallowed backend arg: $flag" 2
    }
}

if (-not (Test-ValidIPv4 $BindIp)) { Stop-WithError "invalid --bind IPv4 address: $BindIp" 2 }
if (-not (Test-ValidPort $Port)) { Stop-WithError "invalid --port (expected 1..65535): $Port" 2 }
if (-not (Test-ValidPort $BackendPort)) { Stop-WithError "invalid --backend-port (expected 1..65535): $BackendPort" 2 }
if ([int]$Port -eq [int]$BackendPort) { Stop-WithError '--port and --backend-port must differ (self-loop)' 2 }
if ($OnlineMode -ne 'true' -and $OnlineMode -ne 'false') {
    Stop-WithError 'invalid --online-mode (expected true or false)' 2
}
if ($OnlineMode -eq 'false' -and $BindIp -ne '127.0.0.1') {
    Stop-WithError '--online-mode false is only allowed with --bind 127.0.0.1' 2
}

$respawnRaw = if ($null -eq $env:BEICHEN_GATE_BACKEND_RESPAWN) { '0' } else { $env:BEICHEN_GATE_BACKEND_RESPAWN }
if ($respawnRaw -cin @('1','true','TRUE','yes','YES')) {
    Stop-WithError 'BEICHEN_GATE_BACKEND_RESPAWN=1 is not supported (silent backend respawn is disabled; use Local\BeichenMC.RestartBackend.<PID> for deliberate restarts)' 2
} elseif ($respawnRaw -cnotin @('0','false','FALSE','no','NO')) {
    Stop-WithError 'invalid BEICHEN_GATE_BACKEND_RESPAWN (expected 0)' 2
}

$maxQuickRaw = if ($null -eq $env:BEICHEN_GATE_BACKEND_MAX_QUICK_EXITS) { '5' } else { $env:BEICHEN_GATE_BACKEND_MAX_QUICK_EXITS }
$stableSecsRaw = if ($null -eq $env:BEICHEN_GATE_BACKEND_STABLE_SECS) { '30' } else { $env:BEICHEN_GATE_BACKEND_STABLE_SECS }
if (-not (Test-ValidUInt $maxQuickRaw)) { Stop-WithError 'BEICHEN_GATE_BACKEND_MAX_QUICK_EXITS must be a non-negative integer' 2 }
if (-not (Test-ValidUInt $stableSecsRaw)) { Stop-WithError 'BEICHEN_GATE_BACKEND_STABLE_SECS must be a non-negative integer' 2 }

# Resolve work-dir and optional paths (never mutating disk on --check-config).
$WorkDirAbs = Resolve-AbsPath $WorkDir
if ($CheckConfig) {
    if (-not [System.IO.Directory]::Exists($WorkDirAbs)) {
        Stop-WithError "work-dir not found: $WorkDirAbs" 2
    }
} else {
    try {
        [void][System.IO.Directory]::CreateDirectory($WorkDirAbs)
    } catch {
        Stop-WithError "cannot create work-dir: $WorkDirAbs" 1
    }
}
Assert-NoReparseTraversal -Path $WorkDirAbs -Label 'work-dir'

if ($VanillaDataExplicit) {
    $VanillaDataAbs = Resolve-AbsPath $VanillaData
    if (-not [System.IO.Directory]::Exists($VanillaDataAbs)) {
        Stop-WithError "vanilla-data directory not found: $VanillaDataAbs" 2
    }
    Assert-NoReparseTraversal -Path $VanillaDataAbs -Label 'vanilla-data'
} else {
    $VanillaDataAbs = [System.IO.Path]::Combine($WorkDirAbs, 'vanilla-data')
}

if ($null -ne $ServerConfig) {
    if ($ServerConfig.EndsWith('\') -or $ServerConfig.EndsWith('/')) {
        Stop-WithError "--config must name a file: $ServerConfig" 2
    }
    $ServerConfig = Resolve-AbsPath $ServerConfig
    Assert-NoReparseTraversal -Path $ServerConfig -Label '--config'
    if (-not [System.IO.File]::Exists($ServerConfig)) {
        Stop-WithError "--config must be a readable regular non-symlink file: $ServerConfig" 2
    }
}

$SecretFile = [System.IO.Path]::Combine($WorkDirAbs, 'forwarding.secret')
if ($ProxyConfigExplicit) {
    if ($ProxyConfig.EndsWith('\') -or $ProxyConfig.EndsWith('/')) {
        Stop-WithError "--proxy-config must name a file: $ProxyConfig" 2
    }
    $ProxyConfig = Resolve-AbsPath $ProxyConfig
} else {
    $ProxyConfig = [System.IO.Path]::Combine($WorkDirAbs, 'proxy.toml')
}

if (Test-HasCtrl $SecretFile) { Stop-WithError 'secret file path contains control characters' 2 }
if (Test-HasCtrl $ProxyConfig) { Stop-WithError 'proxy config path contains control characters' 2 }

# Validate EULA (read-only on --check-config) and read-only config preconditions before checking binaries.
Test-OrCreateEula -WorkDir $WorkDirAbs -AcceptEula $AcceptEula -CheckConfig $CheckConfig
$proxyDir = [System.IO.Path]::GetDirectoryName($ProxyConfig)
if ($proxyDir -ne $WorkDirAbs) {
    # Never create files in a separate operator-owned configuration directory.
    Test-OrCreateEula -WorkDir $proxyDir -AcceptEula $AcceptEula -CheckConfig $true
}
if ($CheckConfig) {
    Initialize-SecretFile -Path $SecretFile -WorkDir $WorkDirAbs -CheckConfig $true
    Initialize-ProxyConfig -Path $ProxyConfig -WorkDir $WorkDirAbs -BindIp $BindIp -Port $Port -BackendPort $BackendPort -OnlineMode $OnlineMode -SecretFile $SecretFile -Explicit $ProxyConfigExplicit -CheckConfig $true
}

$BackendBin = Require-Bin 'xbeichen'
$ProxyBin = Require-Bin 'xbeichen_proxy'

if (-not $CheckConfig) {
    Initialize-SecretFile -Path $SecretFile -WorkDir $WorkDirAbs -CheckConfig $false
    Initialize-ProxyConfig -Path $ProxyConfig -WorkDir $WorkDirAbs -BindIp $BindIp -Port $Port -BackendPort $BackendPort -OnlineMode $OnlineMode -SecretFile $SecretFile -Explicit $ProxyConfigExplicit -CheckConfig $false
}

$StandaloneEnv = @{
    'BEICHEN_STANDALONE_BIND'        = "${BindIp}:${Port}"
    'BEICHEN_STANDALONE_BACKEND'     = "127.0.0.1:${BackendPort}"
    'BEICHEN_STANDALONE_SECRET_FILE' = $SecretFile
    'BEICHEN_STANDALONE_ONLINE'      = $OnlineMode
}

if ($CheckConfig) {
    if (-not (Invoke-ProxyCheck -ProxyBin $ProxyBin -ProxyConfig $ProxyConfig -VanillaData $VanillaDataAbs -StandaloneEnv $StandaloneEnv -QuietStdout $false)) {
        Stop-WithError "proxy configuration check failed for $ProxyConfig" 1
    }
    exit 0
}
if (-not (Invoke-ProxyCheck -ProxyBin $ProxyBin -ProxyConfig $ProxyConfig -VanillaData $VanillaDataAbs -StandaloneEnv $StandaloneEnv -QuietStdout $true)) {
    Stop-WithError "proxy configuration check failed for $ProxyConfig" 1
}

# Build child argument arrays (paths only — never secret bytes in argv/env/logs).
$BackendArgs = [System.Collections.Generic.List[string]]::new()
@(
    '--work-dir', $WorkDirAbs,
    '--bind', '127.0.0.1',
    '--port', $BackendPort,
    '--forwarding', 'modern',
    '--velocity-secret-file', $SecretFile,
    '--online-mode', 'false'
) | ForEach-Object { $BackendArgs.Add($_) }
if ($null -ne $ServerConfig) {
    $BackendArgs.Add('--config'); $BackendArgs.Add($ServerConfig)
}
if ($VanillaDataExplicit -or [System.IO.Directory]::Exists($VanillaDataAbs) -or [System.IO.File]::Exists($VanillaDataAbs)) {
    $BackendArgs.Add('--vanilla-data'); $BackendArgs.Add($VanillaDataAbs)
}
if ($AcceptEula) {
    $BackendArgs.Add('--accept-eula')
}
foreach ($extra in $BackendExtra) {
    $BackendArgs.Add($extra)
}

$ProxyArgs = [System.Collections.Generic.List[string]]::new()
@('--config', $ProxyConfig, '--data-dir', $VanillaDataAbs) | ForEach-Object { $ProxyArgs.Add($_) }
if ($AcceptEula) {
    $ProxyArgs.Add('--accept-eula')
}

# --- Child supervision (Kill-On-Close Job Object + named events) ------------
try {
    $script:Job = [BeichenWin32.JobObject]::new()
    $script:ReloadEvent = [System.Threading.EventWaitHandle]::new($false, [System.Threading.EventResetMode]::AutoReset, "Local\BeichenMC.Reload.$PID")
    $script:RestartBackendEvent = [System.Threading.EventWaitHandle]::new($false, [System.Threading.EventResetMode]::AutoReset, "Local\BeichenMC.RestartBackend.$PID")
    $script:Supervising = $true

    $script:CancelHandler = [System.ConsoleCancelEventHandler]{
        param($sender, $eventArgs)
        $eventArgs.Cancel = $true
        if ($script:ShuttingDown) {
            Write-Log 'second termination signal; terminating job object'
            if ($null -ne $script:Job) { $script:Job.Terminate(1) }
            return
        }
        $script:ShuttingDown = $true
        $script:UserRequestedShutdown = $true
        Write-Log 'termination signal; stopping proxy and backend'
    }
    [Console]::add_CancelKeyPress($script:CancelHandler)

    $script:ExitHandler = [System.EventHandler]{
        if ($script:Supervising -and -not $script:ShuttingDown) {
            $script:ShuttingDown = $true
            $script:UserRequestedShutdown = $true
        }
        if ($null -ne $script:Job) {
            $script:Job.Dispose()
            $script:Job = $null
        }
    }
    [AppDomain]::CurrentDomain.add_ProcessExit($script:ExitHandler)

    if (-not $script:ShuttingDown) {
        Start-BackendProcess -BackendBin $BackendBin -BackendArgs $BackendArgs.ToArray()
        $readyRc = Wait-BackendReady -TargetPort ([int]$BackendPort)
        if ($readyRc -eq 1 -and -not $script:ShuttingDown) {
            $script:ExitCode = if ($script:BackendExitStatus -eq 0) { 1 } else { $script:BackendExitStatus }
            Write-Log "backend failed before becoming healthy (status=$($script:ExitCode)); not starting proxy and not restarting"
            if ($null -ne $script:BackendProc) {
                Stop-ManagedProcess -Proc $script:BackendProc
                $script:BackendProc.Dispose()
                $script:BackendProc = $null
            }
        } elseif ($readyRc -eq 0 -and -not $script:ShuttingDown) {
            Start-ProxyProcess -ProxyBin $ProxyBin -ProxyArgs $ProxyArgs.ToArray() -StandaloneEnv $StandaloneEnv
        }
    }

    while ($true) {
        if ($script:ShuttingDown) {
            if ($null -ne $script:ProxyProc) {
                Stop-ManagedProcess -Proc $script:ProxyProc
                $script:ProxyProc.Dispose()
                $script:ProxyProc = $null
            }
            if ($null -ne $script:BackendProc) {
                Stop-ManagedProcess -Proc $script:BackendProc
                $script:BackendProc.Dispose()
                $script:BackendProc = $null
            }
            if ($script:UserRequestedShutdown) { $script:ExitCode = 0 }
            break
        }
        if ($null -ne $script:ReloadEvent -and $script:ReloadEvent.WaitOne(0)) {
            Write-Log 'reload event signaled; validating proxy config before restart'
            if (Invoke-ProxyCheck -ProxyBin $ProxyBin -ProxyConfig $ProxyConfig -VanillaData $VanillaDataAbs -StandaloneEnv $StandaloneEnv -QuietStdout $true) {
                if ($null -ne $script:ProxyProc) {
                    Stop-ManagedProcess -Proc $script:ProxyProc
                    $script:ProxyProc.Dispose()
                    $script:ProxyProc = $null
                }
                if (-not $script:ShuttingDown) {
                    Start-ProxyProcess -ProxyBin $ProxyBin -ProxyArgs $ProxyArgs.ToArray() -StandaloneEnv $StandaloneEnv
                }
            } else {
                Write-Log "reload rejected: proxy configuration check failed for $ProxyConfig; keeping existing proxy running"
            }
        }
        if ($null -ne $script:RestartBackendEvent -and $script:RestartBackendEvent.WaitOne(0)) {
            Write-Log 'backend restart event signaled; restarting backend'
            if ($null -ne $script:BackendProc) {
                Stop-ManagedProcess -Proc $script:BackendProc
                $script:BackendProc.Dispose()
                $script:BackendProc = $null
            }
            if (-not $script:ShuttingDown) {
                Start-BackendProcess -BackendBin $BackendBin -BackendArgs $BackendArgs.ToArray()
                $readyRc = Wait-BackendReady -TargetPort ([int]$BackendPort)
                if ($readyRc -eq 1 -and -not $script:ShuttingDown) {
                    $script:ExitCode = if ($script:BackendExitStatus -eq 0) { 1 } else { $script:BackendExitStatus }
                    Write-Log "backend failed after requested restart (status=$($script:ExitCode)); stopping proxy"
                    if ($null -ne $script:ProxyProc) {
                        Stop-ManagedProcess -Proc $script:ProxyProc
                        $script:ProxyProc.Dispose()
                        $script:ProxyProc = $null
                    }
                    break
                }
            }
        }
        if ($null -ne $script:ProxyProc -and $script:ProxyProc.HasExited) {
            $proxyExit = $script:ProxyProc.ExitCode
            $script:ExitCode = if ($script:UserRequestedShutdown) { 0 } elseif ($proxyExit -eq 0) { 1 } else { $proxyExit }
            $script:ProxyProc.Dispose()
            $script:ProxyProc = $null
            Write-Log "proxy exited status=$proxyExit; stopping backend (launcher exit=$($script:ExitCode))"
            if ($null -ne $script:BackendProc) {
                Stop-ManagedProcess -Proc $script:BackendProc
                $script:BackendProc.Dispose()
                $script:BackendProc = $null
            }
            break
        }
        if ($null -ne $script:BackendProc -and $script:BackendProc.HasExited) {
            $backendStatus = $script:BackendProc.ExitCode
            $script:BackendProc.Dispose()
            $script:BackendProc = $null
            if ($script:ShuttingDown) { continue }
            [void](Handle-BackendExit -Status $backendStatus)
            break
        }
        if ($null -eq $script:ProxyProc -and $null -eq $script:BackendProc) {
            break
        }
        Start-Sleep -Milliseconds 100
    }
} finally {
    if ($null -ne $script:CancelHandler) {
        try { [Console]::remove_CancelKeyPress($script:CancelHandler) } catch { }
    }
    if ($null -ne $script:ExitHandler) {
        try { [AppDomain]::CurrentDomain.remove_ProcessExit($script:ExitHandler) } catch { }
    }
    if ($null -ne $script:CleanupTmp -and [System.IO.File]::Exists($script:CleanupTmp)) {
        try { [System.IO.File]::Delete($script:CleanupTmp) } catch { }
    }
    if ($null -ne $script:ProxyProc) {
        Stop-ManagedProcess -Proc $script:ProxyProc
        $script:ProxyProc.Dispose()
        $script:ProxyProc = $null
    }
    if ($null -ne $script:BackendProc) {
        Stop-ManagedProcess -Proc $script:BackendProc
        $script:BackendProc.Dispose()
        $script:BackendProc = $null
    }
    if ($null -ne $script:Job) {
        $script:Job.Dispose()
        $script:Job = $null
    }
    if ($null -ne $script:ReloadEvent) { $script:ReloadEvent.Dispose(); $script:ReloadEvent = $null }
    if ($null -ne $script:RestartBackendEvent) { $script:RestartBackendEvent.Dispose(); $script:RestartBackendEvent = $null }
}

if ($script:UserRequestedShutdown) { $script:ExitCode = 0 }
Write-Log "exiting status=$($script:ExitCode)"
exit $script:ExitCode
