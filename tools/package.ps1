<#
.SYNOPSIS
    Builds OxidePanel's release programs and packages them: a portable zip
    always, and the setup .exe only if Inno Setup is already installed.

.DESCRIPTION
    1. Reads the version from [workspace.package] in the workspace Cargo.toml.
    2. Builds the three programs in release mode at below-normal priority,
       into this working copy's own target folder, with --frozen (cargo uses
       only what Cargo.lock and the local cache already have; no network).
    3. Checks that oxidepanel.exe, oxidepanel-helper.exe and
       oxide-redirect.exe exist in target\release.
    4. Writes target\release\THIRD-PARTY-NOTICES.txt with
       tools\third-party-notices.py (offline, from Cargo.lock and the local
       cargo registry), and stops if that script reports a package needing
       a decision, or if the file is missing or older than Cargo.lock.
    5. Writes dist\OxidePanel-<version>-portable.zip: the three programs,
       LICENSE, THIRD-PARTY-NOTICES.txt and a short README.txt.
    6. If ISCC.exe (the Inno Setup compiler) is on PATH or in one of Inno
       Setup's usual install folders, compiles installer\oxidepanel.iss into
       dist\OxidePanel-<version>-setup.exe. It never downloads or installs
       Inno Setup.
    7. Prints the SHA-256 of every file it wrote.

    It writes only under dist\ and target\. It never starts a program it
    built, never runs anything elevated and makes no network call.

    -WhatIf shows each step without building, writing or compiling.

.PARAMETER SkipBuild
    Package the programs already in target\release without building.

.PARAMETER NoInstaller
    Do not compile the setup .exe even if Inno Setup is installed.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File tools\package.ps1 -WhatIf
#>
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [switch]$SkipBuild,
    [switch]$NoInstaller
)

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'

# Keep the PC usable meanwhile: this process and every child (cargo, rustc,
# ISCC) run at below-normal priority.
(Get-Process -Id $PID).PriorityClass = 'BelowNormal'

$Repo = Split-Path -Parent $PSScriptRoot
$Target = Join-Path $Repo 'target'
$Release = Join-Path $Target 'release'
$Dist = Join-Path $Repo 'dist'
$Programs = @('oxidepanel.exe', 'oxidepanel-helper.exe', 'oxide-redirect.exe')
$Bins = @('oxidepanel', 'oxidepanel-helper', 'oxide-redirect')

function Get-WorkspaceVersion {
    # The one version: [workspace.package] version in the root Cargo.toml.
    $section = ''
    foreach ($line in Get-Content -LiteralPath (Join-Path $Repo 'Cargo.toml')) {
        $t = $line.Trim()
        if ($t -match '^\[(.+)\]$') { $section = $Matches[1]; continue }
        if ($section -eq 'workspace.package' -and $t -match '^version\s*=\s*"([^"]+)"') {
            return $Matches[1]
        }
    }
    throw 'No version in [workspace.package] of Cargo.toml.'
}

function Find-Iscc {
    # Only what is already on this PC: PATH, then Inno Setup's usual folders.
    $onPath = Get-Command 'ISCC.exe' -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($onPath) { return $onPath.Source }
    $roots = @(${env:ProgramFiles(x86)}, $env:ProgramFiles, (Join-Path $env:LOCALAPPDATA 'Programs')) |
        Where-Object { $_ }
    foreach ($root in $roots) {
        foreach ($name in 'Inno Setup 7', 'Inno Setup 6') {
            $candidate = Join-Path (Join-Path $root $name) 'ISCC.exe'
            if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
        }
    }
    return $null
}

function Write-Hash([string]$Path) {
    $h = Get-FileHash -LiteralPath $Path -Algorithm SHA256
    Write-Host ('SHA-256  {0}  {1}' -f $h.Hash, (Split-Path -Leaf $Path))
}

$Version = Get-WorkspaceVersion
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    # Inno Setup's VersionInfoVersion takes numbers only.
    throw "Version '$Version' is not plain x.y.z; the installer needs numbers only."
}
Write-Host "OxidePanel $Version"

