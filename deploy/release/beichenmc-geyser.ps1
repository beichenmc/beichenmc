#Requires -Version 7.0
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Usage = 'Usage: beichenmc-geyser --work-dir DIR [--java PATH]'

function Fail([string]$Message) {
    [Console]::Error.WriteLine("beichenmc-geyser: $Message")
    exit 2
}

$WorkDir = $null
$JavaArg = $null

$i = 0
while ($i -lt $args.Count) {
    $tok = [string]$args[$i]
    switch ($tok) {
        { $_ -eq '-h' -or $_ -eq '--help' } {
            [Console]::Out.WriteLine($Usage)
            [Console]::Out.WriteLine('Run optional operator-provided Geyser Standalone with Java 21+ (default: java on PATH).')
            [Console]::Out.WriteLine('Supply regular, non-symlink/reparse Geyser-Standalone.jar (PK0304 magic) and config.yml (nonempty YAML mapping) in DIR.')
            [Console]::Out.WriteLine('Requires Python 3 with PyYAML in a standard install location (isolated mode; PATH is not searched for python).')
            [Console]::Out.WriteLine('Nothing is downloaded or modified.')
            exit 0
        }
        { $_ -eq '--work-dir' -or $_ -eq '-WorkDir' } {
            if ($i + 1 -ge $args.Count) { Fail $Usage }
            $val = [string]$args[$i + 1]
            if ([string]::IsNullOrEmpty($val) -or $val.StartsWith('-')) { Fail $Usage }
            if ($null -ne $WorkDir) { Fail 'duplicate --work-dir' }
            $WorkDir = $val
            $i += 2
        }
        { $_ -eq '--java' -or $_ -eq '-Java' } {
            if ($i + 1 -ge $args.Count) { Fail $Usage }
            $val = [string]$args[$i + 1]
            if ([string]::IsNullOrEmpty($val) -or $val.StartsWith('-')) { Fail $Usage }
            if ($null -ne $JavaArg) { Fail 'duplicate --java' }
            $JavaArg = $val
            $i += 2
        }
        default {
            Fail $Usage
        }
    }
}

if ([string]::IsNullOrEmpty($WorkDir)) {
    Fail $Usage
}

function Assert-RegularNonEmptyFile([string]$Path, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        Fail "supply a readable, nonempty $Label in --work-dir"
    }
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
        Fail "$Label must not be a symlink or reparse point"
    }
    if ($item.Length -le 0) {
        Fail "supply a readable, nonempty $Label in --work-dir"
    }
    try {
        $fs = [System.IO.File]::Open($item.FullName, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
        $fs.Dispose()
    } catch {
        Fail "supply a readable, nonempty $Label in --work-dir"
    }
}

# Resolve Java before changing working directory.
$JavaExe = $null
if ([string]::IsNullOrEmpty($JavaArg)) {
    $cmd = Get-Command -Name 'java' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $cmd -or [string]::IsNullOrEmpty($cmd.Source)) {
        Fail 'Java not found; supply --java PATH'
    }
    $JavaExe = $cmd.Source
} else {
    if ([System.IO.Path]::IsPathRooted($JavaArg) -or $JavaArg.Contains('\') -or $JavaArg.Contains('/')) {
        $JavaExe = [System.IO.Path]::GetFullPath($JavaArg, (Get-Location).ProviderPath)
    } else {
        $cmd = Get-Command -Name $JavaArg -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($null -eq $cmd -or [string]::IsNullOrEmpty($cmd.Source)) {
            Fail 'Java not found; supply --java PATH'
        }
        $JavaExe = $cmd.Source
    }
}

if (-not (Test-Path -LiteralPath $JavaExe -PathType Leaf)) {
    Fail 'Java executable not found; supply --java PATH'
}
$javaItem = Get-Item -LiteralPath $JavaExe -Force
if ($javaItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
    Fail 'Java path must not be a symlink or reparse point'
}
$JavaExe = $javaItem.FullName

# Resolve and validate operator work directory without following symlinks.
$resolvedWorkDir = [System.IO.Path]::GetFullPath($WorkDir, (Get-Location).ProviderPath)
if (-not (Test-Path -LiteralPath $resolvedWorkDir -PathType Container)) {
    Fail 'cannot enter --work-dir'
}
$workItem = Get-Item -LiteralPath $resolvedWorkDir -Force
if ($workItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
    Fail '--work-dir must not be a symlink or reparse point'
}

function Find-TrustedPython {
    $candidates = @()
    if ($IsWindows) {
        if (-not [string]::IsNullOrEmpty($env:SystemRoot)) {
            $pyLauncher = Join-Path $env:SystemRoot 'py.exe'
            if (Test-Path -LiteralPath $pyLauncher -PathType Leaf) {
                $item = Get-Item -LiteralPath $pyLauncher -Force
                if (-not ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
                    return @{ Exe = $item.FullName; PrefixArgs = @('-3', '-I') }
                }
            }
        }
        $roots = @()
        if (-not [string]::IsNullOrEmpty($env:ProgramFiles)) { $roots += $env:ProgramFiles }
        if (-not [string]::IsNullOrEmpty(${env:ProgramFiles(x86)})) { $roots += ${env:ProgramFiles(x86)} }
        if (-not [string]::IsNullOrEmpty($env:LocalAppData)) {
            $roots += (Join-Path $env:LocalAppData 'Programs\Python')
        }
        foreach ($root in $roots) {
            if (Test-Path -LiteralPath $root -PathType Container) {
                $dirs = Get-ChildItem -LiteralPath $root -Directory -Filter 'Python3*' -ErrorAction SilentlyContinue |
                    Sort-Object -Property Name -Descending
                foreach ($dir in $dirs) {
                    $exe = Join-Path $dir.FullName 'python.exe'
                    if (Test-Path -LiteralPath $exe -PathType Leaf) {
                        $item = Get-Item -LiteralPath $exe -Force
                        if (-not ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
                            $candidates += $item.FullName
                        }
                    }
                }
            }
        }
    } else {
        foreach ($p in @('/usr/bin/python3', '/usr/local/bin/python3')) {
            if (Test-Path -LiteralPath $p -PathType Leaf) {
                $candidates += $p
            }
        }
    }
    if ($candidates.Count -gt 0) {
        return @{ Exe = $candidates[0]; PrefixArgs = @('-I') }
    }
    return $null
}

$jarPath = Join-Path $workItem.FullName 'Geyser-Standalone.jar'
$cfgPath = Join-Path $workItem.FullName 'config.yml'
Assert-RegularNonEmptyFile -Path $jarPath -Label 'Geyser-Standalone.jar'
Assert-RegularNonEmptyFile -Path $cfgPath -Label 'config.yml'

$pythonInfo = Find-TrustedPython
if ($null -eq $pythonInfo) {
    Fail 'Python 3 with PyYAML is required in a standard install location (PATH is not searched) to validate inputs'
}

$validator = @'
import os, stat, sys

try:
    import yaml
except Exception:
    sys.stderr.write("PyYAML is required to validate config.yml\n")
    sys.exit(2)

REPARSE_POINT = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)

