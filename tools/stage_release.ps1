#Requires -Version 7.0
<#
.SYNOPSIS
Windows release bundler for BeichenMC (unified Java core + gateway).

.DESCRIPTION
Builds or packages a sanitized Windows x86_64 release ZIP archive from this
single workspace (default -PluginSet priority: 14 Tier-1 plugins shipped and
13 deferred; -PluginSet full: all 27 MIT plugins shipped, 0 deferred), prepends
a bundle-accurate manifest header to the packaged README.md, verifies PE32+
AMD64 headers and required runtime/plugin exports, checks EULA/clean-room
hygiene, writes SHA256SUMS, and invokes tools/test_release_archive.py before
promoting outputs to -Out.
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$Arch = 'windows-x86_64',
    [ValidateSet('full', 'priority')]
    [string]$PluginSet = 'priority',
    [string]$Out = '',
    [switch]$SkipBuild,
    [string]$BinDir = '',
    [switch]$KeepStaging,
    [switch]$SkipPathCheck
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$CallerPwd = (Get-Location).ProviderPath
$Root = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))

$MitPlugins = @(
    'xb_perms',
    'xb_chat',
    'xb_chatcolor',
    'xb_anvilcolors',
    'xb_cmdhide',
    'xb_startcommands',
    'xb_sit',
    'xb_vanish',
    'xb_feather',
    'xb_voice',
    'xb_invwatch',
    'xb_invrollback',
    'xb_blocklog',
    'xb_builder',
    'xb_basics',
    'xb_teams',
    'xb_tab',
    'xb_worlds',
    'xb_npcs',
    'xb_menus',
    'xb_customcmd',
    'xb_combattag',
    'xb_regions',
    'xb_claims',
    'xb_holograms',
    'xb_graves',
    'xb_discordbridge'
)

$PriorityPlugins = @(
    'xb_perms',
    'xb_cmdhide',
    'xb_vanish',
    'xb_invwatch',
    'xb_invrollback',
    'xb_blocklog',
    'xb_builder',
    'xb_voice',
    'xb_chat',
    'xb_chatcolor',
    'xb_anvilcolors',
    'xb_startcommands',
    'xb_feather',
    'xb_sit'
)

if ($MitPlugins.Count -ne 27) {
    throw "FAIL: expected 27 MIT plugins in manifest, got $($MitPlugins.Count)"
}
if ($PriorityPlugins.Count -ne 14) {
    throw "FAIL: expected 14 priority MIT plugins in manifest, got $($PriorityPlugins.Count)"
}

$PriorityPluginSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
foreach ($p in $PriorityPlugins) { [void]$PriorityPluginSet.Add($p) }
$DeferredPriorityPlugins = @($MitPlugins | Where-Object { -not $PriorityPluginSet.Contains($_) })
if ($DeferredPriorityPlugins.Count -ne 13) {
    throw "FAIL: expected 13 deferred MIT plugins for priority set, got $($DeferredPriorityPlugins.Count)"
}

$SelectedPlugins = if ($PluginSet -eq 'full') { $MitPlugins } else { $PriorityPlugins }
$DeferredPlugins = if ($PluginSet -eq 'full') { @() } else { $DeferredPriorityPlugins }
$ExpectedPluginCount = if ($PluginSet -eq 'full') { 27 } else { 14 }
$ExpectedDeferredCount = if ($PluginSet -eq 'full') { 0 } else { 13 }
if ($SelectedPlugins.Count -ne $ExpectedPluginCount -or $DeferredPlugins.Count -ne $ExpectedDeferredCount) {
    throw "FAIL: internal plugin-set count mismatch for '$PluginSet': shipped=$($SelectedPlugins.Count) deferred=$($DeferredPlugins.Count)"
}
$AllowedPluginSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
foreach ($p in $SelectedPlugins) { [void]$AllowedPluginSet.Add($p) }

$RequiredRootDocs = @('LICENSE', 'README.md', 'CHANGELOG.md')
$OptionalRootDocs = @('CONTRIBUTING.md', 'SECURITY.md')
$RequiredSubdocs = @('docs/PROXY_SETUP.md', 'docs/EULA_COMPLIANCE.md', 'docs/GEYSER.md')
$OptionalSubdocs = @('docs/ARCHITECTURE.md', 'docs/PLUGIN_GUIDE.md', 'docs/MODDING_GUIDE.md')
$LauncherFiles = @('beichenmc.cmd', 'beichenmc.ps1', 'beichenmc-geyser.cmd', 'beichenmc-geyser.ps1')

$PeMachineAmd64 = 0x8664
$PeOptMagicPe32Plus = 0x020B
$PeCharExecutableImage = 0x0002
$PeCharDll = 0x2000
$RequiredBloodVersion = '0.0.28'
$AwslcVersion = '5.19.0-1'
$AwslcTarget = 'windows-x64'
$AwslcCommit = '99ba05918ab9a80159d7404f8aefc2c21fb668ed'
$AwslcSymbolPrefix = 'anomaly_awslc'
$AwslcArchiveSha256 = '8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3'
$AwslcNoticeSha256 = '189242987a9aa493747fa59f048457f2badb51ae1dfa84c9a7980eabb784c0c1'
$AwslcLicenseSha256 = 'd7abc14ed5b655bb850448e9f85de786611a9d7a44038768cef0d3af98c5a657'
$AwslcNoticeHeader = "`n--- Third-Party Notice: AWS-LC (NOTICE.aws-lc) ---`n`n"
$AwslcLicenseHeader = "`n--- Third-Party License: AWS-LC (LICENSE.aws-lc) ---`n`n"

$ForbiddenPathComponents = [System.Collections.Generic.HashSet[string]]::new(
    [string[]]@(
        'vanilla-data', 'en_us.json', 'eula.txt', 'forwarding.secret',
        'server.toml', 'proxy.toml', 'velocity.toml', 'server.properties',
        'config.yml', 'bedrock', 'via', 'mappings.bin.zlib', 'mappings.bin',
        'geyser', 'floodgate', '.git', '.env', 'world', 'world_nether',
        'world_the_end', 'region', 'playerdata', 'ops.json', 'whitelist.json',
        'banned-players.json', 'banned-ips.json', 'usercache.json'
    ),
    [System.StringComparer]::OrdinalIgnoreCase
)
$ForbiddenPathPrefixes = @('.vanilla', '.env', 'bedrock', 'floodgate', 'id_rsa', 'id_ed25519', 'forwarding')
$ForbiddenPathSuffixes = @(
    '.jar', '.class', '.nbt', '.mca', '.mcr', '.mcc', '.zlib', '.wasm', '.wat',
    '.pem', '.key', '.p12', '.pfx', '.jks', '.secret', '.env', '.toml',
    '.properties', '.yml', '.yaml'
)

function Assert-RegularNonEmpty([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "FAIL: expected regular non-symlink file: $Path"
    }
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
        throw "FAIL: refusing symlink or reparse point: $Path"
    }
    if ($item.Length -le 0) {
        throw "FAIL: file is empty: $Path"
    }
}

function Copy-RegularFile([string]$Src, [string]$Dst) {
    Assert-RegularNonEmpty $Src
    $parent = Split-Path -Parent $Dst
    if (-not [string]::IsNullOrEmpty($parent) -and -not (Test-Path -LiteralPath $parent -PathType Container)) {
        [void](New-Item -ItemType Directory -Path $parent -Force)
    }
    [System.IO.File]::Copy($Src, $Dst, $true)
}