# --- 1. Build -------------------------------------------------------------
if ($SkipBuild) {
    Write-Host 'Build skipped (-SkipBuild).'
} elseif ($PSCmdlet.ShouldProcess($Release, 'cargo build --release --frozen (below-normal priority)')) {
    # This working copy's own target folder, whatever the environment says.
    $env:CARGO_TARGET_DIR = $Target
    $cargoArgs = @('build', '--release', '--frozen')
    foreach ($b in $Bins) { $cargoArgs += @('--bin', $b) }
    # Panic messages keep the source path of each crate, and with it the
    # builder's account name. Joined to the flags in .cargo\config.toml.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    # These would replace those flags.
    Remove-Item Env:RUSTFLAGS, Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    $cargoArgs += @('--config', "target.x86_64-pc-windows-msvc.rustflags=['--remap-path-prefix=$cargoHome=cargo']")
    Push-Location $Repo
    # Cargo reports progress on stderr. In Windows PowerShell, with 'Stop',
    # redirected native stderr would end the script, so only the exit code
    # decides here.
    $ErrorActionPreference = 'Continue'
    try {
        & cargo @cargoArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)." }
    } finally {
        $ErrorActionPreference = 'Stop'
        Pop-Location
    }
}
$latin1 = [Text.Encoding]::GetEncoding(28591)
$homeBytes = $latin1.GetString([Text.Encoding]::UTF8.GetBytes($env:USERPROFILE))
foreach ($b in $Bins) {
    $exe = Join-Path $Release "$b.exe"
    if (-not $WhatIfPreference -and (Test-Path -LiteralPath $exe) -and
        $latin1.GetString([IO.File]::ReadAllBytes($exe)).IndexOf($homeBytes, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
        throw "$b.exe holds the path of this account's home folder. Build it with this script, without -SkipBuild."
    }
}

# --- 2. Check -------------------------------------------------------------
$missing = @($Programs | Where-Object { -not (Test-Path -LiteralPath (Join-Path $Release $_) -PathType Leaf) })
if ($missing.Count -gt 0) {
    $msg = 'Missing in ' + $Release + ': ' + ($missing -join ', ')
    if ($WhatIfPreference) { Write-Warning $msg } else { throw $msg }
} else {
    foreach ($p in $Programs) {
        $f = Get-Item -LiteralPath (Join-Path $Release $p)
        Write-Host ('found    {0,-24} {1,12:N0} bytes  {2:yyyy-MM-dd HH:mm}' -f $p, $f.Length, $f.LastWriteTime)
    }
}

# --- 3. Third-party notices ------------------------------------------------
# Built on every run rather than committed: it then always matches the
# Cargo.lock being shipped. Python is what data\ already uses.
$Notices = Join-Path $Release 'THIRD-PARTY-NOTICES.txt'
$Lock = Join-Path $Repo 'Cargo.lock'
if ($PSCmdlet.ShouldProcess($Notices, 'write with tools\third-party-notices.py (offline)')) {
    # A working Python, not the Microsoft Store's stand-in alias.
    $ErrorActionPreference = 'Continue'
    $pyVersion = & python --version 2>&1
    $pyOk = ($LASTEXITCODE -eq 0) -and ("$pyVersion" -match '^Python \d')
    $ErrorActionPreference = 'Stop'
    if (-not $pyOk) {
        throw 'A working Python is needed for tools\third-party-notices.py (python --version failed).'
    }
    $ErrorActionPreference = 'Continue'
    & python (Join-Path $PSScriptRoot 'third-party-notices.py') --out $Notices
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($code -ne 0) { throw "tools\third-party-notices.py failed (exit $code): see the packages it lists." }
}
$noticesOk = (Test-Path -LiteralPath $Notices -PathType Leaf) -and
    ((Get-Item -LiteralPath $Notices).LastWriteTimeUtc -ge (Get-Item -LiteralPath $Lock).LastWriteTimeUtc)
if (-not $noticesOk) {
    $msg = "$Notices is missing or older than Cargo.lock."
    if ($WhatIfPreference) { Write-Warning $msg } else { throw $msg }
}

# --- 4. Portable zip ------------------------------------------------------
$zip = Join-Path $Dist "OxidePanel-$Version-portable.zip"
$stage = Join-Path $Target "package\OxidePanel-$Version-portable"
$readme = @"
OxidePanel $Version - portable copy
=====================================

Unzip it anywhere and run oxidepanel.exe. Nothing is installed, and
nothing is written beside the program: settings and the per-user change
history are kept in your user profile (%APPDATA%\OxidePanel and
%LOCALAPPDATA%\OxidePanel).

What a portable copy cannot do
------------------------------
A portable copy sits in a folder that programs running as you can change
(Downloads, the desktop, a USB stick). Starting something with
administrator rights from such a folder would hand those rights to
whatever replaced it, so OxidePanel refuses to:

- make administrator changes (DNS, services, machine-wide environment
  variables, power and clock settings and the like): the administrator
  helper does not start from this folder.

Searching every setting, the pages, opening Windows' own pages, and your
own per-user changes with their undo all work.

For administrator changes, install OxidePanel with
OxidePanel-$Version-setup.exe, which puts it in Program Files.

OxidePanel collects no telemetry and makes no network connections.
Licence: MIT (LICENSE). The licences of the third-party code it includes
are in THIRD-PARTY-NOTICES.txt.
"@

if ($PSCmdlet.ShouldProcess($zip, 'write the portable zip (programs, LICENSE, THIRD-PARTY-NOTICES.txt, README.txt)')) {
    if ($missing.Count -gt 0) { throw 'Cannot write the zip: programs are missing.' }
    if (-not $noticesOk) { throw 'Cannot write the zip: THIRD-PARTY-NOTICES.txt is missing or stale.' }
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    New-Item -ItemType Directory -Path $stage -Force | Out-Null
    New-Item -ItemType Directory -Path $Dist -Force | Out-Null
    foreach ($p in $Programs) { Copy-Item -LiteralPath (Join-Path $Release $p) -Destination $stage }
    Copy-Item -LiteralPath (Join-Path $Repo 'LICENSE') -Destination $stage
    Copy-Item -LiteralPath $Notices -Destination $stage
    # CRLF so Notepad on any Windows version shows the lines.
    [System.IO.File]::WriteAllText((Join-Path $stage 'README.txt'), ($readme -replace "`r?`n", "`r`n"),
        (New-Object System.Text.UTF8Encoding($false)))
    if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
    Remove-Item -LiteralPath $stage -Recurse -Force
}

# --- 5. Installer (only if Inno Setup is already here) --------------------
$setup = Join-Path $Dist "OxidePanel-$Version-setup.exe"
$iscc = $null
if ($NoInstaller) {
    Write-Host 'Installer skipped (-NoInstaller).'
} else {
    $iscc = Find-Iscc
    if (-not $iscc) {
        Write-Host 'Installer skipped: Inno Setup (ISCC.exe) is not installed on this PC. This script never downloads it.'
    } elseif ($PSCmdlet.ShouldProcess($setup, "compile installer\oxidepanel.iss with $iscc")) {
        if ($missing.Count -gt 0) { throw 'Cannot compile the installer: programs are missing.' }
        if (-not $noticesOk) { throw 'Cannot compile the installer: THIRD-PARTY-NOTICES.txt is missing or stale.' }
        $isccArgs = @("/DAppVersion=$Version", "/DSourceDir=$Release")
        # The UI's icon, written by op-app's build script, as Setup's icon.
        $ico = Get-ChildItem -Path (Join-Path $Release 'build') -Filter 'oxidepanel.ico' -Recurse -File -ErrorAction SilentlyContinue |
            Where-Object { $_.DirectoryName -like '*\op-app-*\out' } |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if ($ico) { $isccArgs += "/DSetupIconPath=$($ico.FullName)" }
        $isccArgs += (Join-Path $Repo 'installer\oxidepanel.iss')
        $ErrorActionPreference = 'Continue'
        & $iscc @isccArgs
        $code = $LASTEXITCODE
        $ErrorActionPreference = 'Stop'
        if ($code -ne 0) { throw "ISCC failed (exit $code)." }
        if (-not (Test-Path -LiteralPath $setup -PathType Leaf)) { throw "ISCC finished but $setup is missing." }
    }
}

# --- 6. Hashes --------------------------------------------------------------
if (-not $WhatIfPreference) {
    Write-Host ''
    foreach ($p in $Programs) { Write-Hash (Join-Path $Release $p) }
    Write-Hash $Notices
    Write-Hash $zip
    if ($iscc -and -not $NoInstaller) { Write-Hash $setup }
}
