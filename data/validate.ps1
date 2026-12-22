<#
.SYNOPSIS
  Read-only validation of data/settings-index.json.

.DESCRIPTION
  1. Structure: valid JSON, required fields, enums, unique ids, unique targets.
  2. Machine check (informational): does each destination exist on this PC?
     Uses only registry reads and file reads/existence checks:
       ms-settings  -> page name present in ImmersiveControlPanel\SystemSettings.dll (file is read, nothing is opened)
       control-panel-> HKCR\CLSID entry with the canonical System.ApplicationName (or the GUID)
       cpl / msc    -> file exists in System32
       command      -> executable exists, or URL protocol key exists in HKCR
  It NEVER launches a destination, opens a window, or changes any setting.

  Structural problems are errors (exit code 1). A difference between the stored
  found_on_machine value and what this PC reports is only a warning, because the
  file may have been generated on a different build or edition.

.PARAMETER Path
  Path to the index. Defaults to settings-index.json next to this script.
#>
[CmdletBinding()]
param([string]$Path = '')
if (-not $Path) { $Path = Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'settings-index.json' }

$ErrorActionPreference = 'Stop'
$errors = New-Object System.Collections.Generic.List[string]
$warnings = New-Object System.Collections.Generic.List[string]

if (-not (Test-Path -LiteralPath $Path)) { Write-Error "Not found: $Path"; exit 1 }
try { $doc = Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json }
catch { Write-Error "Invalid JSON: $($_.Exception.Message)"; exit 1 }

$categories = 'network', 'apps-startup', 'power-system', 'personal-devices', 'other'
$kinds = 'ms-settings', 'control-panel', 'cpl', 'msc', 'command'
$admins = 'none', 'for-changes', 'required', 'unknown'
$entries = @($doc.entries)
if ($entries.Count -eq 0) { $errors.Add('no entries') }

# ---- structure ---------------------------------------------------------------
$seenIds = @{}; $seenTargets = @{}
foreach ($e in $entries) {
    $id = [string]$e.id
    if (-not $id) { $errors.Add('entry without id'); continue }
    if ($seenIds.ContainsKey($id)) { $errors.Add("duplicate id: $id") } else { $seenIds[$id] = $true }
    foreach ($f in 'title', 'description', 'category', 'target', 'admin', 'keywords') {
        if ($null -eq $e.$f -or ($e.$f -is [string] -and -not $e.$f)) { $errors.Add("${id}: missing $f") }
    }
    if ($categories -notcontains $e.category) { $errors.Add("${id}: bad category '$($e.category)'") }
    if ($admins -notcontains $e.admin) { $errors.Add("${id}: bad admin '$($e.admin)'") }
    if (@($e.keywords).Count -lt 2) { $errors.Add("${id}: fewer than 2 keywords") }
    $t = $e.target
    if ($t) {
        if ($kinds -notcontains $t.kind) { $errors.Add("${id}: bad kind '$($t.kind)'") }
        if (-not $t.value) { $errors.Add("${id}: empty target value") }
        if ($t.kind -eq 'ms-settings' -and $t.value -notmatch '^ms-settings:[A-Za-z0-9-]+$') { $errors.Add("${id}: odd ms-settings value") }
        $key = ('{0}|{1}|{2}' -f $t.kind, ([string]$t.value).ToLowerInvariant(), (@($t.args) -join '^'))
        if ($seenTargets.ContainsKey($key)) { $errors.Add("duplicate target: $id and $($seenTargets[$key])") } else { $seenTargets[$key] = $id }
    }
    if ($e.builds -and $e.builds.min -and $e.builds.max -and $e.builds.min -gt $e.builds.max) { $errors.Add("${id}: build min > max") }
}
$groups = $entries | Where-Object { $_.group } | Group-Object group
foreach ($g in $groups) { if ($g.Count -lt 2) { $warnings.Add("group '$($g.Name)' has a single member") } }