def open_regular(name):
    try:
        st_l = os.lstat(name)
    except OSError:
        return None
    if stat.S_ISLNK(st_l.st_mode):
        return None
    if getattr(st_l, "st_file_attributes", 0) & REPARSE_POINT:
        return None
    if not stat.S_ISREG(st_l.st_mode) or st_l.st_size <= 0:
        return None
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(name, flags)
    except OSError:
        return None
    try:
        st_f = os.fstat(fd)
        if not stat.S_ISREG(st_f.st_mode) or st_f.st_size <= 0:
            os.close(fd)
            return None
        if st_f.st_dev != st_l.st_dev or st_f.st_ino != st_l.st_ino:
            os.close(fd)
            return None
        return fd
    except Exception:
        os.close(fd)
        return None

jar_fd = open_regular(sys.argv[1])
if jar_fd is None:
    sys.stderr.write("Geyser-Standalone.jar must be a readable, nonempty regular file\n")
    sys.exit(2)
try:
    magic = os.read(jar_fd, 4)
finally:
    os.close(jar_fd)
if magic != b"PK\x03\x04":
    sys.stderr.write("Geyser-Standalone.jar is not a valid JAR (missing PK0304 magic)\n")
    sys.exit(2)

cfg_fd = open_regular(sys.argv[2])
if cfg_fd is None:
    sys.stderr.write("config.yml must be a readable, nonempty regular file\n")
    sys.exit(2)
try:
    chunks = []
    while True:
        chunk = os.read(cfg_fd, 65536)
        if not chunk:
            break
        chunks.append(chunk)
    raw = b"".join(chunks)
finally:
    os.close(cfg_fd)

try:
    text = raw.decode("utf-8")
except UnicodeDecodeError:
    sys.stderr.write("config.yml must be valid UTF-8 YAML\n")
    sys.exit(2)

try:
    doc = yaml.safe_load(text)
except Exception:
    sys.stderr.write("config.yml is not valid YAML\n")
    sys.exit(2)

if not isinstance(doc, dict) or len(doc) == 0:
    sys.stderr.write("config.yml must parse to a nonempty YAML mapping\n")
    sys.exit(2)
'@

$pyArgs = @($pythonInfo.PrefixArgs) + @('-c', $validator, $jarPath, $cfgPath)
$pyOut = & $pythonInfo.Exe @pyArgs 2>&1
if ($LASTEXITCODE -ne 0) {
    $firstLine = ($pyOut | ForEach-Object { [string]$_ } | Where-Object { -not [string]::IsNullOrWhiteSpace($_) } | Select-Object -First 1)
    if ([string]::IsNullOrWhiteSpace($firstLine)) {
        $firstLine = 'input validation failed'
    }
    Fail $firstLine.Trim()
}

$exitCode = 1
Push-Location -LiteralPath $workItem.FullName
try {
    & $JavaExe -jar 'Geyser-Standalone.jar'
    $exitCode = $LASTEXITCODE
} finally {
    Pop-Location
}
exit $exitCode
