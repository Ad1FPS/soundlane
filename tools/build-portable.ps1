[CmdletBinding()]
param(
    [Parameter(Mandatory = $false)]
    [string]$Version
)

$ErrorActionPreference = 'Stop'
# Compress-Archive reports progress through the console; that can fail in
# non-interactive hosts, so keep it quiet.
$ProgressPreference = 'SilentlyContinue'

$repoRoot = Split-Path -Parent $PSScriptRoot
$distDir = Join-Path $repoRoot 'dist'
$portableDir = Join-Path $distDir 'portable'

function Get-WorkspaceVersion {
    param([string]$Root)

    $manifestPath = Join-Path $Root 'Cargo.toml'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        throw "Cannot find the workspace manifest at $manifestPath."
    }

    $text = Get-Content -LiteralPath $manifestPath -Raw
    if ($text -notmatch '(?ms)^\s*\[workspace\.package\]\s*(.*?)(?=^\s*\[|\z)') {
        throw "No [workspace.package] section in $manifestPath."
    }
    $section = $Matches[1]
    if ($section -notmatch '(?m)^\s*version\s*=\s*"([^"]+)"') {
        throw "No version field in [workspace.package] in $manifestPath."
    }

    return $Matches[1]
}

if (-not $Version) {
    $Version = Get-WorkspaceVersion -Root $repoRoot
}
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Version '$Version' is not valid; expected x.y.z with numeric components."
}

$exe = Join-Path $repoRoot 'target\release\soundlane.exe'
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw "Release executable not found at $exe. Run tools/build-msi.ps1 or cargo build --release -p soundlane first."
}

New-Item -ItemType Directory -Path $distDir -Force | Out-Null

# Recreate the staging folder so a stale LICENSE from an earlier run cannot
# end up in the archive.
if (Test-Path -LiteralPath $portableDir) {
    $resolvedDist = [System.IO.Path]::GetFullPath($distDir).TrimEnd('\')
    $resolvedPortable = [System.IO.Path]::GetFullPath($portableDir).TrimEnd('\')
    if (-not $resolvedPortable.StartsWith($resolvedDist + '\', [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to remove unexpected path $resolvedPortable."
    }
    Remove-Item -LiteralPath $portableDir -Recurse -Force
}
New-Item -ItemType Directory -Path $portableDir -Force | Out-Null

Copy-Item -LiteralPath $exe -Destination (Join-Path $portableDir 'soundlane.exe') -Force

$readme = Join-Path $repoRoot 'README.md'
if (Test-Path -LiteralPath $readme -PathType Leaf) {
    Copy-Item -LiteralPath $readme -Destination (Join-Path $portableDir 'README.md') -Force
}
else {
    Write-Warning "README.md not found at $readme; the portable archive will not include it."
}

$licenseNames = @('LICENSE', 'LICENSE.md', 'LICENSE.txt')
foreach ($name in $licenseNames) {
    $license = Join-Path $repoRoot $name
    if (Test-Path -LiteralPath $license -PathType Leaf) {
        Copy-Item -LiteralPath $license -Destination (Join-Path $portableDir $name) -Force
        break
    }
}

$zipPath = Join-Path $distDir ("Soundlane_{0}_x64_portable.zip" -f $Version)
if (Test-Path -LiteralPath $zipPath) {
    Remove-Item -LiteralPath $zipPath -Force
}

Write-Host "Creating portable archive..."
# Use the .NET zip API instead of Compress-Archive: the latter writes progress
# through the console, which can fail in non-interactive build hosts.
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory(
    $portableDir,
    $zipPath,
    [System.IO.Compression.CompressionLevel]::Optimal,
    $false
)

if (-not (Test-Path -LiteralPath $zipPath -PathType Leaf)) {
    throw "The portable archive was not produced at $zipPath."
}

$zip = Get-Item -LiteralPath $zipPath
Write-Host ''
Write-Host ("Portable zip: {0}" -f $zip.FullName)
Write-Host ("Size:         {0:N2} MB ({1:N0} bytes)" -f ($zip.Length / 1MB), $zip.Length)
