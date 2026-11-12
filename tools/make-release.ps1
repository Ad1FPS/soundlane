[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [Parameter(Mandatory = $false)]
    [string]$Repo = 'Ad1FPS/soundlane',

    [Parameter(Mandatory = $false)]
    [string]$Notes
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
$distDir = Join-Path $repoRoot 'dist'
$toolsDir = Join-Path $repoRoot 'tools'

if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Version '$Version' is not valid; expected x.y.z with numeric components."
}
if ([string]::IsNullOrWhiteSpace($Repo)) {
    throw 'The -Repo value must not be empty.'
}

$msiPath = Join-Path $distDir ("Soundlane_{0}_x64.msi" -f $Version)
$zipPath = Join-Path $distDir ("Soundlane_{0}_x64_portable.zip" -f $Version)
$sigPath = $msiPath + '.sig'
$latestJson = Join-Path $distDir 'latest.json'

function Get-ChangelogNotes {
    param(
        [string]$Root,
        [string]$RequestedVersion
    )

    $changelogPath = Join-Path $Root 'CHANGELOG.md'
    if (-not (Test-Path -LiteralPath $changelogPath -PathType Leaf)) {
        return ''
    }

    $lines = @(Get-Content -LiteralPath $changelogPath)
    $headingPattern = '^\s*##\s+\[' + [regex]::Escape($RequestedVersion) + '\]'
    $start = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match $headingPattern) {
            $start = $i
            break
        }
    }
    if ($start -lt 0) {
        return ''
    }

    $body = New-Object System.Collections.Generic.List[string]
    for ($i = $start + 1; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match '^\s*##\s+') {
            break
        }
        $body.Add($lines[$i])
    }

    return (($body -join "`n").Trim())
}

Write-Host "== Building release artifacts for Soundlane $Version =="

& (Join-Path $toolsDir 'build-msi.ps1') -Version $Version
if (-not (Test-Path -LiteralPath $msiPath -PathType Leaf)) {
    throw "The MSI build did not produce $msiPath."
}

& (Join-Path $toolsDir 'build-portable.ps1') -Version $Version
if (-not (Test-Path -LiteralPath $zipPath -PathType Leaf)) {
    throw "The portable build did not produce $zipPath."
}

$tauriCli = $env:TAURI_CLI
if (-not $tauriCli) {
    $tauriCli = 'tauri.cmd'
}
$signingKey = $env:RSM_SIGNING_KEY
if (-not $signingKey) {
    $signingKey = (Join-Path $env:USERPROFILE '.tauri\rsm.key')
}

$signature = $null
$signingSucceeded = $false

$tauriAvailable = $false
if ($tauriCli) {
    if (Test-Path -LiteralPath $tauriCli -PathType Leaf) {
        $tauriAvailable = $true
    }
    elseif ($null -ne (Get-Command $tauriCli -ErrorAction SilentlyContinue)) {
        $tauriAvailable = $true
    }
}
$keyAvailable = Test-Path -LiteralPath $signingKey -PathType Leaf

if (-not $tauriAvailable) {
    Write-Warning 'Tauri CLI not found; skipping installer signing. latest.json will contain an empty signature and must not be published.'
}
elseif (-not $keyAvailable) {
    Write-Warning 'Signing key not found at the configured path; skipping installer signing. latest.json will contain an empty signature and must not be published.'
}
else {
    if (Test-Path -LiteralPath $sigPath) {
        Remove-Item -LiteralPath $sigPath -Force
    }

    Write-Host 'Signing the MSI with the Tauri CLI (empty key password)...'
    $previousPassword = $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD
    $signExitCode = 1
    try {
        # The empty password comes from the environment: Windows PowerShell 5.1
        # drops empty native-command arguments such as -p "".
        $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ''
        & $tauriCli signer sign -f $signingKey $msiPath
        $signExitCode = $LASTEXITCODE
    }
    catch {
        Write-Warning ("Signing failed: {0}" -f $_.Exception.Message)
    }
    finally {
        if ($null -eq $previousPassword) {
            Remove-Item Env:\TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
        }
        else {
            $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $previousPassword
        }
    }

    if (($signExitCode -ne 0) -or (-not (Test-Path -LiteralPath $sigPath -PathType Leaf))) {
        Write-Warning 'Signing did not produce a .sig file; latest.json will contain an empty signature and must not be published.'
    }
    else {
        $signature = (Get-Content -LiteralPath $sigPath -Raw).Trim()
        if ([string]::IsNullOrWhiteSpace($signature)) {
            $signature = $null
            Write-Warning 'The .sig file was empty; latest.json will contain an empty signature and must not be published.'
        }
        else {
            $signingSucceeded = $true
            Write-Host ("Signature written to {0} ({1} bytes)." -f $sigPath, (Get-Item -LiteralPath $sigPath).Length)
        }
    }
}

$notesText = $Notes
if ([string]::IsNullOrWhiteSpace($notesText)) {
    $notesText = Get-ChangelogNotes -Root $repoRoot -RequestedVersion $Version
}
if ([string]::IsNullOrWhiteSpace($notesText)) {
    $notesText = "Soundlane $Version"
}

if (-not $signature) {
    $signature = ''
}

$manifest = [ordered]@{
    version   = $Version
    notes     = $notesText
    pub_date  = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ')
    platforms = [ordered]@{
        'windows-x86_64-msi' = [ordered]@{
            signature = $signature
            url       = "https://github.com/$Repo/releases/download/v$Version/Soundlane_${Version}_x64.msi"
        }
    }
}

$json = $manifest | ConvertTo-Json -Depth 8
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($latestJson, $json, $utf8NoBom)

# Fail early if the output is not valid JSON.
$null = Get-Content -LiteralPath $latestJson -Raw | ConvertFrom-Json

Write-Host ''
Write-Host "Update manifest: $latestJson"
if ($signingSucceeded) {
    Write-Host 'Signing: OK (minisign signature embedded in latest.json).'
}
else {
    Write-Host 'Signing: SKIPPED - latest.json has an empty signature. Do not publish this manifest.'
}

$msi = Get-Item -LiteralPath $msiPath
$zip = Get-Item -LiteralPath $zipPath
$jsonItem = Get-Item -LiteralPath $latestJson

Write-Host ''
Write-Host ("Files to attach to the GitHub release v{0}:" -f $Version)
Write-Host ("  [x] {0}  ({1:N2} MB)" -f $msi.FullName, ($msi.Length / 1MB))
if ($signingSucceeded) {
    Write-Host ("  [x] {0}" -f $sigPath)
}
else {
    Write-Host ("  [!] {0}  (missing - signing was skipped)" -f $sigPath)
}
Write-Host ("  [x] {0}  ({1:N0} bytes)" -f $jsonItem.FullName, $jsonItem.Length)
Write-Host ("  [x] {0}  ({1:N2} MB)" -f $zip.FullName, ($zip.Length / 1MB))
Write-Host ''
Write-Host "Upload all of the above to https://github.com/$Repo/releases (tag v$Version), with latest.json in the release assets."