function Assert-RealDirNoReparse([string]$Path, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        throw "FAIL: expected real non-symlink directory for ${Label}: $Path"
    }
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
        throw "FAIL: refusing symlink or reparse point directory for ${Label}: $Path"
    }
}

function Get-ValidatedBloodPkgCache {
    if ([string]::IsNullOrWhiteSpace($env:BLOOD_PKG_CACHE)) {
        throw 'FAIL: BLOOD_PKG_CACHE must be set to the verified Blood package cache directory'
    }
    $pkgCache = if ([System.IO.Path]::IsPathRooted($env:BLOOD_PKG_CACHE)) {
        [System.IO.Path]::GetFullPath($env:BLOOD_PKG_CACHE)
    } else {
        [System.IO.Path]::GetFullPath($env:BLOOD_PKG_CACHE, $CallerPwd)
    }
    $pkgRoot = [System.IO.Path]::GetPathRoot($pkgCache)
    while ($pkgCache.Length -gt $pkgRoot.Length -and ($pkgCache.EndsWith('\') -or $pkgCache.EndsWith('/'))) {
        $pkgCache = $pkgCache.Substring(0, $pkgCache.Length - 1)
    }
    if ($pkgCache -eq $pkgRoot) {
        throw "FAIL: refusing root path as BLOOD_PKG_CACHE: $pkgCache"
    }
    return $pkgCache
}

function Get-BytesSha256Lower([byte[]]$Data) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hashBytes = $sha.ComputeHash($Data)
        return ([System.BitConverter]::ToString($hashBytes)).Replace('-', '').ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
}

function Assert-Utf8BytesNoNul([byte[]]$Data, [string]$Path, [string]$Label) {
    if ($null -eq $Data -or $Data.Length -le 0) {
        throw "FAIL: $Label is empty: $Path"
    }
    if ([Array]::IndexOf($Data, [byte]0) -ge 0) {
        throw "FAIL: $Label contains NUL byte: $Path"
    }
    $utf8Strict = [System.Text.UTF8Encoding]::new($false, $true)
    try {
        [void]$utf8Strict.GetString($Data)
    } catch {
        throw "FAIL: $Label is not valid UTF-8 text: $Path"
    }
}

function Assert-PinnedUtf8Bytes([byte[]]$Data, [string]$ExpectedSha256, [string]$Path, [string]$Label) {
    Assert-Utf8BytesNoNul -Data $Data -Path $Path -Label $Label
    $actualSha = Get-BytesSha256Lower -Data $Data
    if ($actualSha -cne $ExpectedSha256) {
        throw "FAIL: pinned $Label SHA-256 mismatch in $Path (expected $ExpectedSha256, got $actualSha)"
    }
}

function Assert-Utf8TextNoNul([string]$Path, [string]$Label) {
    [byte[]]$raw = [System.IO.File]::ReadAllBytes($Path)
    Assert-Utf8BytesNoNul -Data $raw -Path $Path -Label $Label
}

function Read-PinnedUtf8FileBytes([string]$Path, [string]$ExpectedSha256, [string]$Label) {
    Assert-RegularNonEmpty $Path
    [byte[]]$raw = [System.IO.File]::ReadAllBytes($Path)
    Assert-PinnedUtf8Bytes -Data $raw -ExpectedSha256 $ExpectedSha256 -Path $Path -Label $Label
    return ,$raw
}

function Resolve-AwslcLicenses {
    $pkgCache = Get-ValidatedBloodPkgCache
    Assert-RealDirNoReparse $pkgCache 'BLOOD_PKG_CACHE'
    $nativeDir = Join-Path $pkgCache 'native'
    Assert-RealDirNoReparse $nativeDir 'AWS-LC native cache directory'
    $slot = Join-Path $nativeDir $AwslcArchiveSha256
    Assert-RealDirNoReparse $slot "pinned AWS-LC $AwslcTarget archive slot ($AwslcArchiveSha256)"

    $incDir = Join-Path $slot 'include'
    $libDir = Join-Path $slot 'lib'
    $incItem = Get-Item -LiteralPath $incDir -Force -ErrorAction SilentlyContinue
    $libItem = Get-Item -LiteralPath $libDir -Force -ErrorAction SilentlyContinue
    if (($null -ne $incItem -and ($incItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) -or
        ($null -ne $libItem -and ($libItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint))) {
        throw "FAIL: refusing symlink or reparse include/lib directory inside AWS-LC slot: $slot"
    }
    $hasInc = ($null -ne $incItem -and $incItem.PSIsContainer)
    $hasLib = ($null -ne $libItem -and $libItem.PSIsContainer)
    if (-not ($hasInc -or $hasLib)) {
        throw "FAIL: AWS-LC archive slot missing include/ and lib/ directories: $slot"
    }

    $receipt = Join-Path $slot '.archive-sha256'
    Assert-RegularNonEmpty $receipt
    $receiptItem = Get-Item -LiteralPath $receipt -Force
    if ($receiptItem.Length -le 0 -or $receiptItem.Length -gt 128) {
        throw "FAIL: AWS-LC archive receipt size out of bounds ($($receiptItem.Length) bytes): $receipt"
    }
    [byte[]]$receiptBytes = [System.IO.File]::ReadAllBytes($receipt)
    foreach ($b in $receiptBytes) {
        if ($b -eq 0) {
            throw "FAIL: AWS-LC archive receipt contains NUL byte: $receipt"
        }
        if ($b -ge 128) {
            throw "FAIL: AWS-LC archive receipt is not valid ASCII: $receipt"
        }
    }
    $receiptVal = [System.Text.Encoding]::ASCII.GetString($receiptBytes).Trim()
    if ($receiptVal -cne $AwslcArchiveSha256) {
        throw "FAIL: AWS-LC archive receipt mismatch in $receipt (expected $AwslcArchiveSha256)"
    }

    $metaPath = Join-Path $slot 'metadata.json'
    $metaItem = Get-Item -LiteralPath $metaPath -Force -ErrorAction SilentlyContinue
    if ($null -ne $metaItem) {
        if ($metaItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            throw "FAIL: refusing symlink or reparse AWS-LC metadata.json: $metaPath"
        }
        Assert-RegularNonEmpty $metaPath
        $meta = [System.IO.File]::ReadAllText($metaPath, [System.Text.UTF8Encoding]::new($false, $true)) | ConvertFrom-Json -AsHashtable
        if ($null -eq $meta -or -not ($meta -is [System.Collections.IDictionary])) {
            throw "FAIL: invalid AWS-LC metadata.json payload: $metaPath"
        }
        if (-not $meta.ContainsKey('version') -or -not ($meta['version'] -is [string]) -or $meta['version'] -cne $AwslcVersion) {
            throw "FAIL: AWS-LC metadata.json version mismatch in $metaPath (expected $AwslcVersion)"
        }
        if (-not $meta.ContainsKey('target') -or -not ($meta['target'] -is [string]) -or $meta['target'] -cne $AwslcTarget) {
            throw "FAIL: AWS-LC metadata.json target mismatch in $metaPath (expected $AwslcTarget)"
        }
        if (-not $meta.ContainsKey('upstream') -or -not ($meta['upstream'] -is [System.Collections.IDictionary]) -or -not $meta['upstream'].ContainsKey('aws-lc')) {
            throw "FAIL: AWS-LC metadata.json missing upstream.aws-lc in $metaPath"
        }
        $awslcMeta = $meta['upstream']['aws-lc']
        if (-not ($awslcMeta -is [System.Collections.IDictionary]) -or
            -not $awslcMeta.ContainsKey('commit') -or -not ($awslcMeta['commit'] -is [string]) -or $awslcMeta['commit'] -cne $AwslcCommit -or
            -not $awslcMeta.ContainsKey('symbol_prefix') -or -not ($awslcMeta['symbol_prefix'] -is [string]) -or $awslcMeta['symbol_prefix'] -cne $AwslcSymbolPrefix) {
            throw "FAIL: AWS-LC metadata.json commit/symbol_prefix mismatch in $metaPath"
        }
    }

    $licensesDir = Join-Path $slot 'licenses'
    Assert-RealDirNoReparse $licensesDir 'AWS-LC licenses directory'
    $noticePath = Join-Path $licensesDir 'NOTICE.aws-lc'
    $licensePath = Join-Path $licensesDir 'LICENSE.aws-lc'
    [byte[]]$noticeBytes = Read-PinnedUtf8FileBytes -Path $noticePath -ExpectedSha256 $AwslcNoticeSha256 -Label 'AWS-LC NOTICE.aws-lc'
    [byte[]]$licenseBytes = Read-PinnedUtf8FileBytes -Path $licensePath -ExpectedSha256 $AwslcLicenseSha256 -Label 'AWS-LC LICENSE.aws-lc'

    return [pscustomobject]@{
        NoticePath   = $noticePath
        LicensePath  = $licensePath
        NoticeBytes  = $noticeBytes
        LicenseBytes = $licenseBytes
    }
}

function Write-PackagedLicense(
    [string]$RootLicensePath,
    [string]$NoticePath,
    [string]$AwslcLicensePath,
    [string]$DestPath,
    [byte[]]$NoticeBytes = $null,
    [byte[]]$AwslcLicenseBytes = $null
) {
    Assert-RegularNonEmpty $RootLicensePath
    [byte[]]$rootBytes = [System.IO.File]::ReadAllBytes($RootLicensePath)
    if ($null -eq $NoticeBytes) {
        [byte[]]$NoticeBytes = Read-PinnedUtf8FileBytes -Path $NoticePath -ExpectedSha256 $AwslcNoticeSha256 -Label 'AWS-LC NOTICE.aws-lc'
    } else {
        Assert-PinnedUtf8Bytes -Data $NoticeBytes -ExpectedSha256 $AwslcNoticeSha256 -Path $NoticePath -Label 'AWS-LC NOTICE.aws-lc'
    }
    if ($null -eq $AwslcLicenseBytes) {
        [byte[]]$AwslcLicenseBytes = Read-PinnedUtf8FileBytes -Path $AwslcLicensePath -ExpectedSha256 $AwslcLicenseSha256 -Label 'AWS-LC LICENSE.aws-lc'
    } else {
        Assert-PinnedUtf8Bytes -Data $AwslcLicenseBytes -ExpectedSha256 $AwslcLicenseSha256 -Path $AwslcLicensePath -Label 'AWS-LC LICENSE.aws-lc'
    }
    Assert-NotReparseOrDir $DestPath
    [byte[]]$sepNotice = [System.Text.Encoding]::ASCII.GetBytes($AwslcNoticeHeader)
    [byte[]]$sepLicense = [System.Text.Encoding]::ASCII.GetBytes($AwslcLicenseHeader)
    $tmpPath = Join-Path $WorkDir 'LICENSE.archive'
    $createdTmp = $false
    $moved = $false
    try {
        $outFs = [System.IO.File]::Open($tmpPath, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write)
        $createdTmp = $true
        try {
            $outFs.Write($rootBytes, 0, $rootBytes.Length)
            $outFs.Write($sepNotice, 0, $sepNotice.Length)
            $outFs.Write($NoticeBytes, 0, $NoticeBytes.Length)
            $outFs.Write($sepLicense, 0, $sepLicense.Length)
            $outFs.Write($AwslcLicenseBytes, 0, $AwslcLicenseBytes.Length)
        } finally {
            $outFs.Dispose()
        }
        [System.IO.File]::Move($tmpPath, $DestPath, $true)
        $moved = $true
    } finally {
        if ($createdTmp -and -not $moved -and (Test-Path -LiteralPath $tmpPath)) {
            Remove-Item -LiteralPath $tmpPath -Force -ErrorAction SilentlyContinue
        }
    }
}

function Assert-NotReparseOrDir([string]$Path) {
    if (Test-Path -LiteralPath $Path) {
        $item = Get-Item -LiteralPath $Path -Force
        if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -or $item.PSIsContainer) {
            throw "FAIL: refusing to overwrite symlink, reparse point, or directory at $Path"
        }
    }
}

function RvaToFileOffset([uint32]$Rva, [object[]]$Sections, [int]$FileLen) {
    foreach ($sec in $Sections) {
        $span = [Math]::Max([uint32]$sec.VirtualSize, [uint32]$sec.SizeOfRawData)
        if ($Rva -ge $sec.VirtualAddress -and $Rva -lt ($sec.VirtualAddress + $span)) {
            $delta = $Rva - $sec.VirtualAddress
            $off = [int64]$sec.PointerToRawData + [int64]$delta
            if ($off -lt 0 -or $off -ge $FileLen) {
                return -1
            }
            return [int]$off
        }
    }
    return -1
}

function Read-AsciiZ([byte[]]$Data, [int]$Offset, [int]$MaxBytes = 512) {
    if ($Offset -lt 0 -or $Offset -ge $Data.Length) {
        return $null
    }
    $limit = [Math]::Min($Data.Length, $Offset + $MaxBytes)
    $end = $Offset
    while ($end -lt $limit -and $Data[$end] -ne 0) {
        $end++
    }
    if ($end -eq $Offset) {
        return ''
    }
    return [System.Text.Encoding]::ASCII.GetString($Data, $Offset, $end - $Offset)
}

function Test-PeAmd64([string]$Path, [bool]$ExpectDll, [string]$Label) {
    Assert-RegularNonEmpty $Path
    [byte[]]$data = [System.IO.File]::ReadAllBytes($Path)
    if ($data.Length -lt 64 -or $data[0] -ne 0x4D -or $data[1] -ne 0x5A) {
        throw "FAIL: $Label is not a valid PE image (missing MZ header)"
    }
    $peOff = [System.BitConverter]::ToInt32($data, 0x3C)
    if ($peOff -lt 64 -or ($peOff + 24) -gt $data.Length) {
        throw "FAIL: $Label has invalid PE header offset"
    }
    if ($data[$peOff] -ne 0x50 -or $data[$peOff + 1] -ne 0x45 -or $data[$peOff + 2] -ne 0 -or $data[$peOff + 3] -ne 0) {
        throw "FAIL: $Label missing PE signature"
    }

    $coff = $peOff + 4
    $machine = [System.BitConverter]::ToUInt16($data, $coff)
    $numSections = [System.BitConverter]::ToUInt16($data, $coff + 2)
    $optSize = [System.BitConverter]::ToUInt16($data, $coff + 16)
    $characteristics = [System.BitConverter]::ToUInt16($data, $coff + 18)

    if ($machine -ne $PeMachineAmd64) {
        throw "FAIL: $Label machine mismatch (expected 0x8664, got 0x$($machine.ToString('X4')))"
    }
    if (($characteristics -band $PeCharExecutableImage) -eq 0) {
        throw "FAIL: $Label missing IMAGE_FILE_EXECUTABLE_IMAGE"
    }
    if ($ExpectDll) {
        if (($characteristics -band $PeCharDll) -eq 0) {
            throw "FAIL: $Label missing IMAGE_FILE_DLL"
        }
    } else {
        if (($characteristics -band $PeCharDll) -ne 0) {
            throw "FAIL: $Label unexpectedly has IMAGE_FILE_DLL set"
        }
    }
    if ($numSections -eq 0 -or $numSections -gt 96) {
        throw "FAIL: $Label has invalid section count: $numSections"
    }

    $optOff = $coff + 20
    if ($optSize -lt 112 -or ($optOff + $optSize) -gt $data.Length) {
        throw "FAIL: $Label truncated optional header"
    }
    $optMagic = [System.BitConverter]::ToUInt16($data, $optOff)
    if ($optMagic -ne $PeOptMagicPe32Plus) {
        throw "FAIL: $Label expected PE32+ (0x020B), got 0x$($optMagic.ToString('X4'))"
    }
    $numRvaAndSizes = [System.BitConverter]::ToUInt32($data, $optOff + 108)
    $exportRva = [uint32]0
    $exportSize = [uint32]0
    $importRva = [uint32]0
    $importSize = [uint32]0
    $delayImportRva = [uint32]0
    $delayImportSize = [uint32]0
    if ($numRvaAndSizes -ge 1 -and $optSize -ge 120) {
        $exportRva = [System.BitConverter]::ToUInt32($data, $optOff + 112)
        $exportSize = [System.BitConverter]::ToUInt32($data, $optOff + 116)
    }
    if ($numRvaAndSizes -ge 2 -and $optSize -ge 128) {
        $importRva = [System.BitConverter]::ToUInt32($data, $optOff + 120)
        $importSize = [System.BitConverter]::ToUInt32($data, $optOff + 124)
    }
    if ($numRvaAndSizes -ge 14 -and $optSize -ge 224) {
        $delayImportRva = [System.BitConverter]::ToUInt32($data, $optOff + 216)
        $delayImportSize = [System.BitConverter]::ToUInt32($data, $optOff + 220)
    }

    $secTableOff = $optOff + $optSize
    if (($secTableOff + ($numSections * 40)) -gt $data.Length) {
        throw "FAIL: $Label truncated section table"
    }
    $sections = [System.Collections.Generic.List[object]]::new($numSections)
    for ($s = 0; $s -lt $numSections; $s++) {
        $so = $secTableOff + ($s * 40)
        $vSize = [System.BitConverter]::ToUInt32($data, $so + 8)
        $vAddr = [System.BitConverter]::ToUInt32($data, $so + 12)
        $rawSize = [System.BitConverter]::ToUInt32($data, $so + 16)
        $rawPtr = [System.BitConverter]::ToUInt32($data, $so + 20)
        $sections.Add([pscustomobject]@{
            VirtualSize      = $vSize
            VirtualAddress   = $vAddr
            SizeOfRawData    = $rawSize
            PointerToRawData = $rawPtr
        })
    }

    $exports = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    if ($exportRva -ne 0 -and $exportSize -ge 40) {
        $dirOff = RvaToFileOffset -Rva $exportRva -Sections $sections.ToArray() -FileLen $data.Length
        if ($dirOff -lt 0 -or ($dirOff + 40) -gt $data.Length) {
            throw "FAIL: $Label invalid export directory RVA"
        }
        $numNames = [System.BitConverter]::ToUInt32($data, $dirOff + 24)
        $namesRva = [System.BitConverter]::ToUInt32($data, $dirOff + 32)
        if ($numNames -gt 200000) {
            throw "FAIL: $Label export name count out of bounds: $numNames"
        }
        if ($numNames -gt 0 -and $namesRva -ne 0) {
            $namesOff = RvaToFileOffset -Rva $namesRva -Sections $sections.ToArray() -FileLen $data.Length
            if ($namesOff -lt 0 -or ($namesOff + ($numNames * 4)) -gt $data.Length) {
                throw "FAIL: $Label invalid export name table RVA"
            }
            for ($n = 0; $n -lt $numNames; $n++) {
                $nameRva = [System.BitConverter]::ToUInt32($data, $namesOff + ($n * 4))
                $nameOff = RvaToFileOffset -Rva $nameRva -Sections $sections.ToArray() -FileLen $data.Length
                if ($nameOff -lt 0) { continue }
                $sym = Read-AsciiZ -Data $data -Offset $nameOff
                if (-not [string]::IsNullOrEmpty($sym)) {
                    [void]$exports.Add($sym)
                }
            }
        }
    }

    $imports = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $secArray = $sections.ToArray()
    if ($importRva -ne 0 -and $importSize -ge 20) {
        $impOff = RvaToFileOffset -Rva $importRva -Sections $secArray -FileLen $data.Length
        if ($impOff -lt 0 -or ($impOff + 20) -gt $data.Length) {
            throw "FAIL: $Label invalid import directory RVA"
        }
        $maxImp = [Math]::Min(4096, [int][Math]::Floor(($data.Length - $impOff) / 20))
        for ($i = 0; $i -lt $maxImp; $i++) {
            $desc = $impOff + ($i * 20)
            $oft = [System.BitConverter]::ToUInt32($data, $desc)
            $ts = [System.BitConverter]::ToUInt32($data, $desc + 4)
            $fwd = [System.BitConverter]::ToUInt32($data, $desc + 8)
            $dllNameRva = [System.BitConverter]::ToUInt32($data, $desc + 12)
            $ft = [System.BitConverter]::ToUInt32($data, $desc + 16)
            if ($oft -eq 0 -and $ts -eq 0 -and $fwd -eq 0 -and $dllNameRva -eq 0 -and $ft -eq 0) {
                break
            }
            if ($dllNameRva -ne 0) {
                $dllNameOff = RvaToFileOffset -Rva $dllNameRva -Sections $secArray -FileLen $data.Length
                if ($dllNameOff -lt 0) {
                    throw "FAIL: $Label invalid imported DLL name RVA"
                }
                $dllName = Read-AsciiZ -Data $data -Offset $dllNameOff
                if (-not [string]::IsNullOrEmpty($dllName)) {
                    [void]$imports.Add($dllName)
                }
            }
        }
    }
    if ($delayImportRva -ne 0 -and $delayImportSize -ge 32) {
        $dimpOff = RvaToFileOffset -Rva $delayImportRva -Sections $secArray -FileLen $data.Length
        if ($dimpOff -lt 0 -or ($dimpOff + 32) -gt $data.Length) {
            throw "FAIL: $Label invalid delay-import directory RVA"
        }
        $maxDimp = [Math]::Min(4096, [int][Math]::Floor(($data.Length - $dimpOff) / 32))
        for ($i = 0; $i -lt $maxDimp; $i++) {
            $desc = $dimpOff + ($i * 32)
            $attrs = [System.BitConverter]::ToUInt32($data, $desc)
            $dllNameRva = [System.BitConverter]::ToUInt32($data, $desc + 4)
            if ($dllNameRva -eq 0) {
                break
            }
            if (($attrs -band 1) -ne 0) {
                $dllNameOff = RvaToFileOffset -Rva $dllNameRva -Sections $secArray -FileLen $data.Length
                if ($dllNameOff -lt 0) {
                    throw "FAIL: $Label invalid delay-imported DLL name RVA"
                }
                $dllName = Read-AsciiZ -Data $data -Offset $dllNameOff
                if (-not [string]::IsNullOrEmpty($dllName)) {
                    [void]$imports.Add($dllName)
                }
            }
        }
    }

    return [pscustomobject]@{
        Bytes   = $data
        Exports = $exports
        Imports = $imports
    }
}

function Get-Sha256Lower([string]$Path) {
    $stream = [System.IO.File]::OpenRead($Path)
    try {
        $sha = [System.Security.Cryptography.SHA256]::Create()
        try {
            $hashBytes = $sha.ComputeHash($stream)
            return ([System.BitConverter]::ToString($hashBytes)).Replace('-', '').ToLowerInvariant()
        } finally {
            $sha.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
}

function Test-NoForbiddenRelPath([string]$Rel) {
    foreach ($part in $Rel.Split('/')) {
        if ($ForbiddenPathComponents.Contains($part)) {
            throw "FAIL: forbidden Mojang/native/private path component in '$Rel'"
        }
        $low = $part.ToLowerInvariant()
        foreach ($prefix in $ForbiddenPathPrefixes) {
            if ($low.StartsWith($prefix)) {
                throw "FAIL: forbidden Mojang/native/private path prefix in '$Rel'"
            }
        }
        foreach ($suffix in $ForbiddenPathSuffixes) {
            if ($low.EndsWith($suffix)) {
                throw "FAIL: forbidden Mojang/native/private extension in '$Rel'"
            }
        }
    }
}

function Find-PythonVerifierExe {
    foreach ($cand in @('python', 'python3')) {
        $cmd = Get-Command -Name $cand -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($null -ne $cmd -and -not [string]::IsNullOrEmpty($cmd.Source)) {
            return $cmd.Source
        }
    }
    return $null
}

# Validate arguments.
if ($SkipBuild -and [string]::IsNullOrEmpty($BinDir)) {
    throw 'FAIL: -SkipBuild requires -BinDir DIR'
}
if (-not $SkipBuild -and -not [string]::IsNullOrEmpty($BinDir)) {
    throw 'FAIL: -BinDir is only valid with -SkipBuild'
}
if ($Arch -ne 'windows-x86_64') {
    throw "FAIL: unsupported -Arch '$Arch' for stage_release.ps1 (expected windows-x86_64)"
}
if ([string]::IsNullOrEmpty($Version)) {
    $Version = 'dev'
}
if ($Version -notmatch '^[A-Za-z0-9][A-Za-z0-9._+-]*$' -or $Version.Contains('..')) {
    throw "FAIL: invalid -Version label: $Version"
}

if ([string]::IsNullOrEmpty($env:BLOOD_JOBS)) { $env:BLOOD_JOBS = '4' }
if ([string]::IsNullOrEmpty($env:BLOOD_CACHE_MAX_GB)) { $env:BLOOD_CACHE_MAX_GB = '40' }
if ([string]::IsNullOrEmpty($env:BLOOD_CPU)) {
    $env:BLOOD_CPU = 'generic'
}

# Normalize deterministic ZIP timestamp (DOS epoch floor: 1980-01-01T00:00:00Z).
$ZipEpoch = [System.DateTimeOffset]::new(1980, 1, 1, 0, 0, 0, [System.TimeSpan]::Zero)
$ZipTimestamp = $ZipEpoch
if (-not [string]::IsNullOrEmpty($env:SOURCE_DATE_EPOCH)) {
    if ($env:SOURCE_DATE_EPOCH -notmatch '^[0-9]{1,10}$') {
        throw 'FAIL: SOURCE_DATE_EPOCH must be an unsigned integer timestamp'
    }
    $epochSec = [int64]$env:SOURCE_DATE_EPOCH
    if ($epochSec -gt 8589934591L) {
        throw 'FAIL: SOURCE_DATE_EPOCH out of range'
    }
    $candidate = [System.DateTimeOffset]::FromUnixTimeSeconds($epochSec)
    if ($candidate -gt $ZipEpoch -and $candidate.Year -le 2107) {
        $ZipTimestamp = $candidate
    }
}

$OutDir = if ([string]::IsNullOrEmpty($Out)) {
    Join-Path $Root 'dist\release'
} elseif ([System.IO.Path]::IsPathRooted($Out)) {
    [System.IO.Path]::GetFullPath($Out)
} else {
    [System.IO.Path]::GetFullPath($Out, $CallerPwd)
}
$outRoot = [System.IO.Path]::GetPathRoot($OutDir)
if ($OutDir -eq $outRoot) {
    throw "FAIL: refusing to use root path as -Out: $OutDir"
}

if (-not [string]::IsNullOrEmpty($BinDir)) {
    $BinDir = if ([System.IO.Path]::IsPathRooted($BinDir)) {
        [System.IO.Path]::GetFullPath($BinDir)
    } else {
        [System.IO.Path]::GetFullPath($BinDir, $CallerPwd)
    }
    if (-not (Test-Path -LiteralPath $BinDir -PathType Container)) {
        throw "FAIL: -BinDir directory not found: $BinDir"
    }
}

$AwslcLicenses = $null
if (-not $SkipBuild) {
    [void](Get-ValidatedBloodPkgCache)
} else {
    Assert-RegularNonEmpty (Join-Path $BinDir 'xbeichen.exe')
    Assert-RegularNonEmpty (Join-Path $BinDir 'xbeichen_proxy.exe')
    Assert-RegularNonEmpty (Join-Path $BinDir 'xb_pregen.exe')
    $AwslcLicenses = Resolve-AwslcLicenses
}

[void](New-Item -ItemType Directory -Path $OutDir -Force)

$BundleName = "beichenmc-$Version-$Arch"
$ZipName = "$BundleName.zip"
$FinalZip = Join-Path $OutDir $ZipName
$FinalSums = Join-Path $OutDir 'SHA256SUMS'
$FinalStaging = Join-Path $OutDir $BundleName

Assert-NotReparseOrDir $FinalZip
Assert-NotReparseOrDir $FinalSums
if ($KeepStaging -and (Test-Path -LiteralPath $FinalStaging)) {
    throw "FAIL: refusing to overwrite existing staging path $FinalStaging"
}

$WorkDir = Join-Path $OutDir (".stage-$BundleName-" + [System.Guid]::NewGuid().ToString('N').Substring(0, 12))
$StagingDir = Join-Path $WorkDir $BundleName
$WorkZip = Join-Path $WorkDir $ZipName
$WorkSums = Join-Path $WorkDir 'SHA256SUMS'

try {
    [void](New-Item -ItemType Directory -Path (Join-Path $StagingDir 'plugins') -Force)
    [void](New-Item -ItemType Directory -Path (Join-Path $StagingDir 'docs') -Force)

    if (-not $SkipBuild) {
        $bloodCmd = Get-Command -Name 'blood' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($null -eq $bloodCmd) {
            throw 'FAIL: required tool not found on PATH: blood'
        }
        $bloodExe = $bloodCmd.Source

        foreach ($mfRel in @('apps\xbeichen_proxy\package.blood', 'pkg\xb_proxy_core\package.blood')) {
            $mfPath = Join-Path $Root $mfRel
            Assert-RegularNonEmpty $mfPath
            $mfText = [System.IO.File]::ReadAllText($mfPath)
            $mfNoComments = [regex]::Replace($mfText, '//.*', '')
            if ($mfNoComments -match 'xb_geyser|xb_bedrock_(proto|raknet|nethernet)') {
                throw "FAIL: native Bedrock package dependency detected in $mfPath"
            }
        }

        $bloodArgs = [System.Collections.Generic.List[string]]::new()
        if (-not [string]::IsNullOrEmpty($env:BLOOD_DB)) {
            $resolvedDb = if ([System.IO.Path]::IsPathRooted($env:BLOOD_DB)) {
                [System.IO.Path]::GetFullPath($env:BLOOD_DB)
            } else {
                [System.IO.Path]::GetFullPath($env:BLOOD_DB, $CallerPwd)
            }
            $bloodArgs.Add('--db')
            $bloodArgs.Add($resolvedDb)
        }

        Write-Host "=== Building BeichenMC Windows release bundle ($BundleName, plugin-set=$PluginSet) ==="
        $bloodVer = (& $bloodExe --version 2>&1 | Out-String).Trim()
        if ($LASTEXITCODE -ne 0 -or $bloodVer -notmatch ('^blood\s+' + [regex]::Escape($RequiredBloodVersion) + '(\s|$)')) {
            throw "FAIL: expected Blood $RequiredBloodVersion, got: $bloodVer"
        }
        Write-Host "blood version: $bloodVer"
        Write-Host "BLOOD_CPU: $($env:BLOOD_CPU)"

        Push-Location -LiteralPath $Root
        try {
            Write-Host '[1/4] Building xbeichen.exe (--release --export-rt)...'
            & $bloodExe @bloodArgs build --release --export-rt xbeichen.main -o (Join-Path $StagingDir 'xbeichen.exe')
            if ($LASTEXITCODE -ne 0) { throw "FAIL: blood build failed for xbeichen.exe (exit $LASTEXITCODE)" }

            Write-Host '[2/4] Building xbeichen_proxy.exe (--release)...'
            & $bloodExe @bloodArgs build --release xbeichen_proxy.main -o (Join-Path $StagingDir 'xbeichen_proxy.exe')
            if ($LASTEXITCODE -ne 0) { throw "FAIL: blood build failed for xbeichen_proxy.exe (exit $LASTEXITCODE)" }

            Write-Host '[3/4] Building xb_pregen.exe (--release)...'
            & $bloodExe @bloodArgs build --release xb_pregen.main -o (Join-Path $StagingDir 'xb_pregen.exe')
            if ($LASTEXITCODE -ne 0) { throw "FAIL: blood build failed for xb_pregen.exe (exit $LASTEXITCODE)" }

            Write-Host "[4/4] Building $($SelectedPlugins.Count) MIT Pure-Blood hot-reload plugins (--release --emit dylib)..."
            $firstAbiBytes = $null
            $idx = 0
            foreach ($plugin in $SelectedPlugins) {
                $idx++
                $pkgBlood = Join-Path $Root "plugins\$plugin\package.blood"
                $mainBlood = Join-Path $Root "plugins\$plugin\main.blood"
                Assert-RegularNonEmpty $pkgBlood
                Assert-RegularNonEmpty $mainBlood

                $dllOut = Join-Path $WorkDir "$plugin.dll"
                $abiOut = "$dllOut.state-abi.json"
                Write-Host ("  ({0,2}/{1,2}) {2}" -f $idx, $SelectedPlugins.Count, $plugin)
                & $bloodExe @bloodArgs build --release --emit dylib --state-type xb_api.HotPluginContext "$plugin.on_event" -o $dllOut
                if ($LASTEXITCODE -ne 0) { throw "FAIL: blood build failed for plugin $plugin (exit $LASTEXITCODE)" }

                Assert-RegularNonEmpty $dllOut
                Assert-RegularNonEmpty $abiOut
                [byte[]]$abiBytes = [System.IO.File]::ReadAllBytes($abiOut)
                if ($null -eq $firstAbiBytes) {
                    $firstAbiBytes = $abiBytes
                } elseif (-not [System.Linq.Enumerable]::SequenceEqual($firstAbiBytes, $abiBytes)) {
                    throw "FAIL: plugin $plugin uses a different state ABI schema"
                }

                [System.IO.File]::Move($dllOut, (Join-Path $StagingDir "plugins\$plugin.dll"))
            }
        } finally {
            Pop-Location
        }
    } else {
        Write-Host "=== Packaging prebuilt Windows artifacts from $BinDir ($BundleName, plugin-set=$PluginSet) ==="
        Copy-RegularFile (Join-Path $BinDir 'xbeichen.exe') (Join-Path $StagingDir 'xbeichen.exe')
        Copy-RegularFile (Join-Path $BinDir 'xbeichen_proxy.exe') (Join-Path $StagingDir 'xbeichen_proxy.exe')
        Copy-RegularFile (Join-Path $BinDir 'xb_pregen.exe') (Join-Path $StagingDir 'xb_pregen.exe')

        $binPluginsDir = Join-Path $BinDir 'plugins'
        if (Test-Path -LiteralPath $binPluginsDir -PathType Container) {
            foreach ($f in Get-ChildItem -LiteralPath $binPluginsDir -File -Filter '*.dll' -Force) {
                $pName = [System.IO.Path]::GetFileNameWithoutExtension($f.Name)
                if ($pName -notmatch '^[a-z0-9_]+$' -or -not $AllowedPluginSet.Contains($pName)) {
                    throw "FAIL: unexpected prebuilt plugin for plugin-set='$PluginSet': $($f.FullName)"
                }
            }
        }
        foreach ($plugin in $SelectedPlugins) {
            Copy-RegularFile (Join-Path $binPluginsDir "$plugin.dll") (Join-Path $StagingDir "plugins\$plugin.dll")
        }
    }

    # Stage Windows launcher pairs.
    Write-Host '=== Staging Windows launchers ==='
    foreach ($launcher in $LauncherFiles) {
        Copy-RegularFile (Join-Path $Root "deploy\release\$launcher") (Join-Path $StagingDir $launcher)
    }

    # Stage required and optional standard docs.
    foreach ($doc in $RequiredRootDocs) {
        Copy-RegularFile (Join-Path $Root $doc) (Join-Path $StagingDir $doc)
    }
    # Prepend a bundle-accurate manifest header to the packaged archive README.md (D5-PACK-DOCS-01).
    $shippedList = $SelectedPlugins -join ', '
    $deferredList = if ($DeferredPlugins.Count -gt 0) { $DeferredPlugins -join ', ' } else { 'none' }
    $expectedReadmeLine = "> - **Plugin set:** ``$PluginSet`` ($ExpectedPluginCount shipped in ``./plugins/*.dll``, $ExpectedDeferredCount deferred / not shipped)"
    $manifestHeader = @(
        "> **Packaged Release Manifest** — Bundle: ``$BundleName`` · Platform: ``$Arch``",
        $expectedReadmeLine,
        "> - **Shipped plugins ($ExpectedPluginCount):** $shippedList",
        "> - **Deferred plugins ($ExpectedDeferredCount):** $deferredList",
        '> - **Launch policy:** `beichenmc.cmd` / `beichenmc.ps1` (PowerShell 7+) defaults to `--standalone` (unless `BEICHEN_EDGE_GATE=0`); `--backend` and `--proxy` run adjacent `.exe` binaries directly with EULA preflight and no PATH fallback. Plugins are never auto-enabled.',
        '> - **Optional Geyser prerequisite:** Java 21+ plus Python 3 with PyYAML in a standard install location (`%SystemRoot%\py.exe -3 -I`, `%ProgramFiles%\Python3*\python.exe`, `%ProgramFiles(x86)%\Python3*\python.exe`, or `%LocalAppData%\Programs\Python\Python3*\python.exe`; isolated `-I` mode, `PATH` is not searched for Python) to validate non-symlink/reparse `Geyser-Standalone.jar` (`PK0304`) and UTF-8 YAML mapping `config.yml`.',
        '',
        ''
    ) -join "`n"
    $stagedReadmePath = Join-Path $StagingDir 'README.md'
    $origReadme = [System.IO.File]::ReadAllText($stagedReadmePath, [System.Text.Encoding]::UTF8)
    [System.IO.File]::WriteAllText($stagedReadmePath, $manifestHeader + $origReadme, [System.Text.UTF8Encoding]::new($false))
    $stagedReadmeCheck = [System.IO.File]::ReadAllText($stagedReadmePath, [System.Text.Encoding]::UTF8)
    if (-not $stagedReadmeCheck.Contains($expectedReadmeLine, [System.StringComparison]::Ordinal)) {
        throw 'FAIL: staged archive README.md missing expected plugin-set manifest line'
    }
    $rootLicensePath = Join-Path $Root 'LICENSE'
    $rootLicenseText = [System.IO.File]::ReadAllText($rootLicensePath, [System.Text.Encoding]::UTF8)
    if (-not $rootLicenseText.Contains('MIT License')) {
        throw "FAIL: LICENSE does not contain 'MIT License'"
    }
    if ($null -eq $AwslcLicenses) {
        $AwslcLicenses = Resolve-AwslcLicenses
    }
    $stagedLicensePath = Join-Path $StagingDir 'LICENSE'
    Write-PackagedLicense -RootLicensePath $rootLicensePath -NoticePath $AwslcLicenses.NoticePath -AwslcLicensePath $AwslcLicenses.LicensePath -DestPath $stagedLicensePath -NoticeBytes $AwslcLicenses.NoticeBytes -AwslcLicenseBytes $AwslcLicenses.LicenseBytes
    [byte[]]$rootLicBytes = [System.IO.File]::ReadAllBytes($rootLicensePath)
    [byte[]]$noticeLicBytes = $AwslcLicenses.NoticeBytes
    [byte[]]$awslcLicBytes = $AwslcLicenses.LicenseBytes
    [byte[]]$sepNoticeBytes = [System.Text.Encoding]::ASCII.GetBytes($AwslcNoticeHeader)
    [byte[]]$sepLicenseBytes = [System.Text.Encoding]::ASCII.GetBytes($AwslcLicenseHeader)
    [byte[]]$stagedLicBytes = [System.IO.File]::ReadAllBytes($stagedLicensePath)
    $expectedLicLen = $rootLicBytes.Length + $sepNoticeBytes.Length + $noticeLicBytes.Length + $sepLicenseBytes.Length + $awslcLicBytes.Length
    if ($stagedLicBytes.Length -ne $expectedLicLen) {
        throw "FAIL: staged archive LICENSE byte length mismatch (expected $expectedLicLen, got $($stagedLicBytes.Length))"
    }
    $offset = 0
    for ($i = 0; $i -lt $rootLicBytes.Length; $i++) {
        if ($stagedLicBytes[$i] -ne $rootLicBytes[$i]) {
            throw 'FAIL: staged archive LICENSE does not preserve exact root MIT LICENSE prefix'
        }
    }
    $offset += $rootLicBytes.Length
    for ($i = 0; $i -lt $sepNoticeBytes.Length; $i++) {
        if ($stagedLicBytes[$offset + $i] -ne $sepNoticeBytes[$i]) {
            throw 'FAIL: staged archive LICENSE missing exact AWS-LC NOTICE.aws-lc header'
        }
    }
    $offset += $sepNoticeBytes.Length
    [byte[]]$stagedNoticeBytes = [byte[]]::new($noticeLicBytes.Length)
    [Array]::Copy($stagedLicBytes, $offset, $stagedNoticeBytes, 0, $noticeLicBytes.Length)
    if ((Get-BytesSha256Lower -Data $stagedNoticeBytes) -cne $AwslcNoticeSha256) {
        throw 'FAIL: staged archive LICENSE does not preserve exact pinned AWS-LC NOTICE.aws-lc bytes'
    }
    $offset += $noticeLicBytes.Length
    for ($i = 0; $i -lt $sepLicenseBytes.Length; $i++) {
        if ($stagedLicBytes[$offset + $i] -ne $sepLicenseBytes[$i]) {
            throw 'FAIL: staged archive LICENSE missing exact AWS-LC LICENSE.aws-lc header'
        }
    }
    $offset += $sepLicenseBytes.Length
    [byte[]]$stagedAwslcLicBytes = [byte[]]::new($awslcLicBytes.Length)
    [Array]::Copy($stagedLicBytes, $offset, $stagedAwslcLicBytes, 0, $awslcLicBytes.Length)
    if ((Get-BytesSha256Lower -Data $stagedAwslcLicBytes) -cne $AwslcLicenseSha256) {
        throw 'FAIL: staged archive LICENSE does not preserve exact pinned AWS-LC LICENSE.aws-lc bytes'
    }
    $stagedLicenseText = [System.Text.Encoding]::UTF8.GetString($stagedLicBytes)
    if (-not $stagedLicenseText.Contains('--- Third-Party Notice: AWS-LC (NOTICE.aws-lc) ---', [System.StringComparison]::Ordinal) -or
        -not $stagedLicenseText.Contains('--- Third-Party License: AWS-LC (LICENSE.aws-lc) ---', [System.StringComparison]::Ordinal)) {
        throw 'FAIL: staged archive LICENSE missing expected AWS-LC notice/license headers'
    }
    foreach ($doc in $OptionalRootDocs) {
        $src = Join-Path $Root $doc
        if (Test-Path -LiteralPath $src) {
            Copy-RegularFile $src (Join-Path $StagingDir $doc)
        }
    }
    foreach ($doc in $RequiredSubdocs) {
        $winRel = $doc.Replace('/', '\')
        Copy-RegularFile (Join-Path $Root $winRel) (Join-Path $StagingDir $winRel)
    }
    foreach ($doc in $OptionalSubdocs) {
        $winRel = $doc.Replace('/', '\')
        $src = Join-Path $Root $winRel
        if (Test-Path -LiteralPath $src) {
            Copy-RegularFile $src (Join-Path $StagingDir $winRel)
        }
    }

    # Verify PE32+ AMD64 format, exports, native Bedrock absence, and build/home path leaks.
    Write-Host '=== Verifying PE32+ AMD64 headers, exports, and binary hygiene ==='
    $allPePaths = [System.Collections.Generic.List[object]]::new()
    $allPePaths.Add([pscustomobject]@{ Path = (Join-Path $StagingDir 'xbeichen.exe'); Label = 'xbeichen.exe'; IsDll = $false })
    $allPePaths.Add([pscustomobject]@{ Path = (Join-Path $StagingDir 'xbeichen_proxy.exe'); Label = 'xbeichen_proxy.exe'; IsDll = $false })
    $allPePaths.Add([pscustomobject]@{ Path = (Join-Path $StagingDir 'xb_pregen.exe'); Label = 'xb_pregen.exe'; IsDll = $false })
    foreach ($plugin in $SelectedPlugins) {
        $allPePaths.Add([pscustomobject]@{
            Path  = (Join-Path $StagingDir "plugins\$plugin.dll")
            Label = "plugins/$plugin.dll"
            IsDll = $true
        })
    }

    $leakStrings = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
    foreach ($s in @('/home/', '/Users/', 'C:\Users\', '/mnt/e/', '/mnt/c/', $Root, $CallerPwd, $env:USERPROFILE, $env:HOME, $OutDir, $WorkDir, $BinDir, $env:BLOOD_DB)) {
        if (-not [string]::IsNullOrEmpty($s) -and $s.Length -gt 4) {
            [void]$leakStrings.Add($s)
        }
    }

    $pathLeakCount = 0
    $bedrockSymPattern = 'xb_geyser|xb_bedrock_(?:proto|raknet|nethernet)|bedrock/mappings\.bin\.zlib'
    $tlsDll = '(?:lib(?:ssl|crypto)|(?:lib)?anomaly_awslc_(?:ssl|crypto))\d*(?:[._-][A-Za-z0-9]+)*'
    $forbiddenDepPattern = '(?i)\b(?:libjvm|jvm\.dll|libpython|python3\d*\.dll|libbedrock|libgeyser|' + $tlsDll + '\.dll)\b'
    $forbiddenImportDllPattern = '(?i)^(?:libjvm|jvm|libpython|python3\d*|libbedrock|libgeyser|' + $tlsDll + ')(?:[.-].*)?(?:\.dll)?$'

    foreach ($pe in $allPePaths) {
        $parsed = Test-PeAmd64 -Path $pe.Path -ExpectDll $pe.IsDll -Label $pe.Label
        if ($pe.Label -eq 'xbeichen.exe') {
            $hasRt = $false
            foreach ($sym in $parsed.Exports) {
                if ($sym -match '^(_*blood_rt_|xb_hot_)') { $hasRt = $true; break }
            }
            if (-not $hasRt) {
                throw 'FAIL: missing required host runtime export (^(_*blood_rt_|xb_hot_)) in xbeichen.exe'
            }
        } elseif ($pe.IsDll) {
            if (-not $parsed.Exports.Contains('xb_plugin_on_event')) {
                throw "FAIL: plugin $($pe.Label) missing exported symbol xb_plugin_on_event"
            }
        }
        foreach ($sym in $parsed.Exports) {
            if ($sym -match $bedrockSymPattern) {
                throw "FAIL: native Bedrock export symbol detected in $($pe.Label): $sym"
            }
        }
        foreach ($imp in $parsed.Imports) {
            if ($imp -match $forbiddenImportDllPattern) {
                throw "FAIL: forbidden imported DLL dependency detected in $($pe.Label): $imp"
            }
        }

        $asciiView = [System.Text.Encoding]::Latin1.GetString($parsed.Bytes)
        if ($asciiView -match $bedrockSymPattern) {
            throw "FAIL: native Bedrock identifier/resource string detected in $($pe.Label)"
        }
        if ($asciiView -match $forbiddenDepPattern) {
            throw "FAIL: forbidden runtime library reference detected in $($pe.Label)"
        }
        $leakedHere = $false
        foreach ($pat in $leakStrings) {
            if ($asciiView.Contains($pat, [System.StringComparison]::Ordinal)) {
                Write-Warning "LEAK in $($pe.Label): embedded path pattern '$pat'"
                $leakedHere = $true
            }
        }
        if ($leakedHere) { $pathLeakCount++ }
    }

    if ($pathLeakCount -gt 0) {
        if ($SkipPathCheck) {
            Write-Warning "$pathLeakCount artifact(s) contain build/home path strings (-SkipPathCheck set)"
        } else {
            throw "FAIL: $pathLeakCount artifact(s) contain leaked build/home path strings"
        }
    }

    # Strict EULA/asset walk over staging tree (no symlinks/reparse points, no forbidden names/extensions).
    Write-Host '=== Checking staging tree hygiene & EULA compliance ==='
    $allItems = Get-ChildItem -LiteralPath $StagingDir -Recurse -Force
    $relFiles = [System.Collections.Generic.List[string]]::new()
    $seenLower = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)

    foreach ($item in $allItems) {
        if ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
            throw "FAIL: symlink or reparse point detected in staging tree: $($item.FullName)"
        }
        $rel = $item.FullName.Substring($StagingDir.Length).TrimStart('\', '/').Replace('\', '/')
        if ([string]::IsNullOrEmpty($rel)) { continue }
        Test-NoForbiddenRelPath $rel
        $low = $rel.ToLowerInvariant()
        if (-not $seenLower.Add($low)) {
            throw "FAIL: case-insensitive duplicate path in staging tree: $rel"
        }
        if (-not $item.PSIsContainer) {
            if ($item.Length -le 0) {
                throw "FAIL: empty file forbidden in release archive: $rel"
            }
            $relFiles.Add($rel)
        }
    }
    $relFiles.Sort([System.StringComparer]::Ordinal)

    # Create sanitized deterministic ZIP with forward-slash entries and no Unix symlink attributes.
    Write-Host "=== Packaging $ZipName ==="
    $zipFs = [System.IO.File]::Open($WorkZip, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write)
    try {
        $zip = [System.IO.Compression.ZipArchive]::new($zipFs, [System.IO.Compression.ZipArchiveMode]::Create, $false)
        try {
            foreach ($dirEntryName in @("$BundleName/", "$BundleName/docs/", "$BundleName/plugins/")) {
                $dEntry = $zip.CreateEntry($dirEntryName, [System.IO.Compression.CompressionLevel]::NoCompression)
                $dEntry.LastWriteTime = $ZipTimestamp
            }
            foreach ($rel in $relFiles) {
                $srcPath = Join-Path $StagingDir ($rel.Replace('/', '\'))
                $entryName = "$BundleName/$rel"
                $entry = $zip.CreateEntry($entryName, [System.IO.Compression.CompressionLevel]::Optimal)
                $entry.LastWriteTime = $ZipTimestamp
                $inStream = [System.IO.File]::OpenRead($srcPath)
                try {
                    $outStream = $entry.Open()
                    try {
                        $inStream.CopyTo($outStream)
                    } finally {
                        $outStream.Dispose()
                    }
                } finally {
                    $inStream.Dispose()
                }
            }
        } finally {
            $zip.Dispose()
        }
    } finally {
        $zipFs.Dispose()
    }

    # Write SHA256SUMS (ASCII, LF line endings, trailing newline).
    $zipHash = Get-Sha256Lower $WorkZip
    $sumsContent = "$zipHash  $ZipName`n"
    [System.IO.File]::WriteAllText($WorkSums, $sumsContent, [System.Text.Encoding]::ASCII)

    # Invoke independent Python ZIP verifier before promotion.
    Write-Host '=== Running tools/test_release_archive.py verifier ==='
    $pythonExe = Find-PythonVerifierExe
    if ([string]::IsNullOrEmpty($pythonExe)) {
        throw 'FAIL: python not found on PATH; cannot run tools/test_release_archive.py'
    }
    $verifierScript = Join-Path $Root 'tools\test_release_archive.py'
    Assert-RegularNonEmpty $verifierScript
    & $pythonExe $verifierScript --archive $WorkZip --sums $WorkSums --plugin-set $PluginSet
    if ($LASTEXITCODE -ne 0) {
        throw "FAIL: tools/test_release_archive.py failed (exit $LASTEXITCODE)"
    }

    # Promote verified outputs atomically.
    Assert-NotReparseOrDir $FinalZip
    Assert-NotReparseOrDir $FinalSums
    if ($KeepStaging -and (Test-Path -LiteralPath $FinalStaging)) {
        throw "FAIL: refusing to overwrite existing staging path $FinalStaging"
    }

    [System.IO.File]::Move($WorkZip, $FinalZip, $true)
    [System.IO.File]::Move($WorkSums, $FinalSums, $true)
    if ($KeepStaging) {
        [System.IO.Directory]::Move($StagingDir, $FinalStaging)
    }

    Write-Host '=== Release staged successfully ==='
    Write-Host $sumsContent.TrimEnd()
    Write-Host "archive: $FinalZip"
    if ($KeepStaging) {
        Write-Host "staging dir: $FinalStaging"
    }
} finally {
    if (Test-Path -LiteralPath $WorkDir) {
        Remove-Item -LiteralPath $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