# ---- machine checks (read-only) -----------------------------------------------
$sys = Join-Path $env:SystemRoot 'System32'
$win = $env:SystemRoot
$dll = Join-Path $env:SystemRoot 'ImmersiveControlPanel\SystemSettings.dll'
$dllText = ''
if (Test-Path -LiteralPath $dll) {
    $b = [System.IO.File]::ReadAllBytes($dll)
    $dllText = [Text.Encoding]::Unicode.GetString($b, 0, $b.Length - ($b.Length % 2)) + "`n" +
               [Text.Encoding]::Unicode.GetString($b, 1, $b.Length - 1 - (($b.Length - 1) % 2))
} else { $warnings.Add('SystemSettings.dll not found; ms-settings entries left unverified') }

$clsidByName = @{}
$clsidRoot = [Microsoft.Win32.Registry]::ClassesRoot.OpenSubKey('CLSID')
foreach ($n in $clsidRoot.GetSubKeyNames()) {
    $k = $clsidRoot.OpenSubKey($n)
    if ($k) { $v = $k.GetValue('System.ApplicationName'); if ($v) { $clsidByName[[string]$v] = $n }; $k.Close() }
}
function Test-Exe([string]$name) {
    foreach ($d in $sys, $win, (Join-Path $win 'SysWOW64')) { if (Test-Path -LiteralPath (Join-Path $d $name)) { return $true } }
    return $false
}
function Test-Protocol([string]$scheme) {
    $k = [Microsoft.Win32.Registry]::ClassesRoot.OpenSubKey($scheme)
    if ($k) { $k.Close(); return $true } else { return $false }
}

$counts = @{ found = 0; missing = 0; unverified = 0 }
foreach ($e in $entries) {
    $t = $e.target; $res = $null
    switch ($t.kind) {
        'ms-settings' {
            if ($dllText) { $res = $dllText.Contains($t.value + [char]0) }
        }
        'control-panel' {
            if ($clsidByName.ContainsKey([string]$t.value)) { $res = $true }
            elseif ($t.guid -and [Microsoft.Win32.Registry]::ClassesRoot.OpenSubKey("CLSID\$($t.guid)")) { $res = $true }
            elseif (@($t.args) -contains '/page') { $res = $null } else { $res = $false }
        }
        { $_ -in 'cpl', 'msc' } { $res = Test-Path -LiteralPath (Join-Path $sys $t.value) }
        'command' {
            if ($t.value -match '^[A-Za-z][A-Za-z0-9+.-]+:' -and $t.value -notmatch '^[A-Za-z]:\\') { $res = Test-Protocol ($t.value.Split(':')[0]) }
            else {
                $res = Test-Exe $t.value
                if ($res -and $t.value -ieq 'rundll32.exe' -and @($t.args).Count) {
                    $d = ($t.args[0] -split '[ ,]')[0]
                    if ($d -match '\.(dll|cpl)$') { $res = Test-Path -LiteralPath (Join-Path $sys $d) }
                }
            }
        }
    }
    if ($null -eq $res) { $counts.unverified++ } elseif ($res) { $counts.found++ } else { $counts.missing++ }
    if ($null -ne $res -and $null -ne $e.found_on_machine -and [bool]$e.found_on_machine -ne [bool]$res) {
        $warnings.Add("$($e.id): stored found_on_machine=$($e.found_on_machine) but this PC says $res")
    }
}

# ---- report ------------------------------------------------------------------
Write-Host ("Entries: {0}" -f $entries.Count)
$entries | Group-Object { $_.target.kind } | ForEach-Object { Write-Host ("  kind {0}: {1}" -f $_.Name, $_.Count) }
$entries | Group-Object category | ForEach-Object { Write-Host ("  category {0}: {1}" -f $_.Name, $_.Count) }
Write-Host ("Machine check: found {0}, not found {1}, unverified {2}" -f $counts.found, $counts.missing, $counts.unverified)
foreach ($w in $warnings) { Write-Warning $w }
foreach ($m in $errors) { Write-Host "ERROR: $m" -ForegroundColor Red }
if ($errors.Count) { Write-Host "FAILED ($($errors.Count) errors)" -ForegroundColor Red; exit 1 }
Write-Host 'OK' -ForegroundColor Green
exit 0
