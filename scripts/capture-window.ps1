<#
.SYNOPSIS
Captures the main window of a running process to a PNG.

.DESCRIPTION
Two modes:
  -Mode Print   PrintWindow(PW_RENDERFULLCONTENT). Works when the window is
                covered, but DWM backdrops (Mica) may come out flat.
  -Mode Screen  Copies the composed pixels from the screen at the window's
                position. Only meaningful when the window is already on top:
                it never brings the window forward (that would steal focus
                from whatever you are doing), so anything covering the
                window is captured instead. Use Print unless you know.
Read-only: it never changes system state. It does not start or stop anything.

.EXAMPLE
pwsh scripts/capture-window.ps1 -ProcessId 1234 -Out docs/screenshots/glass-light.png 
#>
param(
    [Parameter(Mandatory)] [int]$ProcessId,
    [Parameter(Mandatory)] [string]$Out,
    [ValidateSet('Print', 'Screen')] [string]$Mode = 'Print'
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
if (-not ('OxideShot.Native' -as [type])) {
    Add-Type -Namespace OxideShot -Name Native -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdc, uint flags);
[DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hwnd, int attr, out RECT rect, int size);
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
'@
}
[OxideShot.Native]::SetProcessDPIAware() | Out-Null

$p = Get-Process -Id $ProcessId
$hwnd = $p.MainWindowHandle
if ($hwnd -eq [IntPtr]::Zero) { throw "process $ProcessId has no main window" }

# Extended frame bounds exclude the invisible resize border.
$r = New-Object OxideShot.Native+RECT
[OxideShot.Native]::DwmGetWindowAttribute($hwnd, 9, [ref]$r, 16) | Out-Null
$w = $r.Right - $r.Left
$h = $r.Bottom - $r.Top
$bmp = New-Object System.Drawing.Bitmap $w, $h
$g = [System.Drawing.Graphics]::FromImage($bmp)
if ($Mode -eq 'Screen') {
    $g.CopyFromScreen($r.Left, $r.Top, 0, 0, (New-Object System.Drawing.Size $w, $h))
} else {
    $hdc = $g.GetHdc()
    [OxideShot.Native]::PrintWindow($hwnd, $hdc, 2) | Out-Null
    $g.ReleaseHdc($hdc)
}
$g.Dispose()
$dir = Split-Path -Parent $Out
if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
"$Out ${w}x${h}"
