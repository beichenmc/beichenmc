[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^\d+\.\d+\.\d+([.-][0-9A-Za-z]+)*$')]
    [string]$Version,

    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[0-9a-f]{64}$')]
    [string]$Sha256,

    [string]$InstallRoot = "",

    [string]$ArchivePath = ""
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Restore-ProofMtimes {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [string]$PayloadRoot,

        [Parameter(Mandatory = $true)]
        [AllowEmptyCollection()]
        [string[]]$ArchiveEntryNames,

        [string]$WrapperPrefix = ""
    )

    if ([string]::IsNullOrWhiteSpace($PayloadRoot)) {
        throw "FAIL: empty payload root"
    }
    $payloadFull = [System.IO.Path]::GetFullPath($PayloadRoot)
    $driveRoot = [System.IO.Path]::GetPathRoot($payloadFull)
    if ($payloadFull.TrimEnd('\', '/') -ceq $driveRoot.TrimEnd('\', '/')) {
        throw "FAIL: refusing unsafe payload root: $payloadFull"
    }
    $rootItem = Get-Item -LiteralPath $payloadFull -Force -ErrorAction Stop
    if (-not $rootItem.PSIsContainer -or ($rootItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
        throw "FAIL: payload root is not a real directory: $payloadFull"
    }

    $sep = [System.IO.Path]::DirectorySeparatorChar
    $payloadPrefix = if ($payloadFull.EndsWith($sep)) { $payloadFull } else { $payloadFull + $sep }

    $mtimesFile = Join-Path $payloadFull ".blood-proof-mtimes"
    $mtimesItem = Get-Item -LiteralPath $mtimesFile -Force -ErrorAction SilentlyContinue
    if ($null -eq $mtimesItem) {
        return
    }
    if ($mtimesItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
        throw "FAIL: refusing symlink/reparse .blood-proof-mtimes"
    }
    if ($mtimesItem.PSIsContainer) {
        throw "FAIL: .blood-proof-mtimes is not a regular file"
    }

    $fileLen = [int64]$mtimesItem.Length
    if ($fileLen -eq 0) {
        throw "FAIL: .blood-proof-mtimes is empty"
    }
    $rem = [int64]0
    $expectedCount = [System.Math]::DivRem($fileLen, [int64]8, [ref]$rem)
    if ($rem -ne 0) {
        throw "FAIL: .blood-proof-mtimes byte length ($fileLen) is not a multiple of 8"
    }

    if (-not [string]::IsNullOrEmpty($WrapperPrefix)) {
        $wrapperName = $WrapperPrefix.TrimEnd('/')
        if ($WrapperPrefix -cnotmatch '^[^/]+/$' -or
            $wrapperName -cmatch '[\p{Cc}\\:]' -or
            $wrapperName -ceq '.' -or
            $wrapperName -ceq '..' -or
            $wrapperName.EndsWith('.') -or
            $wrapperName.EndsWith(' ')) {
            throw "FAIL: unsafe archive wrapper prefix: $WrapperPrefix"
        }
    }

    $proofPrefixPattern = '^share/blood/std-store/k2-std/[0-9a-fA-F]+/proofs/'
    $matched = [System.Collections.Generic.List[string]]::new()
    $seen = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)

    foreach ($rawEntry in $ArchiveEntryNames) {
        if ($null -eq $rawEntry) {
            throw "FAIL: null archive entry name"
        }
        $rel = $rawEntry
        if (-not [string]::IsNullOrEmpty($WrapperPrefix)) {
            if ($rawEntry -ceq $WrapperPrefix) {
                continue
            }
            if (-not $rawEntry.StartsWith($WrapperPrefix, [System.StringComparison]::Ordinal)) {
                throw "FAIL: archive entry outside wrapper prefix '$WrapperPrefix': $rawEntry"
            }
            $rel = $rawEntry.Substring($WrapperPrefix.Length)
        }
        if ($rel.EndsWith('/')) {
            continue
        }
        if ($rel -cnotmatch $proofPrefixPattern) {
            continue
        }
        if ($rel -cmatch '[\p{Cc}\\:]' -or $rel.StartsWith('/')) {
            throw "FAIL: unsafe proof path: $rawEntry"
        }
        $segments = $rel.Split('/')
        foreach ($seg in $segments) {
            if ([string]::IsNullOrEmpty($seg) -or
                $seg -ceq '.' -or
                $seg -ceq '..' -or
                $seg.EndsWith('.') -or
                $seg.EndsWith(' ')) {
                throw "FAIL: unsafe proof path segment in: $rawEntry"
            }
        }
        if (-not $seen.Add($rel)) {
            throw "FAIL: duplicate or case-colliding proof entry: $rawEntry"
        }
        $matched.Add($rel)
    }

    if ([int64]$matched.Count -ne $expectedCount) {
        throw "FAIL: .blood-proof-mtimes entry count ($expectedCount) does not match proof entry count ($($matched.Count))"
    }

    $rawBytes = [System.IO.File]::ReadAllBytes($mtimesFile)
    if ([int64]$rawBytes.Length -ne $fileLen) {
        throw "FAIL: .blood-proof-mtimes length changed during read"
    }

    $matched.Sort([System.StringComparer]::Ordinal)

    $minFileTimeTicks = [System.DateTime]::FromFileTimeUtc(0).Ticks
    $maxTicks = [System.DateTime]::MaxValue.Ticks
    $isLittleEndian = [System.BitConverter]::IsLittleEndian
    $updates = [System.Collections.Generic.List[object]]::new($matched.Count)

    for ($i = 0; $i -lt $matched.Count; $i++) {
        $offset = $i * 8
        if ($isLittleEndian) {
            $ticks = [System.BitConverter]::ToInt64($rawBytes, $offset)
        } else {
            $le = [byte[]]::new(8)
            [System.Array]::Copy($rawBytes, $offset, $le, 0, 8)
            [System.Array]::Reverse($le)
            $ticks = [System.BitConverter]::ToInt64($le, 0)
        }
        if ($ticks -le 0 -or $ticks -le $minFileTimeTicks -or $ticks -gt $maxTicks) {
            throw "FAIL: invalid UTC DateTime tick value at index ${i}: $ticks"
        }
        $utc = [System.DateTime]::new($ticks, [System.DateTimeKind]::Utc)

        $rel = $matched[$i]
        $segments = $rel.Split('/')
        $cursor = $payloadFull
        for ($s = 0; $s -lt $segments.Length; $s++) {
            $cursor = Join-Path $cursor $segments[$s]
            $item = Get-Item -LiteralPath $cursor -Force -ErrorAction Stop
            if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
                throw "FAIL: refusing symlink/reparse path component: $cursor"
            }
            if ($s -lt ($segments.Length - 1)) {
                if (-not $item.PSIsContainer) {
                    throw "FAIL: proof ancestor is not a directory: $cursor"
                }
            } else {
                if ($item.PSIsContainer) {
                    throw "FAIL: proof target is not a regular file: $cursor"
                }
            }
        }

        $target = [System.IO.Path]::GetFullPath($cursor)
        if (-not $target.StartsWith($payloadPrefix, [System.StringComparison]::Ordinal)) {
            throw "FAIL: proof target escapes payload root: $rel"
        }
        $updates.Add([pscustomobject]@{ Path = $target; Utc = $utc })
    }

    foreach ($u in $updates) {
        [System.IO.File]::SetLastWriteTimeUtc($u.Path, $u.Utc)
    }
}

