[CmdletBinding()]
param(
    [Parameter(Mandatory = $false)]
    [string]$Version
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$distDir = Join-Path $repoRoot 'dist'
$stagingDir = Join-Path $distDir 'staging'
$objDir = Join-Path $distDir 'obj'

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
    throw "Version '$Version' is not a valid MSI version; expected x.y.z with numeric components."
}

$wixTools = $env:WIX_TOOLS
if (-not $wixTools) {
    $wixTools = Join-Path $env:LOCALAPPDATA 'tauri\WixTools314'
}
if (-not (Test-Path -LiteralPath $wixTools -PathType Container)) {
    throw "WiX 3 tools not found at '$wixTools'. Set WIX_TOOLS to the directory containing candle.exe and light.exe."
}

$candle = Join-Path $wixTools 'candle.exe'
$light = Join-Path $wixTools 'light.exe'
if (-not (Test-Path -LiteralPath $candle -PathType Leaf)) {
    throw "candle.exe not found in '$wixTools'. Set WIX_TOOLS to a WiX 3 installation."
}
if (-not (Test-Path -LiteralPath $light -PathType Leaf)) {
    throw "light.exe not found in '$wixTools'. Set WIX_TOOLS to a WiX 3 installation."
}

Write-Host "Building Soundlane $Version (release)..."
Push-Location $repoRoot
try {
    & cargo build --release -p soundlane
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release -p soundlane failed with exit code $LASTEXITCODE."
    }
}
finally {
    Pop-Location
}

$builtExe = Join-Path $repoRoot 'target\release\soundlane.exe'
if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
    throw "The release executable was not produced at $builtExe."
}

$icon = Join-Path $repoRoot 'crates\app\assets\icon.ico'
if (-not (Test-Path -LiteralPath $icon -PathType Leaf)) {
    throw "The application icon was not found at $icon."
}

New-Item -ItemType Directory -Path $stagingDir -Force | Out-Null
New-Item -ItemType Directory -Path $objDir -Force | Out-Null

$stagedExe = Join-Path $stagingDir 'soundlane.exe'
Copy-Item -LiteralPath $builtExe -Destination $stagedExe -Force

$wxs = Join-Path $repoRoot 'installer\Product.wxs'
if (-not (Test-Path -LiteralPath $wxs -PathType Leaf)) {
    throw "Installer source not found at $wxs."
}

$wixobj = Join-Path $objDir 'Product.wixobj'
if (Test-Path -LiteralPath $wixobj) {
    Remove-Item -LiteralPath $wixobj -Force
}

$candleArgs = @(
    '-arch', 'x64',
    '-ext', 'WixUtilExtension',
    "-dProductVersion=$Version",
    "-dExePath=$stagedExe",
    "-dIconPath=$icon",
    $wxs,
    '-out', ($objDir + '\')
)

Write-Host "Compiling installer with candle..."
& $candle @candleArgs
if ($LASTEXITCODE -ne 0) {
    throw "candle.exe failed with exit code $LASTEXITCODE."
}
if (-not (Test-Path -LiteralPath $wixobj -PathType Leaf)) {
    throw "candle.exe did not produce $wixobj."
}

$msiPath = Join-Path $distDir ("Soundlane_{0}_x64.msi" -f $Version)
if (Test-Path -LiteralPath $msiPath) {
    Remove-Item -LiteralPath $msiPath -Force
}

$lightArgs = @(
    '-ext', 'WixUtilExtension',
    '-sval',
    $wixobj,
    '-out', $msiPath
)

Write-Host "Linking installer with light..."
& $light @lightArgs
if ($LASTEXITCODE -ne 0) {
    throw "light.exe failed with exit code $LASTEXITCODE."
}
if (-not (Test-Path -LiteralPath $msiPath -PathType Leaf)) {
    throw "light.exe did not produce $msiPath."
}

$msi = Get-Item -LiteralPath $msiPath
Write-Host ''
Write-Host ("MSI:  {0}" -f $msi.FullName)
Write-Host ("Size: {0:N2} MB ({1:N0} bytes)" -f ($msi.Length / 1MB), $msi.Length)