if ([string]::IsNullOrWhiteSpace($InstallRoot)) {
    if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        throw "FAIL: LOCALAPPDATA is unset and -InstallRoot was not provided"
    }
    $InstallRoot = Join-Path $env:LOCALAPPDATA "Programs\Blood"
}

$fullInstallRoot = [System.IO.Path]::GetFullPath($InstallRoot)
$driveRoot = [System.IO.Path]::GetPathRoot($fullInstallRoot)
if ($fullInstallRoot.TrimEnd('\', '/') -ceq $driveRoot.TrimEnd('\', '/')) {
    throw "FAIL: refusing unsafe -InstallRoot: $fullInstallRoot"
}

if (Test-Path -LiteralPath $fullInstallRoot) {
    $existingItem = Get-Item -LiteralPath $fullInstallRoot -Force
    if ($existingItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
        throw "FAIL: refusing symlink/reparse -InstallRoot: $fullInstallRoot"
    }
}

$parentDir = Split-Path -Parent $fullInstallRoot
if (-not (Test-Path -LiteralPath $parentDir -PathType Container)) {
    New-Item -ItemType Directory -Path $parentDir -Force | Out-Null
}

$workDir = Join-Path $parentDir (".blood-install-" + [System.Guid]::NewGuid().ToString("N"))
$backupDir = $null
New-Item -ItemType Directory -Path $workDir -Force | Out-Null

try {
    $zipPath = Join-Path $workDir "blood-$Version-windows-x86_64.zip"
    if (-not [string]::IsNullOrWhiteSpace($ArchivePath)) {
        if (-not (Test-Path -LiteralPath $ArchivePath -PathType Leaf)) {
            throw "FAIL: -ArchivePath does not exist or is not a file: $ArchivePath"
        }
        $srcItem = Get-Item -LiteralPath $ArchivePath -Force
        if ($srcItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            throw "FAIL: refusing symlink/reparse -ArchivePath: $ArchivePath"
        }
        Copy-Item -LiteralPath $ArchivePath -Destination $zipPath -Force
    } else {
        [System.Net.ServicePointManager]::SecurityProtocol = [System.Net.SecurityProtocolType]::Tls12
        $url = "https://github.com/anomalyco/blood/releases/download/v$Version/blood-$Version-windows-x86_64.zip"
        Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zipPath -MaximumRedirection 5
    }

    $actualHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zipPath).Hash.ToLowerInvariant()
    if ($actualHash -cne $Sha256) {
        throw "FAIL: SHA-256 mismatch for blood-$Version-windows-x86_64.zip: expected $Sha256, got $actualHash"
    }

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $stageDir = Join-Path $workDir "extract"
    New-Item -ItemType Directory -Path $stageDir -Force | Out-Null
    $stageFull = [System.IO.Path]::GetFullPath($stageDir)
    $stagePrefix = if ($stageFull.EndsWith([System.IO.Path]::DirectorySeparatorChar)) {
        $stageFull
    } else {
        $stageFull + [System.IO.Path]::DirectorySeparatorChar
    }

    $maxBytes = [int64]2 * 1024 * 1024 * 1024
    $totalBytes = [int64]0
    $archiveEntryNames = [System.Collections.Generic.List[string]]::new()
    $zip = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
    try {
        foreach ($entry in $zip.Entries) {
            $rawName = $entry.FullName
            if ([string]::IsNullOrEmpty($rawName) -or $rawName -cmatch '[\p{Cc}\\:]') {
                throw "FAIL: unsafe ZIP entry name: $rawName"
            }
            $archiveEntryNames.Add($rawName)
            if ($rawName.StartsWith("/") -or $rawName -match '^[A-Za-z]:') {
                throw "FAIL: rooted ZIP entry name: $rawName"
            }
            $segments = $rawName.Split('/')
            foreach ($seg in $segments) {
                if ($seg -ceq '..') {
                    throw "FAIL: parent traversal in ZIP entry name: $rawName"
                }
            }
            $unixType = ($entry.ExternalAttributes -shr 16) -band 0xF000
            if ($unixType -eq 0xA000) {
                throw "FAIL: symlink entry forbidden in ZIP archive: $rawName"
            }
            $relOs = $rawName -replace '/', [System.IO.Path]::DirectorySeparatorChar
            $destPath = [System.IO.Path]::GetFullPath((Join-Path $stageFull $relOs))
            if (-not $destPath.StartsWith($stagePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
                throw "FAIL: ZIP entry escapes extraction root: $rawName"
            }
            if ($rawName.EndsWith("/")) {
                if (-not (Test-Path -LiteralPath $destPath -PathType Container)) {
                    New-Item -ItemType Directory -Path $destPath -Force | Out-Null
                }
                continue
            }
            $totalBytes += [int64]$entry.Length
            if ($totalBytes -gt $maxBytes) {
                throw "FAIL: ZIP expanded size exceeds safety limit"
            }
            $destParent = Split-Path -Parent $destPath
            if (-not (Test-Path -LiteralPath $destParent -PathType Container)) {
                New-Item -ItemType Directory -Path $destParent -Force | Out-Null
            }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $destPath, $true)
        }
    } finally {
        $zip.Dispose()
    }

    $payload = $null
    if ((Test-Path -LiteralPath (Join-Path $stageFull "bin\blood.exe") -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $stageFull "bin\bdev.exe") -PathType Leaf)) {
        $payload = $stageFull
    } else {
        $topItems = @(Get-ChildItem -LiteralPath $stageFull -Force)
        if ($topItems.Count -eq 1 -and $topItems[0].PSIsContainer -and
            -not ($topItems[0].Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
            $cand = $topItems[0].FullName
            if ((Test-Path -LiteralPath (Join-Path $cand "bin\blood.exe") -PathType Leaf) -and
                (Test-Path -LiteralPath (Join-Path $cand "bin\bdev.exe") -PathType Leaf)) {
                $payload = $cand
            }
        }
    }

    if ([string]::IsNullOrEmpty($payload)) {
        throw "FAIL: archive did not contain bin\blood.exe and bin\bdev.exe at root or under a single top-level directory"
    }

    $payloadFull = [System.IO.Path]::GetFullPath($payload)

    # Restore bundled std-store proof mtimes from binary little-endian UTC ticks.
    $wrapperPrefix = if ($payloadFull.TrimEnd('\', '/') -ceq $stageFull.TrimEnd('\', '/')) {
        ""
    } else {
        ([System.IO.Path]::GetFileName($payloadFull)) + "/"
    }
    Restore-ProofMtimes -PayloadRoot $payloadFull -ArchiveEntryNames $archiveEntryNames.ToArray() -WrapperPrefix $wrapperPrefix

    $bloodExe = Join-Path $payloadFull "bin\blood.exe"
    $ver = (& $bloodExe --version 2>&1 | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $ver -cnotmatch ("blood " + [regex]::Escape($Version) + " \(")) {
        throw "FAIL: expected 'blood $Version (' from installed binary, got: $ver (exit=$LASTEXITCODE)"
    }

    if (Test-Path -LiteralPath $fullInstallRoot) {
        $backupDir = Join-Path $parentDir (".blood-old-" + [System.Guid]::NewGuid().ToString("N"))
        Move-Item -LiteralPath $fullInstallRoot -Destination $backupDir
    }
    Move-Item -LiteralPath $payloadFull -Destination $fullInstallRoot
    if ($null -ne $backupDir -and (Test-Path -LiteralPath $backupDir)) {
        Remove-Item -LiteralPath $backupDir -Recurse -Force
        $backupDir = $null
    }

    Write-Host "ok: installed $ver at $fullInstallRoot (sha256=$actualHash)"
} finally {
    if ($null -ne $backupDir -and (Test-Path -LiteralPath $backupDir) -and -not (Test-Path -LiteralPath $fullInstallRoot)) {
        Move-Item -LiteralPath $backupDir -Destination $fullInstallRoot -ErrorAction SilentlyContinue
    }
    if (Test-Path -LiteralPath $workDir) {
        Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
